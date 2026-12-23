//! The service against the real L1 contracts on a local `anvil`: the proof
//! configurations of the settlement and the verifier adapter, checkpoint
//! registration, the values a settlement is verified over and the L1 index.
//!
//! Needs `anvil` and `cast` (Foundry), Metis's compiled contracts
//! (`contracts/out` of the Metis checkout beside this repository) and the
//! adapter's (`forge build --root contracts/metis-verifier`); the test says
//! so and passes when one is missing. The index part also needs
//! `TEST_DATABASE_URL`.
use alloy::{
    eips::BlockNumberOrTag,
    network::{EthereumWallet, TransactionBuilder},
    providers::{DynProvider, Provider, ProviderBuilder},
    rpc::types::TransactionRequest,
    signers::local::PrivateKeySigner,
    sol,
};
use alloy_primitives::{Address, B256, Bytes, U256, aliases::U96, keccak256};
use alloy_sol_types::{SolCall, SolValue};
use metis_aggregation::{
    full_bitmap,
    history::{BeaconHeader, checkpoint_id},
};
use metis_da_blob::manifest::{blob_hash_root, range_word};
use metis_prover::{
    checkpoint,
    contracts::{
        BatchManifest, IDevelopmentProofFixtures, IHistoryRegistry, IL1Settlement, Programs,
        SettlementClaim, check_proof_config, check_submission, settlement_values,
    },
    db::Db,
    l1::{Indexer, blob_count, published, published_bitmap},
    proof_config::{program_commitment, proof_config_hash},
    service,
};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

sol! {
    struct GenesisAnchor {
        bytes32 consensusBlockID;
        bytes32 consensusStateRoot;
        bytes32 executionBlockHash;
        bytes32 executionStateRoot;
    }

    struct ProofApproval {
        address verifier;
        bytes32 configHash;
    }

    function initialize(
        address owner,
        bytes32 network,
        bytes32 instance,
        uint32 initialVersion,
        ProofApproval config,
        bytes32 program,
        GenesisAnchor anchor
    );

    function approveProofConfig(uint32 version, uint32 historyVersion, ProofApproval config, bytes32 program);

    function disableProofConfig(bytes32 proofConfigHash);

    function setDAPublisher(address publisher, bool authorized);

    function setProver(address prover, bool authorized);

    /// `BatchManifest`, as `publishDA` takes it.
    struct ManifestWords {
        bytes32 networkInstanceId;
        uint96 codecAndLength;
        bytes32 authListCommitment;
        bytes32 range;
        bytes32 parentBlockId;
        bytes32 lastBlockId;
        bytes32 replayCommitment;
        bytes32 blobHashesRoot;
    }

    function publishDA(ManifestWords manifest, uint32 groupIndex, bytes32[] proof);

    /// `Programs` of `MetisConfig.sol`, as the adapter's constructor takes it.
    struct AdapterPrograms {
        bytes32 aggregationVkey;
        bytes32 rangeVkeyCommitment;
        bytes32 daVkeyCommitment;
        bytes32 signatureVkeyCommitment;
        bytes32 configHash;
    }
}

/// anvil's first development account.
const KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
/// anvil's second development account: the owner of the settlement, which
/// must not be the owner of its proxy admin.
const OWNER_KEY: &str = "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";

fn tool(name: &str) -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    [format!("{home}/.foundry/bin/{name}"), name.to_owned()]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| {
            Command::new(path)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
}

/// Metis's compiled contracts and the verifier adapter's.
fn artifacts() -> Option<(PathBuf, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let metis = root.join("../../metis/contracts/out");
    let adapter = root.join("../contracts/metis-verifier/out");
    (metis.join("L1Settlement.sol/L1Settlement.json").exists()
        && adapter
            .join("MetisZirenVerifier.sol/MetisZirenVerifier.json")
            .exists())
    .then_some((metis, adapter))
}

/// Stops the node it started when dropped.
struct Anvil {
    child: Child,
    url: String,
}

impl Drop for Anvil {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn anvil(binary: &Path) -> Anvil {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let child = Command::new(binary)
        .args([
            "--port",
            &port.to_string(),
            "--hardfork",
            "osaka",
            "--silent",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start anvil");
    let node = Anvil {
        child,
        url: format!("http://127.0.0.1:{port}"),
    };
    let probe = ProviderBuilder::new().connect_http(node.url.parse().unwrap());
    for _ in 0..100 {
        if probe.get_chain_id().await.is_ok() {
            return node;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    panic!("anvil did not start");
}

fn bytecode(out: &Path, artifact: &str) -> Vec<u8> {
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join(artifact)).unwrap()).unwrap();
    alloy_primitives::hex::decode(json["bytecode"]["object"].as_str().unwrap()).unwrap()
}

async fn send(l1: &DynProvider, tx: TransactionRequest) -> alloy::rpc::types::TransactionReceipt {
    let receipt = l1
        .send_transaction(tx)
        .await
        .expect("send")
        .get_receipt()
        .await
        .expect("receipt");
    assert!(receipt.status(), "transaction reverted");
    receipt
}

async fn deploy(l1: &DynProvider, out: &Path, artifact: &str, args: Vec<u8>) -> Address {
    let mut code = bytecode(out, artifact);
    code.extend(args);
    send(l1, TransactionRequest::default().with_deploy_code(code))
        .await
        .contract_address
        .expect("deployed")
}

/// `cast send --blob`: a transaction with the blobs `cast` makes of `file`
/// and the calldata `call`. Returns the transaction hash.
fn blob_transaction(cast: &Path, url: &str, file: &Path, to: Address, call: &[u8]) -> B256 {
    let output = Command::new(cast)
        .args(["send", "--rpc-url", url, "--private-key", KEY, "--json"])
        .args(["--blob", "--path"])
        .arg(file)
        .arg(to.to_string())
        .arg(alloy_primitives::hex::encode_prefixed(call))
        .output()
        .expect("cast send");
    assert!(
        output.status.success(),
        "cast send: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["status"], "0x1", "blob transaction reverted");
    receipt["transactionHash"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

/// The versioned hashes of the blobs of transaction `hash`.
async fn blob_hashes(l1: &DynProvider, hash: B256) -> Vec<B256> {
    let tx: serde_json::Value = l1
        .raw_request("eth_getTransactionByHash".into(), (hash,))
        .await
        .unwrap();
    serde_json::from_value(tx["blobVersionedHashes"].clone())
        .unwrap_or_else(|e| panic!("blob hashes of {tx}: {e}"))
}

/// The leaf of group `index` in the Manifest's blob hash tree
/// (`groupLeaf` of `BlobCoverage.sol`): a Batch of two groups gives the leaf
/// of the other one as the proof of a publication.
fn group_leaf(index: u32, hashes: &[B256]) -> B256 {
    let mut bytes = (keccak256(b"METIS_BLOB_GROUP_V1"), index).abi_encode_params();

    for hash in hashes {
        bytes.extend_from_slice(hash.as_slice());
    }

    keccak256(bytes)
}

fn sha_pair(left: B256, right: B256) -> B256 {
    let mut hasher = Sha256::new();
    hasher.update(left);
    hasher.update(right);
    B256::from_slice(&hasher.finalize())
}

/// A finality branch for `finalized` at `epoch` and the state root it ends
/// at: the SSZ path of generalized index 169, `finalized_checkpoint.root` of
/// a Fulu state.
fn finality_branch(finalized: &BeaconHeader, epoch: u64) -> (Vec<B256>, B256) {
    let mut first = [0u8; 32];
    first[..8].copy_from_slice(&epoch.to_le_bytes());
    let mut branch = vec![B256::from(first)];
    branch.extend((1u8..7).map(B256::repeat_byte));
    let (mut node, mut index) = (finalized.root(), 169u32);

    for sibling in &branch {
        node = match index & 1 {
            1 => sha_pair(*sibling, node),
            _ => sha_pair(node, *sibling),
        };
        index >>= 1;
    }

    assert_eq!(index, 1);
    (branch, node)
}

#[tokio::test(flavor = "multi_thread")]
async fn settlement_on_anvil() {
    let (Some(anvil_bin), Some(cast), Some((out, adapter_out))) =
        (tool("anvil"), tool("cast"), artifacts())
    else {
        eprintln!(
            "skipped: needs anvil, cast, ../metis/contracts/out and contracts/metis-verifier/out"
        );
        return;
    };
    let node = anvil(&anvil_bin).await;
    let signer: PrivateKeySigner = KEY.parse().unwrap();
    let deployer = signer.address();
    let l1 = ProviderBuilder::new()
        .wallet(EthereumWallet::from(signer))
        .connect_http(node.url.parse().unwrap())
        .erased();

    // The owner of the settlement sets publishers and provers; the owner of
    // its proxy admin, here the deployer, approves proof configurations.
    let owner_signer: PrivateKeySigner = OWNER_KEY.parse().unwrap();
    let owner = owner_signer.address();
    let as_owner = ProviderBuilder::new()
        .wallet(EthereumWallet::from(owner_signer))
        .connect_http(node.url.parse().unwrap())
        .erased();

    let own = Programs {
        aggregation_vkey: keccak256(b"aggregation vkey"),
        range_vkey: B256::with_last_byte(9),
        da_vkey: B256::with_last_byte(10),
        signature_vkey: B256::with_last_byte(11),
        config_hash: B256::with_last_byte(8),
    };
    let (network, instance) = (keccak256(b"network"), keccak256(b"instance"));
    let (version, history_version) = (1u32, 1u32);

    // A development settlement: its Genesis configuration is verified by the
    // fixtures contract, which accepts pinned pairs, and is still keyed by
    // the production hash, of no program.
    let fixtures = deploy(
        &l1,
        &out,
        "DevelopmentProofFixtures.sol/DevelopmentProofFixtures.json",
        vec![],
    )
    .await;
    let registry_instance = keccak256(b"history");
    let registry = deploy(
        &l1,
        &out,
        "HistoryRegistry.sol/HistoryRegistry.json",
        (network, registry_instance, u64::MAX, 32u64, history_version).abi_encode_params(),
    )
    .await;
    let implementation = deploy(
        &l1,
        &out,
        "L1Settlement.sol/L1Settlement.json",
        (registry, B256::ZERO, true).abi_encode_params(),
    )
    .await;
    let genesis = GenesisAnchor {
        consensusBlockID: keccak256(b"genesis block"),
        consensusStateRoot: keccak256(b"genesis cl"),
        executionBlockHash: keccak256(b"genesis el"),
        executionStateRoot: keccak256(b"genesis state"),
    };
    let mock_hash = proof_config_hash(version, history_version, B256::ZERO);
    let initialize = initializeCall {
        owner,
        network,
        instance,
        initialVersion: version,
        config: ProofApproval {
            verifier: fixtures,
            configHash: mock_hash,
        },
        program: B256::ZERO,
        anchor: genesis.clone(),
    }
    .abi_encode();
    let settlement = deploy(
        &l1,
        &out,
        "TransparentUpgradeableProxy.sol/TransparentUpgradeableProxy.default.json",
        (implementation, deployer, Bytes::from(initialize)).abi_encode_params(),
    )
    .await;
    let contract = IL1Settlement::new(settlement, &l1);

    // Startup: the configuration the settlement was initialized with, and
    // the limit of one settlement. Mock mode asks no more of it.
    assert_eq!(contract.historyRegistry().call().await.unwrap(), registry);
    assert_eq!(contract.MAX_BATCHES().call().await.unwrap(), U256::from(64));
    let route = service::stored_route(&l1, settlement, mock_hash)
        .await
        .unwrap();
    assert_eq!(
        (
            route.verifier,
            route.protocol_version,
            route.history_version,
            route.enabled
        ),
        (fixtures, version, history_version, true)
    );
    check_proof_config(mock_hash, &route, &own, None).unwrap();
    assert_eq!(
        metis_prover::history::identity(&l1, registry)
            .await
            .unwrap(),
        (network, registry_instance, history_version)
    );

    // A hash the settlement never approved, and a contract that is no
    // settlement.
    let unknown = keccak256(b"unknown configuration");
    let none = service::stored_route(&l1, settlement, unknown)
        .await
        .unwrap();
    let error = check_proof_config(unknown, &none, &own, None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("has no proof configuration"), "{error}");
    assert!(
        service::stored_route(&l1, registry, mock_hash)
            .await
            .is_err()
    );

    // The verifier adapter of the service's programs over a Ziren verifier
    // (one that accepts a single proof, from the adapter's tests). Its hash
    // is the one the settlement computes for its program.
    let verifier_hash = keccak256(b"ziren verifier");
    let ziren = deploy(
        &l1,
        &adapter_out,
        "MetisZirenVerifier.t.sol/OneProofVerifier.json",
        (
            verifier_hash,
            own.aggregation_vkey,
            Bytes::new(),
            Bytes::new(),
        )
            .abi_encode_params(),
    )
    .await;
    let adapter_programs = AdapterPrograms {
        aggregationVkey: own.aggregation_vkey,
        rangeVkeyCommitment: own.range_vkey,
        daVkeyCommitment: own.da_vkey,
        signatureVkeyCommitment: own.signature_vkey,
        configHash: own.config_hash,
    };
    let adapter = deploy(
        &l1,
        &adapter_out,
        "MetisZirenVerifier.sol/MetisZirenVerifier.json",
        (ziren, adapter_programs, version, history_version).abi_encode_params(),
    )
    .await;
    let program = program_commitment(&own, verifier_hash);
    let hash = proof_config_hash(version, history_version, program);
    let pinned = service::stored_adapter(&l1, adapter).await.unwrap();
    assert_eq!(pinned.programs, own);
    assert_eq!(pinned.proof_config_hash, hash);

    // The fixtures contract is no adapter.
    assert!(service::stored_adapter(&l1, fixtures).await.is_err());

    // Approved by the owner of the proxy admin, and by nobody else.
    let approve = approveProofConfigCall {
        version,
        historyVersion: history_version,
        config: ProofApproval {
            verifier: adapter,
            configHash: hash,
        },
        program,
    }
    .abi_encode();
    let to_settlement = |call: Vec<u8>| {
        TransactionRequest::default()
            .with_to(settlement)
            .with_input(call)
    };
    assert!(as_owner.call(to_settlement(approve.clone())).await.is_err());
    send(&l1, to_settlement(approve)).await;
    let route = service::stored_route(&l1, settlement, hash).await.unwrap();
    assert_eq!((route.verifier, route.enabled), (adapter, true));
    check_proof_config(hash, &route, &own, Some(&pinned)).unwrap();

    // A service of other programs, or of this adapter under another hash,
    // does not start.
    for other in [
        Programs {
            signature_vkey: B256::with_last_byte(12),
            ..own
        },
        Programs {
            da_vkey: B256::with_last_byte(12),
            ..own
        },
        Programs {
            range_vkey: B256::with_last_byte(12),
            ..own
        },
        Programs {
            aggregation_vkey: B256::with_last_byte(12),
            ..own
        },
        Programs {
            config_hash: B256::with_last_byte(12),
            ..own
        },
    ] {
        assert!(check_proof_config(hash, &route, &other, Some(&pinned)).is_err());
    }

    let mock_route = service::stored_route(&l1, settlement, mock_hash)
        .await
        .unwrap();
    assert!(check_proof_config(mock_hash, &mock_route, &own, Some(&pinned)).is_err());

    // Disabled, the configuration takes no settlement: no service starts
    // under it. The Genesis configuration is not affected.
    send(
        &l1,
        to_settlement(
            disableProofConfigCall {
                proofConfigHash: hash,
            }
            .abi_encode(),
        ),
    )
    .await;
    let route = service::stored_route(&l1, settlement, hash).await.unwrap();
    let error = check_proof_config(hash, &route, &own, Some(&pinned))
        .unwrap_err()
        .to_string();
    assert!(error.contains("is disabled"), "{error}");
    let hash = mock_hash;
    let route = service::stored_route(&l1, settlement, hash).await.unwrap();
    check_proof_config(hash, &route, &own, None).unwrap();

    // A history checkpoint, registered as the service does: the attested
    // header is the one the Beacon roots contract holds a root of, and the
    // finalized one is under its state root. The Beacon roots contract here
    // answers every timestamp with that root.
    let finalized = BeaconHeader {
        slot: 32,
        proposer_index: 5,
        parent_root: [1; 32],
        state_root: [2; 32],
        body_root: [3; 32],
    };
    let epoch = 1;
    let (branch, state_root) = finality_branch(&finalized, epoch);
    assert_eq!(checkpoint::branch_epoch(&branch).unwrap(), epoch);
    let observed = BeaconHeader {
        slot: 100,
        proposer_index: 6,
        parent_root: [4; 32],
        state_root: state_root.0,
        body_root: [5; 32],
    };
    let mut code = vec![0x7f];
    code.extend_from_slice(observed.root().as_slice());
    code.extend_from_slice(&[0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]);
    l1.raw_request::<_, ()>(
        "anvil_setCode".into(),
        (checkpoint::BEACON_ROOTS, Bytes::from(code)),
    )
    .await
    .unwrap();
    let checkpoint_id = checkpoint_id(
        network,
        registry_instance,
        epoch,
        finalized.slot,
        finalized.root(),
        finalized.state_root.into(),
        history_version,
    );
    let history = IHistoryRegistry::new(registry, &l1);
    assert_eq!(
        history
            .checkpointVersions(checkpoint_id)
            .call()
            .await
            .unwrap(),
        0
    );
    let register = |branch: Vec<B256>| {
        history.registerFinalizedCheckpoint(
            U256::from(1),
            checkpoint::header(&observed),
            epoch,
            checkpoint::header(&finalized),
            branch,
        )
    };
    let mut wrong = branch.clone();
    wrong[3] = B256::ZERO;
    assert!(register(wrong).call().await.is_err());
    assert_eq!(
        register(branch.clone()).call().await.unwrap(),
        checkpoint_id
    );
    let receipt = register(branch.clone())
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    assert!(receipt.status());
    assert_eq!(
        history
            .checkpointVersions(checkpoint_id)
            .call()
            .await
            .unwrap(),
        history_version
    );

    // Publications: a Batch of seven blobs in two groups, the second group
    // published first.
    for call in [
        setDAPublisherCall {
            publisher: deployer,
            authorized: true,
        }
        .abi_encode(),
        setProverCall {
            prover: deployer,
            authorized: true,
        }
        .abi_encode(),
    ] {
        send(&as_owner, to_settlement(call)).await;
    }

    let dir = std::env::temp_dir().join(format!("metis-prover-l1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let files = [dir.join("group0"), dir.join("group1")];

    // `cast` packs 31 bytes into a field element: six blobs and one.
    let six: Vec<u8> = (0..5 * 126_976 + 4096u32)
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(&files[0], six).unwrap();
    std::fs::write(&files[1], b"the last blob of the Batch").unwrap();

    // The hashes `cast` gives these files, from transactions to nobody.
    let nobody = Address::repeat_byte(0xee);
    let mut groups = Vec::new();
    for file in &files {
        let tx = blob_transaction(&cast, &node.url, file, nobody, &[]);
        groups.push(blob_hashes(&l1, tx).await);
    }

    assert_eq!((groups[0].len(), groups[1].len()), (6, 1));
    let hashes = groups.concat();
    let words = BatchManifest {
        networkInstanceId: network,
        codecAndLength: (U96::from(1) << 64) | U96::from(6 * metis_da::BLOB_CAPACITY as u64 + 1),
        authListCommitment: keccak256(b"obligations"),
        range: B256::from_slice(&[1u64, 39, 1000, 1078].map(u64::to_be_bytes).concat()),
        parentBlockId: genesis.consensusBlockID,
        lastBlockId: keccak256(b"block 39"),
        replayCommitment: keccak256(b"replay"),
        blobHashesRoot: blob_hash_root(&hashes),
    };
    let manifest = metis_da::decode_manifest(&words.abi_encode()).unwrap();
    assert_eq!(manifest.abi_encode(), words.abi_encode());
    manifest.verify_blob_hashes(&hashes).unwrap();
    assert_eq!(blob_count(&manifest).unwrap(), 7);
    let id = manifest.id();
    let leaves = [group_leaf(0, &groups[0]), group_leaf(1, &groups[1])];
    let publish = |group: u32| {
        let call = publishDACall {
            manifest: ManifestWords::abi_decode(&words.abi_encode()).unwrap(),
            groupIndex: group,
            proof: vec![leaves[1 - group as usize]],
        }
        .abi_encode();
        blob_transaction(&cast, &node.url, &files[group as usize], settlement, &call)
    };
    let bitmap = || async { contract.publishedBitmap(id).call().await.unwrap() };

    assert_eq!(bitmap().await, U256::ZERO);
    let tx = publish(1);
    assert_eq!(blob_hashes(&l1, tx).await, groups[1]);
    assert_eq!(bitmap().await, U256::from(1 << 6));
    let partial = (l1.get_block_number().await.unwrap(), bitmap().await);

    // Before a submission: the values the settlement will verify the proof
    // over are built from the claim and its state. The proof is of a Batch
    // published in full, so while a group is missing they are not the
    // proof's.
    let anchor = contract.currentAnchor().call().await.unwrap();
    assert_eq!(anchor.consensusHeight, 0);
    assert_eq!(anchor.consensusBlockID, genesis.consensusBlockID);
    let mut post = anchor.clone();
    post.consensusHeight = 39;
    post.consensusBlockID = manifest.last_block_id;
    post.consensusStateRoot = keccak256(b"state 39");
    post.executionHeight = 39;
    post.executionBlockHash = keccak256(b"block 39 el");
    post.executionStateRoot = keccak256(b"state 39 el");
    let claim = SettlementClaim {
        batches: vec![id],
        range: range_word(&manifest, &manifest),
        replayCommitment: manifest.replay_commitment,
        historyCheckpointID: checkpoint_id,
        post,
    };
    assert_eq!(claim.range, words.range);
    let schedule = contract.scheduleCommitments(version).call().await.unwrap();
    assert_ne!(schedule, B256::ZERO);
    let values = |bitmaps: &[U256]| {
        settlement_values(
            network,
            instance,
            hash,
            schedule,
            anchor.clone(),
            &claim,
            bitmaps,
        )
        .unwrap()
    };
    let guest = values(&[full_bitmap(7).unwrap()]);
    let mut committed = guest.abi_encode();
    assert_eq!(committed.len(), 28 * 32);
    committed.extend(own.words().abi_encode());
    let error = check_submission(&committed, &values(&[partial.1]), &own)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not published in full"), "{error}");

    let tx = publish(0);
    assert_eq!(blob_hashes(&l1, tx).await, groups[0]);
    assert_eq!(bitmap().await, full_bitmap(7).unwrap());
    let full = l1.get_block_number().await.unwrap();
    assert!(partial.0 < full);
    let settled = values(&[bitmap().await]);
    assert_eq!(settled, guest);
    check_submission(&committed, &settled, &own).unwrap();

    // A proof made under other programs, for another settlement or from
    // another anchor does not pass.
    let other_programs = Programs {
        range_vkey: B256::with_last_byte(12),
        ..own
    };
    assert!(check_submission(&committed, &settled, &other_programs).is_err());
    let changed = |change: &dyn Fn(&mut metis_aggregation::SettlementPublicValues)| {
        let mut other = guest.clone();
        change(&mut other);
        let mut bytes = other.abi_encode();
        bytes.extend(own.words().abi_encode());
        bytes
    };

    for other in [
        changed(&|g| g.instance = keccak256(b"another instance")),
        changed(&|g| g.proofConfigHash = unknown),
        changed(&|g| g.scheduleCommitment = B256::ZERO),
        changed(&|g| g.parent.consensusBlockID = keccak256(b"another parent")),
        changed(&|g| g.historyCheckpointID = B256::ZERO),
    ] {
        assert!(check_submission(&other, &settled, &own).is_err());
    }

    // The settlement verifies over exactly those values: as mock mode does,
    // they are pinned with a proof, and `acceptRange` takes the claim. It
    // took nothing before, and takes no other values.
    //
    // `cast` sent the blob transactions from the same account, behind the
    // nonces this provider counts, so the sends are made from a fresh one.
    let sender = ProviderBuilder::new()
        .wallet(EthereumWallet::from(
            KEY.parse::<PrivateKeySigner>().unwrap(),
        ))
        .connect_http(node.url.parse().unwrap())
        .erased();
    let pinner = IDevelopmentProofFixtures::new(fixtures, &sender);
    let encoded = Bytes::from(settled.abi_encode());
    let proof = Bytes::from(keccak256(&encoded).to_vec());
    let accepting = IL1Settlement::new(settlement, &sender);
    let accept = || accepting.acceptRange(hash, claim.clone(), proof.clone());
    assert!(accept().call().await.is_err());
    let receipt = pinner
        .pin(encoded.clone(), proof.clone())
        .send()
        .await
        .unwrap()
        .get_receipt()
        .await
        .unwrap();
    assert!(receipt.status());
    assert!(pinner.verify(encoded, proof.clone()).call().await.unwrap());

    // Under a configuration the settlement does not hold, or a checkpoint
    // that is not registered.
    assert!(
        contract
            .acceptRange(unknown, claim.clone(), proof.clone())
            .call()
            .await
            .is_err()
    );
    let mut unregistered = claim.clone();
    unregistered.historyCheckpointID = keccak256(b"no checkpoint");
    assert!(
        contract
            .acceptRange(hash, unregistered, proof.clone())
            .call()
            .await
            .is_err()
    );
    let receipt = accept().send().await.unwrap().get_receipt().await.unwrap();
    assert!(receipt.status());
    assert_eq!(contract.latestAcceptedHeight().call().await.unwrap(), 39);
    assert_eq!(contract.currentAnchor().call().await.unwrap(), claim.post);
    assert_eq!(
        contract.latestAcceptedExecutionTime().call().await.unwrap(),
        1078
    );

    // The index: the Batch from `BatchRegistered`, its publications from
    // `DAPublished` and the transactions' blob hashes, and the checkpoint.
    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("index not checked: TEST_DATABASE_URL is not set");
        return;
    };
    let db = Db::connect(
        &url,
        l1.get_chain_id().await.unwrap(),
        settlement,
        metis_prover::db::RequestMode::Mock,
    )
    .await
    .unwrap();
    let indexer = Indexer {
        provider: l1.clone(),
        settlement,
        registry,
        start_block: 0,
        tag: BlockNumberOrTag::Latest,
    };
    assert!(indexer.sync(&db).await.unwrap() >= full);

    // A second pass finds nothing new.
    indexer.sync(&db).await.unwrap();
    let batch = db.batch(id).await.unwrap();
    assert_eq!(batch.manifest, manifest.abi_encode());
    assert_eq!(
        (batch.start_height, batch.end_height, batch.blob_count),
        (1, 39, 7)
    );
    let found = db.batches_at(1, genesis.consensusBlockID).await.unwrap();
    assert_eq!(found.len(), 1);
    let pubs = db.publications(id).await.unwrap();
    assert_eq!(pubs.len(), 2);
    assert_eq!((pubs[0].blob_offset, pubs[1].blob_offset), (6, 0));
    assert_eq!(pubs[0].l1_block_number as u64, partial.0);
    assert_eq!(pubs[1].l1_block_number as u64, full);
    assert_eq!(published(7, &pubs[..1]).unwrap(), None);
    let done = published(7, &pubs).unwrap().unwrap();
    assert_eq!(done.hashes, hashes);
    assert_eq!(done.completed_by, 1);
    assert_eq!(published_bitmap(&pubs).unwrap(), bitmap().await);
    assert_eq!(published_bitmap(&pubs[..1]).unwrap(), partial.1);
    let registered = db
        .checkpoint(registry, checkpoint_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((registered.epoch, registered.slot), (epoch, finalized.slot));
    let _ = std::fs::remove_dir_all(&dir);
}

//! Bindings for the contracts the service reads and calls: Metis's
//! `L1Settlement` and `HistoryRegistry` (`contracts/contracts/l1`) and the
//! verifier adapter of a proof configuration (`MetisZirenVerifier`), and the
//! checks the service makes against them before it proves and before it
//! submits.
use alloy::sol;
use alloy_primitives::{Address, B256, U256};
use alloy_sol_types::SolValue;
use anyhow::{Result, ensure};
use metis_aggregation::{ProgramWords, SettlementPublicValues};

sol! {
    /// `L1Settlement.sol`.
    #[derive(Debug, PartialEq, Eq)]
    struct OutboxCheckpoint {
        bool present;
        bytes32 identity;
        bytes32 root;
        uint64 count;
    }

    /// `L1Settlement.sol`.
    #[derive(Debug, PartialEq, Eq)]
    struct StateAnchor {
        uint64 consensusHeight;
        bytes32 consensusBlockID;
        bytes32 consensusStateRoot;
        uint64 executionHeight;
        bytes32 executionBlockHash;
        bytes32 executionStateRoot;
        OutboxCheckpoint outbox;
    }

    /// `BatchManifest.sol`: eight static words, the bytes a BatchID is of.
    #[derive(Debug, PartialEq, Eq)]
    struct BatchManifest {
        bytes32 networkInstanceId;
        uint96 codecAndLength;
        bytes32 authListCommitment;
        bytes32 range;
        bytes32 parentBlockId;
        bytes32 lastBlockId;
        bytes32 replayCommitment;
        bytes32 blobHashesRoot;
    }

    /// `L1Settlement.sol`: what a prover claims in `acceptRange`, the
    /// settlement public values `L1Settlement` cannot derive from its own
    /// state. The contract fills in its network and instance, its current
    /// anchor as the parent, the proof configuration the call names, the
    /// schedule commitment of the protocol version of `range` and the
    /// publication words of `batches`, the IDs of the settled Batches in
    /// height order, which it also folds into the commitment the proof
    /// carries.
    #[derive(Debug, PartialEq, Eq)]
    struct SettlementClaim {
        bytes32[] batches;
        bytes32 range;
        bytes32 replayCommitment;
        bytes32 historyCheckpointID;
        StateAnchor post;
    }

    #[sol(rpc)]
    interface IL1Settlement {
        event BatchRegistered(bytes32 indexed batchID, BatchManifest manifest);
        event DAPublished(bytes32 indexed batchID, uint32 groupIndex);

        function latestAcceptedHeight() external view returns (uint64);
        function latestAcceptedExecutionTime() external view returns (uint64);
        function currentAnchor() external view returns (StateAnchor memory anchor);
        function network() external view returns (bytes32);
        function settlementInstance() external view returns (bytes32);
        function historyRegistry() external view returns (address);
        function publishedBitmap(bytes32 batchID) external view returns (uint256);
        function MAX_BATCHES() external view returns (uint256);
        function proofConfigs(bytes32 proofConfigHash)
            external
            view
            returns (address verifier, uint32 protocolVersion, uint32 historyVersion, bool enabled);
        function scheduleCommitments(uint32 version) external view returns (bytes32);
        function initialProtocolVersion() external view returns (uint32);
        function upgradeCount() external view returns (uint256);
        function upgrades(uint256 index) external view returns (uint64 timestamp, uint32 version);
        function versionAt(uint64 timestamp) external view returns (uint32);
        function outboxDomain() external view returns (bytes32);
        function acceptRange(bytes32 proofConfigHash, SettlementClaim calldata claim, bytes calldata proof) external;
    }

    /// `HistoryRegistry.sol`: a `BeaconBlockHeader`.
    #[derive(Debug, PartialEq, Eq)]
    struct Header {
        uint64 slot;
        uint64 proposerIndex;
        bytes32 parentRoot;
        bytes32 stateRoot;
        bytes32 bodyRoot;
    }

    #[sol(rpc)]
    interface IHistoryRegistry {
        event CheckpointRegistered(
            bytes32 indexed id, uint64 epoch, uint64 slot, bytes32 blockRoot, bytes32 stateRoot, uint32 historyVersion
        );
        function checkpointVersions(bytes32 id) external view returns (uint32);
        function network() external view returns (bytes32);
        function instance() external view returns (bytes32);
        function historyVersion() external view returns (uint32);
        function registerFinalizedCheckpoint(
            uint256 timestamp,
            Header calldata observed,
            uint64 epoch,
            Header calldata finalized,
            bytes32[] calldata branch
        ) external returns (bytes32 id);
    }

    /// `MetisZirenVerifier.sol` (`contracts/metis-verifier`): the verifier of
    /// one proof configuration. It verifies a Ziren proof of the aggregation
    /// program over the public values `L1Settlement` gives it followed by
    /// the four words it pins.
    #[sol(rpc)]
    interface IMetisZirenVerifier {
        function verifier() external view returns (address);
        function aggregationVkey() external view returns (bytes32);
        function rangeVkeyCommitment() external view returns (bytes32);
        function daVkeyCommitment() external view returns (bytes32);
        function signatureVkeyCommitment() external view returns (bytes32);
        function configHash() external view returns (bytes32);
        function proofConfigHash() external view returns (bytes32);
        function verify(bytes calldata publicValues, bytes calldata proof) external view returns (bool);
    }

    /// The entry of a Solidity shrink verifier.
    #[sol(rpc)]
    interface IShrinkVerifier {
        function VERIFIER_HASH() external view returns (bytes32);
        /// The first of the two transactions of a proof: everything but the
        /// Merkle walks, whose claims it keeps for its sender.
        function prepare(bytes32 programVKey, bytes calldata wire, bytes32 outputDigest) external;
        /// What the last `prepare` of `sender` kept.
        function prepared(address sender) external view returns (bytes32);
    }

    /// Metis `contracts/dev/l1/DevelopmentProofFixtures.sol`: the verifier of
    /// a development settlement. It accepts exactly the `(values, proof)`
    /// pairs its deployer pinned. Used in mock mode.
    #[sol(rpc)]
    interface IDevelopmentProofFixtures {
        function pin(bytes calldata values, bytes calldata proof) external;
        function verify(bytes calldata values, bytes calldata proof) external view returns (bool);
    }
}

impl From<StateAnchor> for metis_aggregation::StateAnchor {
    fn from(a: StateAnchor) -> Self {
        Self {
            consensusHeight: a.consensusHeight,
            consensusBlockID: a.consensusBlockID,
            consensusStateRoot: a.consensusStateRoot,
            executionHeight: a.executionHeight,
            executionBlockHash: a.executionBlockHash,
            executionStateRoot: a.executionStateRoot,
            outbox: metis_aggregation::OutboxCheckpoint {
                present: a.outbox.present,
                identity: a.outbox.identity,
                root: a.outbox.root,
                count: a.outbox.count,
            },
        }
    }
}

impl From<metis_aggregation::StateAnchor> for StateAnchor {
    fn from(a: metis_aggregation::StateAnchor) -> Self {
        Self {
            consensusHeight: a.consensusHeight,
            consensusBlockID: a.consensusBlockID,
            consensusStateRoot: a.consensusStateRoot,
            executionHeight: a.executionHeight,
            executionBlockHash: a.executionBlockHash,
            executionStateRoot: a.executionStateRoot,
            outbox: OutboxCheckpoint {
                present: a.outbox.present,
                identity: a.outbox.identity,
                root: a.outbox.root,
                count: a.outbox.count,
            },
        }
    }
}

/// The claim `acceptRange` takes for the aggregation guest's output over
/// `batches`, the IDs of the Batches it aggregated, in height order, and
/// `range`, their packed heights and execution times
/// (`metis_aggregation::range_word`). The guest commits the fold of the IDs
/// and a commitment over the range; the settlement computes both again and
/// verifies the proof over the result, so a list or a range that is not the
/// guest's is rejected. The rest of what the guest commits is not submitted:
/// `L1Settlement` builds it from its own state.
pub fn settlement_claim(
    guest: &SettlementPublicValues,
    batches: Vec<B256>,
    range: B256,
) -> SettlementClaim {
    SettlementClaim {
        batches,
        range,
        replayCommitment: guest.replayCommitment,
        historyCheckpointID: guest.historyCheckpointID,
        post: guest.post.clone().into(),
    }
}

/// What the service proves under, and what the verifier adapter of a proof
/// configuration pins: the program keys and the configuration hash of the
/// range proofs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Programs {
    /// On-chain key of the aggregation program (`aggregationVkey`).
    pub aggregation_vkey: B256,
    pub range_vkey: B256,
    pub da_vkey: B256,
    pub signature_vkey: B256,
    pub config_hash: B256,
}

impl Programs {
    /// The four words the aggregation guest commits after the settlement
    /// public values, and the adapter appends to them.
    pub fn words(&self) -> ProgramWords {
        ProgramWords {
            rangeVkeyCommitment: self.range_vkey,
            daVkeyCommitment: self.da_vkey,
            signatureVkeyCommitment: self.signature_vkey,
            configHash: self.config_hash,
        }
    }
}

/// A proof configuration as `L1Settlement.proofConfigs` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// The verifier `acceptRange` calls: the adapter, or in mock mode
    /// Metis's development fixtures. Zero for a hash that was never approved.
    pub verifier: Address,
    /// The protocol version whose Batches settle under the configuration.
    pub protocol_version: u32,
    /// The History version of the checkpoints it accepts.
    pub history_version: u32,
    pub enabled: bool,
}

/// What the verifier adapter of a proof configuration answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adapter {
    pub programs: Programs,
    /// The configuration the adapter says it verifies.
    pub proof_config_hash: B256,
}

/// Startup check: the settlement holds the proof configuration `hash`,
/// enabled (`route`, what `proofConfigs(hash)` returned), and its verifier
/// adapter pins exactly the service's programs (`own`) and configuration
/// hash. A proof made under anything else would be rejected by `acceptRange`,
/// so the service does not start.
///
/// Mock mode makes no proof and the verifier of a development settlement
/// accepts pinned pairs, so there the configuration must only be approved
/// and enabled (`adapter` is `None`).
pub fn check_proof_config(
    hash: B256,
    route: &Route,
    own: &Programs,
    adapter: Option<&Adapter>,
) -> Result<()> {
    ensure!(
        route.verifier != Address::ZERO,
        "the settlement has no proof configuration {hash}"
    );
    ensure!(
        route.enabled,
        "the proof configuration {hash} of the settlement is disabled"
    );
    let Some(adapter) = adapter else {
        return Ok(());
    };
    ensure!(
        adapter.proof_config_hash == hash,
        "the verifier {} is of proof configuration {}, not {hash}",
        route.verifier,
        adapter.proof_config_hash
    );
    let stored = &adapter.programs;
    ensure!(
        stored.config_hash == own.config_hash,
        "config hash {} differs from the proof configuration's {}",
        own.config_hash,
        stored.config_hash
    );
    for (program, own, stored) in [
        ("aggregation", own.aggregation_vkey, stored.aggregation_vkey),
        ("range", own.range_vkey, stored.range_vkey),
        ("DA", own.da_vkey, stored.da_vkey),
        ("signature", own.signature_vkey, stored.signature_vkey),
    ] {
        ensure!(
            own == stored,
            "{program} program key {own} differs from the proof configuration's {stored}: \
             the ELF is not the one the configuration was approved for"
        );
    }
    Ok(())
}

/// The public values `L1Settlement.acceptRange` verifies a proof over for
/// `claim` under the proof configuration `proof_config_hash`: its network
/// and instance, `parent` its current anchor, `schedule` the commitment it
/// holds for the protocol version of the claim's range, and `bitmaps` what
/// `publishedBitmap` holds for each Batch of the claim.
pub fn settlement_values(
    network: B256,
    instance: B256,
    proof_config_hash: B256,
    schedule: B256,
    parent: StateAnchor,
    claim: &SettlementClaim,
    bitmaps: &[U256],
) -> Result<SettlementPublicValues> {
    Ok(SettlementPublicValues {
        network,
        instance,
        proofConfigHash: proof_config_hash,
        scheduleCommitment: schedule,
        batchCommitment: metis_aggregation::batch_commitment(&claim.batches)?,
        replayCommitment: claim.replayCommitment,
        rangePublicationCommitment: metis_da_blob::settlement::range_publication_commitment(
            claim.range,
            bitmaps,
        ),
        historyCheckpointID: claim.historyCheckpointID,
        parent: parent.into(),
        post: claim.post.clone().into(),
    })
}

/// Bytes of `abi.encode(SettlementPublicValues)`: 28 words.
pub const SETTLEMENT_VALUES_BYTES: usize = 28 * 32;

/// Pre-submission check. `committed` are the bytes the aggregation proof
/// commits: `abi.encode(SettlementPublicValues)` and the four program words.
/// `settlement` is what `L1Settlement` will verify the proof over
/// ([`settlement_values`]), and `own` the programs of the service.
///
/// A real proof verifies only over the bytes it commits, so the first part
/// must be the settlement's: its network, instance and current anchor as the
/// parent, the proof configuration, the schedule commitment, the claim and
/// the publication of every Batch in full. The four words must be the ones
/// the adapter appends, which the startup check found to be the service's.
/// Otherwise `acceptRange` would revert.
pub fn check_submission(
    committed: &[u8],
    settlement: &SettlementPublicValues,
    own: &Programs,
) -> Result<()> {
    ensure!(
        committed.len() == SETTLEMENT_VALUES_BYTES + 4 * 32,
        "aggregation public values of {} bytes",
        committed.len()
    );
    let (values, words) = committed.split_at(SETTLEMENT_VALUES_BYTES);
    let guest = SettlementPublicValues::abi_decode(values)
        .map_err(|e| anyhow::anyhow!("aggregation public values: {e}"))?;
    for (what, same) in [
        ("network", guest.network == settlement.network),
        ("settlement instance", guest.instance == settlement.instance),
        (
            "proof configuration",
            guest.proofConfigHash == settlement.proofConfigHash,
        ),
        (
            "protocol schedule",
            guest.scheduleCommitment == settlement.scheduleCommitment,
        ),
        ("parent anchor", guest.parent == settlement.parent),
        (
            "range, or a Batch that is not published in full",
            guest.rangePublicationCommitment == settlement.rangePublicationCommitment,
        ),
    ] {
        ensure!(
            same,
            "the settlement would verify other public values than the proof is about: another {what}"
        );
    }
    ensure!(
        guest == *settlement,
        "the settlement would verify other public values than the proof is about"
    );
    ensure!(
        words == own.words().abi_encode(),
        "the proof commits other program keys or another config hash than the service's"
    );
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use alloy_primitives::keccak256;
    use alloy_sol_types::{SolCall, SolEvent};

    pub(crate) fn anchor(h: u64) -> metis_aggregation::StateAnchor {
        metis_aggregation::StateAnchor {
            consensusHeight: h,
            consensusBlockID: B256::repeat_byte(h as u8),
            consensusStateRoot: B256::repeat_byte(2),
            executionHeight: h,
            executionBlockHash: B256::repeat_byte(3),
            executionStateRoot: B256::repeat_byte(4),
            outbox: metis_aggregation::OutboxCheckpoint {
                present: true,
                identity: B256::repeat_byte(5),
                root: B256::repeat_byte(6),
                count: 7,
            },
        }
    }

    pub(crate) fn guest() -> SettlementPublicValues {
        SettlementPublicValues {
            network: B256::repeat_byte(0x10),
            instance: B256::repeat_byte(0x11),
            proofConfigHash: B256::repeat_byte(0x12),
            scheduleCommitment: B256::repeat_byte(0x13),
            batchCommitment: B256::repeat_byte(0x14),
            replayCommitment: B256::repeat_byte(0x15),
            rangePublicationCommitment: B256::repeat_byte(0x16),
            historyCheckpointID: B256::repeat_byte(0x17),
            parent: anchor(9),
            post: anchor(20),
        }
    }

    fn programs() -> Programs {
        Programs {
            aggregation_vkey: B256::repeat_byte(1),
            range_vkey: B256::repeat_byte(2),
            da_vkey: B256::repeat_byte(3),
            signature_vkey: B256::repeat_byte(4),
            config_hash: B256::repeat_byte(5),
        }
    }

    #[test]
    fn claim_is_what_the_settlement_cannot_derive() {
        let guest = guest();
        let ids = vec![B256::repeat_byte(0x21), B256::repeat_byte(0x22)];
        let range = B256::repeat_byte(0x23);
        let claim = settlement_claim(&guest, ids.clone(), range);

        // Same encoding as Metis's `SettlementClaim` built field by field.
        let expected = (
            ids.clone(),
            range,
            guest.replayCommitment,
            guest.historyCheckpointID,
            StateAnchor::from(guest.post.clone()),
        )
            .abi_encode_params();
        assert_eq!(claim.abi_encode_params(), expected);

        // 14 words, the length of the list and one word for each Batch.
        assert_eq!(claim.abi_encode_params().len(), (14 + 1 + ids.len()) * 32);
        assert_eq!(claim.batches, ids);
        assert_eq!(metis_aggregation::StateAnchor::from(claim.post), guest.post);

        // The settlement's: eight words and two anchors.
        assert_eq!(guest.abi_encode().len(), SETTLEMENT_VALUES_BYTES);
    }

    /// The values the settlement verifies over are the claim's and its own.
    #[test]
    fn settlement_values_are_the_claim_and_the_settlement_state() {
        let guest = guest();
        let ids = vec![B256::repeat_byte(0x21), B256::repeat_byte(0x22)];
        let range = B256::repeat_byte(0x23);
        let claim = settlement_claim(&guest, ids.clone(), range);
        let bitmaps = [U256::from(3), U256::from(1)];
        let values = settlement_values(
            guest.network,
            guest.instance,
            guest.proofConfigHash,
            guest.scheduleCommitment,
            guest.parent.clone().into(),
            &claim,
            &bitmaps,
        )
        .unwrap();
        assert_eq!(
            values.batchCommitment,
            metis_aggregation::batch_commitment(&ids).unwrap()
        );
        assert_eq!(
            values.rangePublicationCommitment,
            keccak256(
                (
                    keccak256(b"METIS_RANGE_PUBLICATION_V1"),
                    range,
                    bitmaps.to_vec()
                )
                    .abi_encode_params()
            )
        );
        assert_eq!(values.parent, guest.parent);
        assert_eq!(values.post, guest.post);

        // No Batch, or one named twice, is no claim.
        let none = settlement_claim(&guest, vec![], range);
        assert!(
            settlement_values(
                guest.network,
                guest.instance,
                guest.proofConfigHash,
                guest.scheduleCommitment,
                guest.parent.clone().into(),
                &none,
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn submission_needs_the_values_the_proof_commits() {
        type Change = fn(&mut SettlementPublicValues);
        let guest = guest();
        let own = programs();
        let mut committed = guest.abi_encode();
        committed.extend(own.words().abi_encode());
        check_submission(&committed, &guest, &own).unwrap();

        // The settlement moved on, is another one, or holds other values.
        let settlement: [(Change, &str); 7] = [
            (|v| v.parent.consensusHeight += 1, "parent anchor"),
            (|v| v.network = B256::ZERO, "network"),
            (|v| v.instance = B256::ZERO, "settlement instance"),
            (|v| v.proofConfigHash = B256::ZERO, "proof configuration"),
            (|v| v.scheduleCommitment = B256::ZERO, "protocol schedule"),
            (
                |v| v.rangePublicationCommitment = B256::ZERO,
                "not published in full",
            ),
            (|v| v.batchCommitment = B256::ZERO, "is about"),
        ];

        for (change, what) in settlement {
            let mut other = guest.clone();
            change(&mut other);
            let error = check_submission(&committed, &other, &own)
                .unwrap_err()
                .to_string();
            assert!(error.contains("is about"), "{error}");
            assert!(error.contains(what), "{error}");
        }

        // The proof was made under other programs than the adapter pins.
        let mut other = own;
        other.da_vkey = B256::ZERO;
        let error = check_submission(&committed, &guest, &other)
            .unwrap_err()
            .to_string();
        assert!(error.contains("other program keys"), "{error}");

        // Bytes that are not the encoding.
        assert!(check_submission(&committed[1..], &guest, &own).is_err());
        assert!(check_submission(&committed[..SETTLEMENT_VALUES_BYTES], &guest, &own).is_err());
    }

    #[test]
    fn proof_configuration_must_hold_the_service_programs() {
        let own = programs();
        let hash = B256::repeat_byte(6);
        let route = Route {
            verifier: Address::repeat_byte(7),
            protocol_version: 1,
            history_version: 1,
            enabled: true,
        };
        let adapter = Adapter {
            programs: own,
            proof_config_hash: hash,
        };
        check_proof_config(hash, &route, &own, Some(&adapter)).unwrap();
        check_proof_config(hash, &route, &own, None).unwrap();

        let other = B256::repeat_byte(9);
        type Change = fn(&mut Adapter, B256);
        let cases: [(Change, &str); 6] = [
            (
                |a, v| a.programs.aggregation_vkey = v,
                "aggregation program key",
            ),
            (|a, v| a.programs.range_vkey = v, "range program key"),
            (|a, v| a.programs.da_vkey = v, "DA program key"),
            (
                |a, v| a.programs.signature_vkey = v,
                "signature program key",
            ),
            (|a, v| a.programs.config_hash = v, "config hash"),
            (|a, v| a.proof_config_hash = v, "the verifier"),
        ];
        for (change, start) in cases {
            let mut a = adapter;
            change(&mut a, other);
            let error = check_proof_config(hash, &route, &own, Some(&a))
                .unwrap_err()
                .to_string();
            assert!(error.starts_with(start), "{error}");
        }

        // A hash that was never approved reads as zeros; a disabled one
        // keeps its verifier.
        let unset = Route {
            verifier: Address::ZERO,
            protocol_version: 0,
            history_version: 0,
            enabled: false,
        };
        let disabled = Route {
            enabled: false,
            ..route
        };

        for adapter in [Some(&adapter), None] {
            let error = check_proof_config(hash, &unset, &own, adapter)
                .unwrap_err()
                .to_string();
            assert!(error.contains("has no proof configuration"), "{error}");
            let error = check_proof_config(hash, &disabled, &own, adapter)
                .unwrap_err()
                .to_string();
            assert!(error.contains("is disabled"), "{error}");
        }
    }

    /// Directory of Metis's compiled contracts (`forge build`), if built.
    pub(crate) fn artifacts() -> Option<std::path::PathBuf> {
        let out =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../metis/contracts/out");
        if out.join("L1Settlement.sol/L1Settlement.json").exists() {
            Some(out)
        } else {
            eprintln!("skipped: {} is not built", out.display());
            None
        }
    }

    /// The bindings name functions and events of Metis's compiled contracts:
    /// every selector and event topic used here is in their ABI. Skipped
    /// when the artifacts are not built.
    #[test]
    fn bindings_match_the_compiled_contracts() {
        let Some(out) = artifacts() else { return };
        fn kind(input: &serde_json::Value) -> String {
            let t = input["type"].as_str().unwrap();
            match t.strip_prefix("tuple") {
                Some(suffix) => {
                    let inner: Vec<String> = input["components"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(kind)
                        .collect();
                    format!("({}){suffix}", inner.join(","))
                }
                None => t.to_owned(),
            }
        }
        let signatures = |artifact: &str| -> Vec<String> {
            let json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(out.join(artifact)).unwrap()).unwrap();
            json["abi"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == "function" || item["type"] == "event")
                .map(|item| {
                    let inputs: Vec<String> = item["inputs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(kind)
                        .collect();
                    format!("{}({})", item["name"].as_str().unwrap(), inputs.join(","))
                })
                .collect()
        };

        // The binding's selector is the hash of its signature, so finding
        // the signature in the ABI is enough.
        macro_rules! has {
            ($abi:expr, $($item:ty),+ $(,)?) => {$(
                assert!(
                    $abi.iter().any(|s| s == <$item>::SIGNATURE),
                    "{} is not in the ABI",
                    <$item>::SIGNATURE
                );
            )+};
        }
        assert_eq!(
            IL1Settlement::acceptRangeCall::SELECTOR,
            keccak256(IL1Settlement::acceptRangeCall::SIGNATURE)[..4]
        );

        let abi = signatures("L1Settlement.sol/L1Settlement.json");
        use IL1Settlement::*;
        has!(
            abi,
            acceptRangeCall,
            proofConfigsCall,
            scheduleCommitmentsCall,
            initialProtocolVersionCall,
            upgradeCountCall,
            upgradesCall,
            versionAtCall,
            MAX_BATCHESCall,
            currentAnchorCall,
            publishedBitmapCall,
            historyRegistryCall,
            IL1Settlement::networkCall,
            settlementInstanceCall,
            outboxDomainCall,
            latestAcceptedHeightCall,
            latestAcceptedExecutionTimeCall,
            BatchRegistered,
            DAPublished,
        );
        let abi = signatures("HistoryRegistry.sol/HistoryRegistry.json");
        use IHistoryRegistry::*;
        has!(
            abi,
            checkpointVersionsCall,
            instanceCall,
            historyVersionCall,
            registerFinalizedCheckpointCall,
            IHistoryRegistry::networkCall,
            CheckpointRegistered,
        );
        let abi = signatures("DevelopmentProofFixtures.sol/DevelopmentProofFixtures.json");
        has!(
            abi,
            IDevelopmentProofFixtures::pinCall,
            IDevelopmentProofFixtures::verifyCall
        );
    }
}

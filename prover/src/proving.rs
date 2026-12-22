//! Proving with the Ziren SDK: in this process, on a proving network that
//! the SDK sends the program and its input to, or by another process that
//! takes requests from a spool directory (see [`Spool`]).
//!
//! DA, signature and range proofs are compressed, so that the aggregation
//! guest can verify them recursively; the aggregation proof is Groth16, PLONK or a
//! compact shrink proof for the on-chain verifier. In mock mode every guest is only
//! executed: proofs are placeholders, and the aggregation skips the recursive
//! checks. A proving network makes compressed and Groth16 proofs, so the
//! aggregation proof is Groth16 there, or a compressed proof this process shrinks.
//!
//! The cpu, cuda and spool backends make a shrink proof as one proof of the
//! SDK's shrink mode, so the shrink runs where the proof is made: on the GPU
//! server of a cuda backend or of a cuda spool prover. A proving network makes
//! a compressed proof of the aggregation, which this process shrinks on its
//! CPUs. [`shrink_packet`] takes either.
use alloy_primitives::{Address, B256, keccak256};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use ziren_shrink_export::{
    depth_first::SENDER_AT,
    wire::{Mode, Profile},
};
use zkm_pcs::{ZKMProverOpts, shrink::ShrinkVerifierData};
use zkm_prover::{CompactShrink, Keccak256Suite};
use zkm_sdk::{
    HashableKey, NetworkProver, Prover as _, ProverClient, ZKMProof, ZKMProofWithPublicValues,
    ZKMProvingKey, ZKMPublicValues, ZKMStdin, ZKMVerifyingKey,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Backend {
    /// Execute only; placeholder proofs.
    Mock,
    /// Local CPU proving.
    Cpu,
    /// Local GPU proving (Ziren's CUDA prover server).
    Cuda,
    /// A Ziren proving network. The programs are set up locally for their
    /// keys; the proofs are requested over RPC and polled.
    Network,
    /// Another process proves: each request is a directory under the spool
    /// directory, and its proof is read back from there. For a machine whose
    /// GPUs are only given to scheduled jobs without network access.
    Spool,
}

/// How to reach the proving network of [`Backend::Network`].
#[derive(Debug, Clone, Default)]
pub struct Network {
    /// gRPC endpoint; `https://` uses TLS.
    pub endpoint: Option<String>,
    /// File holding the user token sent with every request.
    pub token_file: Option<String>,
    /// Give up on a proof after this long. None waits without limit.
    pub timeout: Option<Duration>,
}

impl Network {
    /// The settings a network backend cannot start without, and the proof
    /// system it cannot make.
    pub fn check(&self, aggregation_mode: AggregationMode) -> Result<(&str, &str)> {
        let endpoint = self
            .endpoint
            .as_deref()
            .filter(|v| !v.is_empty())
            .context("the network backend needs ENDPOINT")?;
        let token_file = self
            .token_file
            .as_deref()
            .filter(|v| !v.is_empty())
            .context("the network backend needs FLEET_TOKEN_FILE")?;
        anyhow::ensure!(
            aggregation_mode != AggregationMode::Plonk,
            "the proving network makes Groth16 proofs, not PLONK"
        );
        Ok((endpoint, token_file))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum AggregationMode {
    Groth16,
    Plonk,
    /// A compact shrink proof with Keccak-256 commitments, for the Solidity
    /// shrink verifier. The cpu, cuda and spool backends make it; of a proving
    /// network this process shrinks a compressed proof.
    Shrink,
}

pub struct Program {
    pub elf: Vec<u8>,
    pub pk: ZKMProvingKey,
    pub vk: ZKMVerifyingKey,
}

impl Program {
    /// The key digest guests commit (`vkey_commitment` input), eight words.
    pub fn vkey_words(&self) -> [u32; 8] {
        self.vk.hash_u32()
    }

    /// The on-chain program key (BN254 hash), as `aggregationVkey` of a Metis `ProofConfig`.
    pub fn vkey_bytes32(&self) -> B256 {
        self.vk.bytes32().parse().expect("bytes32 is hex")
    }
}

/// The program a sub-proof of an aggregation is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sub {
    Da,
    Signature,
    Range,
}

/// Paths of the four guest ELFs, as built by `guest/build.sh`.
#[derive(Debug, Clone, Copy)]
pub struct Elfs<'a> {
    pub da: &'a Path,
    pub signature: &'a Path,
    pub range: &'a Path,
    pub aggregation: &'a Path,
}

pub struct Prover {
    pub client: ProverClient,
    pub backend: Backend,
    pub aggregation_mode: AggregationMode,
    /// Limit of one network or spooled proof.
    pub timeout: Option<Duration>,
    /// Spool directory of [`Backend::Spool`].
    pub spool: Option<Spool>,
    /// Where every shrink proof is left for the verifier build ([`shrink_packet`]).
    pub shrink_export: Option<PathBuf>,
    pub da: Program,
    pub signature: Program,
    pub range: Program,
    pub aggregation: Program,
}

/// A finished proof: what the guest committed and the stored proof bytes.
pub struct Proved {
    pub public_values: Vec<u8>,
    /// bincode of the `ZKMProofWithPublicValues`, or of the [`ShrinkPacket`]
    /// of a shrink aggregation.
    pub proof: Vec<u8>,
    pub cycles: Option<u64>,
    pub duration_ms: u64,
}

impl Prover {
    pub fn new(
        backend: Backend,
        aggregation_mode: AggregationMode,
        network: &Network,
        spool: Option<Spool>,
        shrink_export: Option<&Path>,
        elfs: Elfs<'_>,
    ) -> Result<Self> {
        anyhow::ensure!(
            spool.is_some() == (backend == Backend::Spool),
            "the spool backend, and no other, needs a spool directory"
        );
        let client = match backend {
            Backend::Mock => ProverClient::mock(),
            // Spool: this process only sets the programs up, for their keys.
            Backend::Cpu | Backend::Spool => ProverClient::cpu(),
            Backend::Cuda => ProverClient::cuda(),
            Backend::Network => {
                let (endpoint, token_file) = network.check(aggregation_mode)?;
                ProverClient {
                    prover: Box::new(NetworkProver::with_overrides(
                        Some(token_file.to_owned()),
                        Some(endpoint.to_owned()),
                    )?),
                }
            }
        };
        let load = |path: &Path| -> Result<Program> {
            let elf = std::fs::read(path).with_context(|| {
                format!(
                    "read guest ELF {} (build the guests with guest/build.sh)",
                    path.display()
                )
            })?;
            let (pk, vk) = client.setup(&elf);
            Ok(Program { elf, pk, vk })
        };
        Ok(Self {
            da: load(elfs.da)?,
            signature: load(elfs.signature)?,
            range: load(elfs.range)?,
            aggregation: load(elfs.aggregation)?,
            client,
            backend,
            aggregation_mode,
            timeout: network.timeout,
            spool,
            shrink_export: shrink_export.map(Path::to_path_buf),
        })
    }

    fn cycles(&self, elf: &[u8], stdin: &ZKMStdin) -> Result<u64> {
        let (_, report) = self
            .client
            .execute(elf, stdin)
            .set_skip_deferred_proof_verification(true)
            .run()?;
        Ok(report.total_instruction_count())
    }

    fn finish(
        proof: ZKMProofWithPublicValues,
        cycles: Option<u64>,
        start: Instant,
    ) -> Result<Proved> {
        Ok(Proved {
            public_values: proof.public_values.to_vec(),
            proof: bincode::serialize(&proof)?,
            cycles,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// The program of a sub-proof kind.
    pub fn program(&self, sub: Sub) -> &Program {
        match sub {
            Sub::Da => &self.da,
            Sub::Signature => &self.signature,
            Sub::Range => &self.range,
        }
    }

    /// A compressed proof of the DA, signature or range guest.
    pub fn prove_compressed(&self, program: &Program, stdin: ZKMStdin) -> Result<Proved> {
        let start = Instant::now();
        let cycles = (self.backend == Backend::Mock)
            .then(|| self.cycles(&program.elf, &stdin))
            .transpose()?;
        if let Some(spool) = &self.spool {
            let proof = spool.prove(ProofKind::Compressed, &program.elf, &stdin, self.timeout)?;
            return Self::finish(proof, cycles, start);
        }

        let mut prove = self.client.prove(&program.pk, stdin).compressed();
        if let Some(timeout) = self.timeout {
            prove = prove.timeout(timeout);
        }
        let proof = prove.run()?;
        Self::finish(proof, cycles, start)
    }

    /// The aggregation proof. `subproofs` are the stored compressed proofs in
    /// the order the guest verifies them: every DA proof, then every
    /// signature proof, then every range proof
    /// (`inputs::aggregation_parts`). They are written to the stdin in that
    /// order, each with the key of its program.
    pub fn prove_aggregation(
        &self,
        mut stdin: ZKMStdin,
        subproofs: &[(Vec<u8>, Sub)],
    ) -> Result<Proved> {
        let start = Instant::now();
        let mock = self.backend == Backend::Mock;
        if !mock {
            for (bytes, sub) in subproofs {
                let proof: ZKMProofWithPublicValues = bincode::deserialize(bytes)?;
                let ZKMProof::Compressed(reduced) = proof.proof else {
                    anyhow::bail!("sub-proof is not compressed");
                };
                stdin.write_proof(*reduced, self.program(*sub).vk.vk.clone());
            }
        }

        let cycles = mock
            .then(|| self.cycles(&self.aggregation.elf, &stdin))
            .transpose()?;
        let shrink = self.aggregation_mode == AggregationMode::Shrink;
        if let Some(spool) = &self.spool {
            let kind = match self.aggregation_mode {
                AggregationMode::Groth16 => ProofKind::Groth16,
                AggregationMode::Plonk => ProofKind::Plonk,
                AggregationMode::Shrink => ProofKind::Shrink,
            };
            let proof = spool.prove(kind, &self.aggregation.elf, &stdin, self.timeout)?;
            if shrink {
                return self.finish_shrink(proof, cycles, start);
            }
            return Self::finish(proof, cycles, start);
        }

        let mut prove = self
            .client
            .prove(&self.aggregation.pk, stdin)
            .set_skip_deferred_proof_verification(mock);
        if let Some(timeout) = self.timeout {
            prove = prove.timeout(timeout);
        }
        let proof = match self.aggregation_mode {
            AggregationMode::Groth16 => prove.groth16().run()?,
            AggregationMode::Plonk => prove.plonk().run()?,
            AggregationMode::Shrink => {
                // A proving network has no shrink mode: its compressed proof
                // is shrunk here.
                let proof = match self.backend {
                    Backend::Network => prove.compressed().run()?,
                    _ => prove.shrink_with::<Shrink>().run()?,
                };
                return self.finish_shrink(proof, cycles, start);
            }
        };
        Self::finish(proof, cycles, start)
    }

    fn finish_shrink(
        &self,
        aggregation: ZKMProofWithPublicValues,
        cycles: Option<u64>,
        start: Instant,
    ) -> Result<Proved> {
        let proof = if self.backend == Backend::Mock {
            ShrinkPacket::placeholder(aggregation)?
        } else {
            shrink_packet(
                &self.client,
                &self.aggregation.vk,
                aggregation,
                self.shrink_export.as_deref(),
            )?
        };
        Ok(Proved {
            proof: bincode::serialize(&proof)?,
            public_values: proof.public_values,
            cycles,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }
}

type Shrink = CompactShrink<Keccak256Suite>;

/// The packets omit what the verifier derives: each sumcheck polynomial's
/// linear coefficient and final evaluation, and the PCS claims that repeat
/// zerocheck openings. The Solidity verifier is built for the same choice.
const DERIVED_SUMCHECKS: bool = true;

/// A shrink aggregation proof as the service stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShrinkPacket {
    /// What the guest committed.
    pub public_values: Vec<u8>,
    /// The proof as the Solidity verifier reads it, in the two packets of
    /// its wire profile (`ziren_shrink_export::depth_first`): one transaction
    /// of a public node does not hold it whole. The first packet is what
    /// `prepare` of the verifier takes.
    pub first: Vec<u8>,
    /// The second packet, which `acceptRange` passes on, with a zero sender.
    pub second: Vec<u8>,
    /// The hash of the Merkle claims `prepare` keeps for the second packet.
    pub claims: [u8; 32],
    /// Identifies the proof's shape and shrink key. A verifier is built for one.
    pub profile_id: [u8; 32],
}

impl ShrinkPacket {
    /// The mock backend's shrink proof: the public values of the execution
    /// with no packet and no profile. Mock mode pins the values on the
    /// development verifier and sends no proof, so nothing reads the packet;
    /// the Solidity verifier would reject it.
    fn placeholder(proof: ZKMProofWithPublicValues) -> Result<Self> {
        anyhow::ensure!(
            matches!(proof.proof, ZKMProof::Shrink(_)),
            "the mock proof is not a shrink proof"
        );
        Ok(Self {
            public_values: proof.public_values.to_vec(),
            first: Vec::new(),
            second: Vec::new(),
            claims: [0; 32],
            profile_id: [0; 32],
        })
    }

    /// What `prepare` of the verifier keeps for the sender of the first
    /// packet, when it is sent for the program `program_vkey` and the public
    /// values `values`: the verifier hashes the same three words.
    pub fn prepared(&self, program_vkey: B256, values: &[u8]) -> B256 {
        let output = output_digest(values);
        keccak256([&program_vkey[..], &output[..], &self.claims].concat())
    }
}

/// The output digest the shrink verifier takes for the public values
/// `values`: `verifyProof` hashes them so, and `prepare` is given the digest.
pub fn output_digest(values: &[u8]) -> B256 {
    B256::from(<[u8; 32]>::from(Sha256::digest(values)))
}

/// Encode a shrink proof of the program of `vk` for the Solidity verifier.
///
/// `proof` is a proof of the SDK's shrink mode under Keccak-256, or a
/// compressed proof, which is shrunk first where `client` proves a shrink:
/// the cuda backend asks its GPU server, every other backend proves in this
/// process. Every way makes the same proof.
///
/// The shrink proof is verified here against the compact shrink key this
/// build of Ziren pins, never its own: a proof made by another build is under
/// another key, and is refused here and not on chain. The approved key is
/// still the one the deployed verifier pins.
///
/// With `export`, the proof, the program key and the public values are left
/// there as `shrink.bin`, `application_vk.bin` and `public_values.bin`, the
/// input from which `export_fixture replay` writes what the verifier is built
/// from.
pub fn shrink_packet(
    client: &ProverClient,
    vk: &ZKMVerifyingKey,
    proof: ZKMProofWithPublicValues,
    export: Option<&Path>,
) -> Result<ShrinkPacket> {
    let start = Instant::now();
    let public_values: ZKMPublicValues = proof.public_values;
    let proof = match proof.proof {
        ZKMProof::Shrink(proof) => proof.decode::<Shrink>()?,
        ZKMProof::Compressed(reduced) => client
            .shrink_with::<Shrink>(*reduced, ZKMProverOpts::default())
            .map_err(|e| anyhow::anyhow!("shrink: {e}"))?,
        _ => anyhow::bail!("the proof is neither a shrink proof nor a compressed one"),
    };
    let prover = client.prover.zkm_prover();
    let trusted = ShrinkVerifierData::<Keccak256Suite>::pinned()
        .context("this build of Ziren pins no compact shrink key under Keccak-256")?;
    let key = zkm_pcs::shrink::shrink_key_digest(&proof.vk);
    anyhow::ensure!(
        key == *trusted.id(),
        "the shrink proof is under the key {}, and this build's compact shrink key is {}: \
         the prover that made it runs another Ziren",
        B256::from(key),
        B256::from(*trusted.id()),
    );

    // The verifier's query indices are what the packet's Merkle multiproofs
    // are written from.
    let (verified, query_indices) = zkm_pcs::whir::export::with_query_indices(|| {
        prover.verify_shrink_with::<Shrink>(&proof, vk, &trusted, &public_values)
    });
    verified.map_err(|e| anyhow::anyhow!("the shrink proof does not verify: {e}"))?;
    if let Some(dir) = export {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        std::fs::write(dir.join("shrink.bin"), bincode::serialize(&proof)?)?;
        std::fs::write(dir.join("application_vk.bin"), bincode::serialize(vk)?)?;
        std::fs::write(
            dir.join("public_values.bin"),
            bincode::serialize(&public_values)?,
        )?;
    }

    let profile =
        Profile::from_trusted_proof(&proof.vk, &proof.proof, Mode::Raw, DERIVED_SUMCHECKS)
            .map_err(|e| anyhow::anyhow!("shrink wire profile: {}", e.0))?;

    // The proof in two packets. A node that several queries' Merkle paths
    // share is in the second once, which makes the proof about a sixth
    // smaller than its raw packet; each packet then fits a transaction.
    let split = profile
        .encode_split(&proof.proof, &query_indices)
        .map_err(|e| anyhow::anyhow!("shrink packets: {}", e.0))?;
    let profile_id = profile.id();
    tracing::info!(
        ms = start.elapsed().as_millis() as u64,
        first_bytes = split.first.len(),
        second_bytes = split.second.len(),
        profile_id = %B256::from(profile_id),
        "shrunk"
    );
    Ok(ShrinkPacket {
        public_values: public_values.to_vec(),
        first: split.first,
        second: split.second,
        claims: split.claims,
        profile_id,
    })
}

/// The proof a spooled request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofKind {
    Compressed,
    Groth16,
    Plonk,
    /// The SDK's shrink mode under Keccak-256.
    Shrink,
}

impl ProofKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Compressed => "compressed",
            Self::Groth16 => "groth16",
            Self::Plonk => "plonk",
            Self::Shrink => "shrink",
        }
    }

    fn parse(text: &str) -> Result<Self> {
        Ok(match text.trim() {
            "compressed" => Self::Compressed,
            "groth16" => Self::Groth16,
            "plonk" => Self::Plonk,
            "shrink" => Self::Shrink,
            other => anyhow::bail!("unknown proof kind {other:?}"),
        })
    }
}

/// A directory through which another process proves.
///
/// A request is a subdirectory holding `program.elf`, `stdin.bin` (bincode of
/// the `ZKMStdin`, recursion inputs included) and `kind`, then an empty
/// `ready`, written last. The other side ([`prove_spooled`]) answers with
/// `proof.bin`, bincode of the `ZKMProofWithPublicValues`, or `error.txt`;
/// both appear by rename, so a file that exists is whole.
///
/// A request's name starts with its kind and the asker's `owner`, so that
/// several askers can share a directory and each can tell its own requests
/// ([`withdraw_all`](Self::withdraw_all)).
#[derive(Debug, Clone)]
pub struct Spool {
    dir: PathBuf,
    owner: String,
}

const READY: &str = "ready";
const PROOF: &str = "proof.bin";
const ERROR: &str = "error.txt";

const SPOOL_POLL: Duration = Duration::from_secs(2);

/// Whether `request` holds a file called `name`, by listing the directory.
/// The asker and the prover may be two hosts over NFS, where a client that
/// looked a name up before the file existed can keep answering "absent" for
/// as long as the directory's modification time has not moved, and a file
/// made in the same second does not move it. A listing is not answered from
/// that cache.
fn holds(request: &Path, name: &str) -> bool {
    std::fs::read_dir(request)
        .map(|entries| entries.flatten().any(|e| e.file_name() == name))
        .unwrap_or(false)
}

impl Spool {
    /// `owner` names the asker: letters, digits and `-`.
    pub fn open(dir: &Path, owner: &str) -> Result<Self> {
        anyhow::ensure!(
            !owner.is_empty()
                && owner
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "spool owner {owner:?} is not a name"
        );
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            owner: owner.to_string(),
        })
    }

    /// Remove every request of this owner, answered or not, and return how
    /// many there were. For an asker that starts and is the only one of its
    /// name: a request it finds was left by one that died while waiting.
    /// Nobody reads its answer, and a prover would still spend a proof on it.
    pub fn withdraw_all(&self) -> Result<usize> {
        let mine = format!("{}-", self.owner);
        let mut withdrawn = 0;
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            // `<kind>-<owner>-...`; no kind holds a `-`.
            let owned = name
                .to_str()
                .and_then(|n| n.split_once('-'))
                .is_some_and(|(_, rest)| rest.starts_with(&mine));
            if owned && entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
                withdrawn += 1;
            }
        }

        Ok(withdrawn)
    }

    /// Write a request and wait for its answer.
    pub fn prove(
        &self,
        kind: ProofKind,
        elf: &[u8],
        stdin: &ZKMStdin,
        timeout: Option<Duration>,
    ) -> Result<ZKMProofWithPublicValues> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis();
        let request = self.dir.join(format!(
            "{}-{}-{stamp}-{}-{}",
            kind.as_str(),
            self.owner,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&request)?;
        std::fs::write(request.join("program.elf"), elf)?;
        std::fs::write(request.join("stdin.bin"), bincode::serialize(stdin)?)?;
        std::fs::write(request.join("kind"), kind.as_str())?;
        std::fs::write(request.join(READY), b"")?;

        let start = Instant::now();
        loop {
            if holds(&request, PROOF) {
                let proof = bincode::deserialize(&std::fs::read(request.join(PROOF))?)
                    .context("spooled proof")?;
                std::fs::remove_dir_all(&request)?;
                return Ok(proof);
            }
            if holds(&request, ERROR) {
                let error = std::fs::read_to_string(request.join(ERROR))?;
                std::fs::remove_dir_all(&request)?;
                anyhow::bail!(
                    "spooled request {} failed: {}",
                    request.display(),
                    error.trim()
                );
            }
            if timeout.is_some_and(|limit| start.elapsed() > limit) {
                // Leave no request behind that a prover would still pick up.
                std::fs::remove_dir_all(&request)?;
                anyhow::bail!("spooled proof timed out");
            }
            std::thread::sleep(SPOOL_POLL);
        }
    }
}

/// The requests of a spool directory that are ready and not answered.
pub fn spooled_requests(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if holds(&path, READY) && !holds(&path, PROOF) && !holds(&path, ERROR) {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// Answer one spooled request with `client`. A failure to prove that returns
/// is written to the request as `error.txt` and returned.
pub fn prove_spooled(client: &ProverClient, request: &Path, mock: bool) -> Result<()> {
    let prove = || -> Result<Vec<u8>> {
        let kind = ProofKind::parse(&std::fs::read_to_string(request.join("kind"))?)?;
        let elf = std::fs::read(request.join("program.elf"))?;
        let stdin: ZKMStdin = bincode::deserialize(&std::fs::read(request.join("stdin.bin"))?)?;
        let (pk, _) = client.setup(&elf);
        let prove = client
            .prove(&pk, stdin)
            .set_skip_deferred_proof_verification(mock);
        let proof = match kind {
            ProofKind::Compressed => prove.compressed().run()?,
            ProofKind::Groth16 => prove.groth16().run()?,
            ProofKind::Plonk => prove.plonk().run()?,
            ProofKind::Shrink => prove.shrink_with::<Shrink>().run()?,
        };
        Ok(bincode::serialize(&proof)?)
    };
    match prove() {
        Ok(proof) => answer(request, PROOF, &proof),
        Err(e) => {
            answer(request, ERROR, format!("{e:#}").as_bytes())?;
            Err(e)
        }
    }
}

/// Answer a spooled request with an error, unless it is answered already.
/// For a prover that died without answering: the SDK panics on some
/// failures, and its Groth16 and PLONK provers abort the process.
pub fn fail_spooled(request: &Path, error: &str) -> Result<()> {
    // Gone: the asker gave up and withdrew the request. Nobody reads an answer.
    if !request.exists() || holds(request, PROOF) || holds(request, ERROR) {
        return Ok(());
    }
    answer(request, ERROR, error.as_bytes())
}

fn answer(request: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let tmp = request.join(format!("{name}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, request.join(name))?;
    Ok(())
}

/// The proof bytes `acceptRange` passes to its verifier. Of a shrink proof
/// they are the second packet, naming `sender` as the one whose `prepare`
/// took the first. It goes behind `selector`, the first four bytes of its
/// verifier's `VERIFIER_HASH()`, which a `ZKMVerifierGateway` routes by; the
/// other modes take none.
pub fn onchain_proof(
    stored: &[u8],
    mode: AggregationMode,
    selector: Option<[u8; 4]>,
    sender: Address,
) -> Result<Vec<u8>> {
    if mode == AggregationMode::Shrink {
        let selector = selector.context("a shrink proof needs its verifier's selector")?;
        let proof: ShrinkPacket = bincode::deserialize(stored)?;
        let mut second = proof.second;
        second
            .get_mut(SENDER_AT..SENDER_AT + 20)
            .context("the stored shrink proof has no second packet")?
            .copy_from_slice(sender.as_slice());
        return Ok([&selector[..], &second].concat());
    }

    let proof: ZKMProofWithPublicValues = bincode::deserialize(stored)?;
    match (&proof.proof, mode) {
        (ZKMProof::Groth16(_), AggregationMode::Groth16)
        | (ZKMProof::Plonk(_), AggregationMode::Plonk) => proof.bytes(),
        _ => anyhow::bail!("the stored proof is not a {mode:?} proof"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrink_proof_goes_on_chain_behind_its_selector() -> Result<()> {
        let selector = [0xf7, 0xf1, 0xa7, 0x2c];
        let sender = Address::repeat_byte(0xab);
        let packet = ShrinkPacket {
            public_values: vec![1, 2],
            first: vec![3, 4, 5],
            second: [vec![7; SENDER_AT], vec![0; 20], vec![8, 9]].concat(),
            claims: [5; 32],
            profile_id: [6; 32],
        };
        let stored = bincode::serialize(&packet)?;
        let sent = onchain_proof(&stored, AggregationMode::Shrink, Some(selector), sender)?;
        assert!(onchain_proof(&stored, AggregationMode::Shrink, None, sender).is_err());
        assert_eq!(sent[..4], selector);

        // The second packet, naming the sender of the first.
        let second = [vec![7; SENDER_AT], vec![0xab; 20], vec![8, 9]].concat();
        assert_eq!(sent[4..], second);

        // The stored form of another mode is not taken for a proof.
        assert!(onchain_proof(&stored, AggregationMode::Groth16, None, sender).is_err());

        // A proof with no second packet, as the mock backend's, is not sent.
        let mock = bincode::serialize(&ShrinkPacket {
            second: Vec::new(),
            ..packet.clone()
        })?;
        assert!(onchain_proof(&mock, AggregationMode::Shrink, Some(selector), sender).is_err());
        Ok(())
    }

    /// `keccak256(abi.encode(programVKey, sha256(values), claims))`.
    #[test]
    fn the_service_expects_what_prepare_keeps() {
        let packet = ShrinkPacket {
            public_values: vec![1, 2],
            first: Vec::new(),
            second: Vec::new(),
            claims: [5; 32],
            profile_id: [6; 32],
        };
        let output: [u8; 32] = Sha256::digest([1, 2]).into();
        assert_eq!(output_digest(&[1, 2]), B256::from(output));
        assert_eq!(
            packet.prepared(B256::repeat_byte(1), &[1, 2]),
            keccak256([[1; 32], output, [5; 32]].concat())
        );
    }

    #[test]
    fn mock_shrink_placeholder_takes_only_a_shrink_proof() {
        let core = ZKMProofWithPublicValues {
            proof: ZKMProof::Core(vec![]),
            public_values: ZKMPublicValues::from(&[7, 8]),
            zkm_version: String::new(),
        };
        assert!(ShrinkPacket::placeholder(core).is_err());
    }

    #[test]
    fn a_spool_withdraws_the_requests_of_its_owner_only() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("metis-spool-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spool = Spool::open(&dir, "1-aa")?;
        assert!(Spool::open(&dir, "../1").is_err());

        // Left by an asker that died: one waiting, one answered. Another
        // asker's, whose name starts the same, and a file are not touched.
        let left = |name: &str, answered: bool| -> Result<PathBuf> {
            let request = dir.join(name);
            std::fs::create_dir(&request)?;
            std::fs::write(request.join(READY), b"")?;
            if answered {
                std::fs::write(request.join(PROOF), b"")?;
            }
            Ok(request)
        };
        left("shrink-1-aa-1700000000000-7-0", false)?;
        left("compressed-1-aa-1700000000000-7-1", true)?;
        let other = left("shrink-1-aab-1700000000000-7-0", false)?;
        std::fs::write(dir.join("shrink-1-aa-note"), b"")?;
        assert_eq!(spooled_requests(&dir)?.len(), 2);

        assert_eq!(spool.withdraw_all()?, 2);
        assert_eq!(spooled_requests(&dir)?, [other]);
        assert!(dir.join("shrink-1-aa-note").exists());
        assert_eq!(spool.withdraw_all()?, 0);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn spool_round_trip() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("metis-spool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spool = Spool::open(&dir, "1-aa")?;
        assert!(spooled_requests(&dir)?.is_empty());

        // The other side: answer the first request with a mock proof.
        let elf = include_bytes!("../../guest/aggregation/Cargo.toml").to_vec();
        let answer = std::thread::spawn({
            let (dir, elf) = (dir.clone(), elf.clone());
            move || -> Result<PathBuf> {
                loop {
                    if let Some(request) = spooled_requests(&dir)?.pop() {
                        assert_eq!(std::fs::read_to_string(request.join("kind"))?, "groth16");
                        let stdin: ZKMStdin =
                            bincode::deserialize(&std::fs::read(request.join("stdin.bin"))?)?;
                        assert_eq!(stdin.buffer, vec![vec![7u8, 8, 9]]);
                        assert_eq!(std::fs::read(request.join("program.elf"))?, elf);
                        std::fs::write(request.join("error.txt.tmp"), "no prover here")?;
                        std::fs::rename(request.join("error.txt.tmp"), request.join("error.txt"))?;
                        return Ok(request);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        });
        let mut stdin = ZKMStdin::default();
        stdin.buffer.push(vec![7, 8, 9]);
        let error = spool
            .prove(ProofKind::Groth16, &elf, &stdin, None)
            .unwrap_err()
            .to_string();
        let request = answer.join().unwrap()?;
        assert!(error.contains("no prover here"), "{error}");

        // A request that was answered, with an error too, is taken away.
        assert!(!request.exists());
        assert!(spooled_requests(&dir)?.is_empty());

        // A request nobody answers is withdrawn at the timeout.
        let error = spool
            .prove(ProofKind::Compressed, &elf, &stdin, Some(Duration::ZERO))
            .unwrap_err()
            .to_string();
        assert_eq!(error, "spooled proof timed out");
        assert_eq!(std::fs::read_dir(&dir)?.count(), 0);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn network_settings_are_checked() {
        let full = Network {
            endpoint: Some("https://prover.example".into()),
            token_file: Some("/run/secrets/token".into()),
            timeout: None,
        };
        assert_eq!(
            full.check(AggregationMode::Groth16).unwrap(),
            ("https://prover.example", "/run/secrets/token")
        );
        assert_eq!(
            full.check(AggregationMode::Plonk).unwrap_err().to_string(),
            "the proving network makes Groth16 proofs, not PLONK"
        );
        let no_endpoint = Network {
            endpoint: Some(String::new()),
            ..full.clone()
        };
        assert_eq!(
            no_endpoint
                .check(AggregationMode::Groth16)
                .unwrap_err()
                .to_string(),
            "the network backend needs ENDPOINT"
        );
        let no_token = Network {
            token_file: None,
            ..full
        };
        assert_eq!(
            no_token
                .check(AggregationMode::Groth16)
                .unwrap_err()
                .to_string(),
            "the network backend needs FLEET_TOKEN_FILE"
        );
    }
}

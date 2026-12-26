//! The Metis DA guest: proves that the blobs of one Batch are the blobs its
//! Manifest's `blobHashesRoot` commits to, and that they decode to the
//! unsigned replay inputs the Manifest commits to.
//!
//! The Manifest, the blob packing, the Batch stream and the record chain are
//! Metis's (`metis-da-blob`): this crate calls `BatchManifest::decode`,
//! `verify_blob_hashes`, `unpack_payload` and `bind_stream_with`. What it
//! adds is how a blob is authenticated against its versioned hash. Metis
//! recomputes the KZG commitment of the whole blob; here the blob is opened
//! at one point, which the zkVM precompiles make far cheaper:
//!
//! - the Manifest is the canonical encoding of its eight words;
//! - there are exactly `N = ceil(encodedLength / 130048)` blobs and as many
//!   versioned hashes, and the root of the ordered hashes, in groups of six,
//!   is the Manifest's `blobHashesRoot` (`blob_hash_root`, the root
//!   `publishDA` authenticates transaction blobs against);
//! - every blob unpacks to its part of the stream: the two high bits of every
//!   field element are zero, and only the last blob is partly used, with zero
//!   padding;
//! - per blob, the challenge `z = HashToField(METIS_KZG_OPENING_V1, BatchID,
//!   index, versioned hash, keccak256(blob))` and the evaluation `y` of the
//!   blob polynomial at `z` (see [`open`]);
//! - per blob, the KZG commitment is the one its versioned hash commits to
//!   (`0x01 ‖ sha256(commitment)[1..]`), and the KZG proof shows that the
//!   committed polynomial is `y` at `z`. All openings of the Batch are checked
//!   with one batched pairing check (`kzg-rs`'s, computed in [`kzg`]). Since
//!   `z` is derived from the blob itself, this binds the blob to the
//!   versioned hash;
//! - the stream is the Batch stream of the Manifest: its records are
//!   canonical unsigned `ReplayInputs` at consecutive heights from
//!   `startHeight` to `endHeight`, of the Manifest's network and of the one
//!   protocol version the schedule gives for the Batch's execution times,
//!   each the child of the previous BlockID starting from `parentBlockId`
//!   and ending at `lastBlockId`; their accumulator equals
//!   `replayCommitment`, and the fold of their signature obligations equals
//!   `authListCommitment`.
//!
//! The records carry no signatures. The signature program checks them against
//! the same `authListCommitment`, and the aggregation guest requires both to
//! agree with the range proofs.
//!
//! The protocol schedule is an input ([`ScheduleWitness`]). It is committed
//! as `scheduleCommitment`, the value `L1Settlement` holds for the protocol
//! version of the settlement, so a proof under another schedule does not
//! settle. `blobCount` is committed so that the aggregation guest can commit
//! the full publication word of the Batch (`2^N - 1`).
use alloy_primitives::{B256, keccak256};
use alloy_sol_types::{SolType, SolValue, sol};
use anyhow::{Result, anyhow, ensure};
use kzg_rs::{Bytes32, kzg_proof};
use metis_da_blob::{BLOB_BYTES, unpack_payload, unpack_payload_into};
pub use metis_schedule::ScheduleWitness;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod fr;
pub mod kzg;

pub use metis_da_blob::{
    CAPACITY as BLOB_CAPACITY,
    manifest::{BatchManifest as Manifest, MAX_BATCH_BYTES},
};

/// Input of the DA guest. Nothing in it is trusted: every field either is
/// checked here or appears in the public values.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DaInput {
    /// The protocol schedule; committed as `scheduleCommitment`.
    pub schedule: ScheduleWitness,
    /// `abi.encode(BatchManifest)`, as registered by `publishDA`.
    pub manifest: Vec<u8>,
    /// The versioned hashes of the Batch's blobs, 32 bytes each, concatenated
    /// in blob order. Checked against the Manifest's `blobHashesRoot`.
    pub blob_hashes: Vec<u8>,
    /// The Batch's blobs, 131072 bytes each, concatenated in blob order.
    pub blobs: Vec<u8>,
    /// Per blob, in blob order, its 48-byte KZG commitment and then the
    /// 48-byte KZG proof of its evaluation at the blob's challenge `z`.
    pub kzg: Vec<u8>,
}

/// Bytes of one blob's commitment and proof in [`DaInput::kzg`].
pub const KZG_BYTES_PER_BLOB: usize = 96;

sol! {
    /// Public values of the DA guest, committed as `abi.encode(DaPublicValues)`:
    /// fourteen static words.
    #[derive(Debug, PartialEq, Eq)]
    struct DaPublicValues {
        /// Manifest `networkInstanceId`.
        bytes32 network;
        /// Commitment to the protocol schedule the records were read under.
        bytes32 scheduleCommitment;
        /// Protocol version of the records, the last of that schedule.
        uint32 protocolVersion;
        /// Manifest `daCodecVersion`.
        uint32 daCodecVersion;
        /// BatchID.
        bytes32 batch;
        /// First record height.
        uint64 startHeight;
        /// Last record height.
        uint64 endHeight;
        /// Execution time of the first record.
        uint64 startExecutionTime;
        /// Execution time of the last record.
        uint64 endExecutionTime;
        /// BlockID of the parent of the first record.
        bytes32 parentBlockId;
        /// BlockID of the last record.
        bytes32 lastBlockId;
        /// Manifest `replayCommitment`, recomputed from the decoded records.
        bytes32 replay;
        /// Manifest `authListCommitment`, recomputed from the decoded records.
        bytes32 authListCommitment;
        /// Number of blobs of the Batch, `ceil(encodedLength / 130048)`.
        uint32 blobCount;
    }
}

impl DaPublicValues {
    /// The bytes the guest commits.
    pub fn encode(&self) -> Vec<u8> {
        self.abi_encode()
    }

    /// The values of exactly the bytes a guest commits: nothing else decodes.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let values = <Self as SolType>::abi_decode(bytes)
            .map_err(|e| anyhow!("invalid DA public values: {e}"))?;
        ensure!(
            values.abi_encode() == bytes,
            "DA public values are not canonically encoded"
        );
        Ok(values)
    }
}

/// The Manifest of exactly its canonical encoding.
pub fn decode_manifest(bytes: &[u8]) -> Result<Manifest> {
    let manifest = Manifest::decode(bytes)?;
    ensure!(
        manifest.abi_encode() == bytes,
        "noncanonical manifest encoding"
    );
    Ok(manifest)
}

/// Runs every DA check and returns the public values. Fails, so the guest
/// panics and no proof exists, if any check fails.
pub fn verify(input: &DaInput) -> Result<DaPublicValues> {
    let manifest = decode_manifest(&input.manifest)?;
    let (blobs, rest) = input.blobs.as_chunks::<BLOB_BYTES>();
    ensure!(rest.is_empty(), "blob bytes are not whole blobs");
    let (hashes, rest) = input.blob_hashes.as_chunks::<32>();
    ensure!(rest.is_empty(), "blob hash bytes are not whole hashes");
    let hashes: Vec<B256> = hashes.iter().copied().map(B256::from).collect();

    // The encoded length is in range, there is one hash per blob position and
    // the ordered hashes have the Manifest's root.
    manifest.verify_blob_hashes(&hashes)?;
    ensure!(blobs.len() == hashes.len(), "invalid carrier length");
    let batch = manifest.id();
    let length = usize::try_from(manifest.encoded_length)?;
    let (kzg, rest) = input.kzg.as_chunks::<KZG_BYTES_PER_BLOB>();
    ensure!(
        rest.is_empty() && kzg.len() == blobs.len(),
        "one KZG commitment and proof per blob"
    );

    let domain = fr::Domain::new();
    // The last blob is unpacked by whole groups of 127 bytes, then cut.
    let mut stream = Vec::with_capacity(length + 127);
    let mut commitments = Vec::with_capacity(blobs.len());
    let mut proofs = Vec::with_capacity(blobs.len());
    let mut points = Vec::with_capacity(blobs.len());
    let mut claims = Vec::with_capacity(blobs.len());
    for (index, ((blob, hash), kzg)) in blobs.iter().zip(&hashes).zip(kzg).enumerate() {
        let (commitment, proof) = kzg.split_at(48);
        ensure!(
            *hash == versioned_hash(commitment),
            "KZG commitment of blob {index} does not match its versioned hash"
        );

        // Unpacking checks the elements before they are evaluated.
        let used = (length - stream.len()).min(BLOB_CAPACITY);
        unpack_payload_into(blob, used, &mut stream)?;
        let (point, claim) = open(batch, index.try_into()?, blob, *hash, &domain);
        commitments.push(g1(commitment)?);
        proofs.push(g1(proof)?);
        points.push(scalar(point)?);
        claims.push(scalar(claim)?);
    }

    ensure!(
        kzg::verify_batch(&commitments, &points, &claims, &proofs)?,
        "KZG proofs do not open the blobs' commitments"
    );

    let schedule = input.schedule.open()?;
    manifest.bind_stream_with(
        schedule.replay(manifest.network_instance_id)?,
        &stream,
        MAX_BATCH_BYTES,
        |_| Ok(()),
    )?;

    Ok(DaPublicValues {
        network: manifest.network_instance_id,
        scheduleCommitment: schedule.commitment,
        protocolVersion: schedule.version.0,
        daCodecVersion: manifest.da_codec_version.0,
        batch,
        startHeight: manifest.start_height,
        endHeight: manifest.end_height,
        startExecutionTime: manifest.start_execution_time,
        endExecutionTime: manifest.end_execution_time,
        parentBlockId: manifest.parent_block_id,
        lastBlockId: manifest.last_block_id,
        replay: manifest.replay_commitment,
        authListCommitment: manifest.auth_list_commitment,
        blobCount: u32::try_from(blobs.len())?,
    })
}

/// EIP-4844 versioned hash of a KZG commitment: `0x01 ‖ sha256(commitment)[1..]`.
pub fn versioned_hash(commitment: &[u8]) -> B256 {
    let mut hash: [u8; 32] = Sha256::digest(commitment).into();
    hash[0] = 1;
    hash.into()
}

/// A compressed G1 point, on the curve and in the prime-order subgroup.
fn g1(bytes: &[u8]) -> Result<kzg::G1> {
    bytes
        .try_into()
        .ok()
        .and_then(kzg::G1::from_compressed)
        .ok_or_else(|| anyhow!("invalid G1 point"))
}

/// A canonical big-endian scalar.
fn scalar(bytes: [u8; 32]) -> Result<bls12_381::Scalar> {
    kzg_proof::safe_scalar_affine_from_bytes(
        &Bytes32::from_slice(&bytes).map_err(|e| anyhow!("invalid scalar bytes: {e:?}"))?,
    )
    .map_err(|e| anyhow!("invalid scalar: {e:?}"))
}

/// Domain tag of a blob's challenge.
pub const KZG_OPENING_TAG: &[u8] = b"METIS_KZG_OPENING_V1";

/// The challenge `z` of a blob and the evaluation of its polynomial at `z`,
/// both big-endian. `z` is the wide reduction of
/// `keccak256(t ‖ 0) ‖ keccak256(t ‖ 1)` with
/// `t = keccak256(KZG_OPENING_TAG) ‖ batch ‖ BE32(index) ‖ versionedHash ‖ keccak256(blob)`:
/// it depends on every byte of the blob and on the commitment the versioned
/// hash stands for, so an opening of that commitment at `z` to this
/// evaluation shows that the blob is the committed polynomial.
///
/// Every field element of `blob` must be below the modulus, which
/// `unpack_payload` checks. Evaluates over a precomputed [`fr::Domain`],
/// with precompile-backed multiplication in the zkVM.
pub fn open(
    batch: B256,
    index: u32,
    blob: &[u8; BLOB_BYTES],
    versioned_hash: B256,
    domain: &fr::Domain,
) -> ([u8; 32], [u8; 32]) {
    // The transcript, then a counter byte: one `keccak256` call per half of
    // the wide challenge, which the zkVM runs on the precompile.
    let mut transcript = [0; 133];
    transcript[..32].copy_from_slice(keccak256(KZG_OPENING_TAG).as_slice());
    transcript[32..64].copy_from_slice(batch.as_slice());
    transcript[64..68].copy_from_slice(&index.to_be_bytes());
    transcript[68..100].copy_from_slice(versioned_hash.as_slice());
    transcript[100..132].copy_from_slice(keccak256(blob).as_slice());
    let mut wide = [0; 64];

    for (counter, half) in wide.as_chunks_mut::<32>().0.iter_mut().enumerate() {
        transcript[132] = counter as u8;
        *half = keccak256(transcript).0;
    }

    let point = fr::Fr::from_be_bytes_wide(&wide);
    let elements = blob.as_chunks::<32>().0;
    (
        point.to_be_bytes(),
        domain.evaluate_elements(elements, point).to_be_bytes(),
    )
}

/// Host side: [`DaInput::kzg`] for a Batch, computed with `c-kzg` from the
/// blobs and the challenges [`open`] derives. Also checks that `c-kzg`'s
/// evaluation equals [`open`]'s and that the blobs' versioned hashes have the
/// Manifest's `blobHashesRoot`. [`blob_hashes`] gives [`DaInput::blob_hashes`]
/// from the result.
#[cfg(feature = "prove")]
pub fn kzg_witness(manifest: &[u8], blobs: &[u8]) -> Result<Vec<u8>> {
    let manifest = decode_manifest(manifest)?;
    let (blobs, rest) = blobs.as_chunks::<BLOB_BYTES>();
    ensure!(rest.is_empty(), "blob bytes are not whole blobs");
    let settings = c_kzg::ethereum_kzg_settings(0);
    let domain = fr::Domain::new();
    let length = usize::try_from(manifest.encoded_length)?;
    let batch = manifest.id();
    let mut out = Vec::with_capacity(blobs.len() * KZG_BYTES_PER_BLOB);
    let mut hashes = Vec::with_capacity(blobs.len());
    for (index, blob) in blobs.iter().enumerate() {
        let carrier = c_kzg::Blob::from_bytes(blob)?;
        let commitment = settings.blob_to_kzg_commitment(&carrier)?;
        let hash = versioned_hash(commitment.as_slice());
        let used = length
            .saturating_sub(index * BLOB_CAPACITY)
            .min(BLOB_CAPACITY);
        unpack_payload(blob, used)?;
        let (point, claim) = open(batch, index.try_into()?, blob, hash, &domain);
        let (proof, y) = settings.compute_kzg_proof(&carrier, &c_kzg::Bytes32::new(point))?;
        ensure!(*y == claim, "c-kzg evaluation of blob {index} differs");
        out.extend_from_slice(commitment.as_slice());
        out.extend_from_slice(proof.as_slice());
        hashes.push(hash);
    }

    manifest.verify_blob_hashes(&hashes)?;
    Ok(out)
}

/// Host side: [`DaInput::blob_hashes`] of the blobs whose commitments
/// [`DaInput::kzg`] holds.
pub fn blob_hashes(kzg: &[u8]) -> Vec<u8> {
    kzg.as_chunks::<KZG_BYTES_PER_BLOB>()
        .0
        .iter()
        .flat_map(|opening| versioned_hash(&opening[..48]).0)
        .collect()
}

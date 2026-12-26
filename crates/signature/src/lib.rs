//! Inputs, verification and journal of the Metis signature guest.
//!
//! The records a Batch carries on L1 are unsigned. The DA guest and the range
//! guest each derive, from those records, the ordered list of signature
//! obligations of the Batch and commit its fold, the `authListCommitment`.
//! This program discharges them: for the heights of one Batch it checks
//! every native signature and key-reveal proof of possession with Metis
//! `SignatureBatchVerifier` and commits [`JOURNAL_BYTES`] bytes: the 152-byte
//! journal of the Batch (Metis `SignaturePublicValues`) and the commitment
//! to the protocol schedule the records were read under.
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..32 | `networkInstanceID` |
//! | 32..36 | `protocolVersion` of the records, big-endian |
//! | 36..40 | `signatureProofVersion`, [`SIGNATURE_PROOF_VERSION`], big-endian |
//! | 40..48 | `startHeight`, big-endian |
//! | 48..56 | `endHeight`, big-endian |
//! | 56..88 | `parentBlockID` |
//! | 88..120 | `lastBlockID` |
//! | 120..152 | `authListCommitment` |
//! | 152..184 | `scheduleCommitment` |
//!
//! Per height, in the order of the obligations, it checks that:
//!
//! - the record is of the journal's network and protocol version, at the next
//!   height, at an execution time of that version under the schedule, and the
//!   child of the previous BlockID, from `parentBlockID` on;
//! - the record's body is the one its header commits to;
//! - the winning Bid is signed by the supplied sequencer key and the result
//!   by the supplied validator key, under the algorithms the protocol version
//!   allows. A key is bound to its obligation by its KeyID, which the
//!   obligation names;
//! - every key-reveal sidecar opens the reveal the candidate commits to, with
//!   the outcome the record claims.
//!
//! and at the end that the last BlockID and the fold of the obligations are
//! the journal's. The journal to prove is an input: a wrong one fails.
//!
//! The program does not know who the validator and the sequencer of a height
//! are. The obligations name the KeyIDs, and the range guest derives the same
//! obligations from the roles the parent state binds; aggregation requires
//! the two folds, and the DA proof's, to be equal.
//!
//! # Pinned configuration
//!
//! The signature proof version is a constant of this crate,
//! [`SIGNATURE_PROOF_VERSION`]. It is compiled into the guest, so the
//! program's key commits to it, and the proof configuration of the settlement
//! pins that key. A journal naming another version is rejected. The protocol
//! schedule is an input and is committed.
use alloy_primitives::B256;
use anyhow::{Context, Result, anyhow, ensure};
use metis_protocol::{
    Hash, HeaderRoot, SignatureProofVersion, SigningKey, derive_block_id,
    key_reveal::KeyRevealSidecar,
    normal::{ReplayInputs, ReplayRecord},
    signature_batch::{
        SIGNATURE_PUBLIC_VALUES_BYTES, SignatureBatchVerifier, SignaturePublicValues,
        append_auth_height, initial_auth_list_commitment,
    },
};
pub use metis_schedule::ScheduleWitness;
use serde::{Deserialize, Serialize};
use ssz::{Decode, Encode};
use tree_hash::TreeHash;

/// Bytes the guest commits: Metis `SignaturePublicValues` and the schedule
/// commitment.
pub const JOURNAL_BYTES: usize = SIGNATURE_PUBLIC_VALUES_BYTES + 32;

/// The signature proof version this program is approved as. Any change to
/// what the program accepts as a valid signature takes a new version.
pub const SIGNATURE_PROOF_VERSION: SignatureProofVersion = SignatureProofVersion::V1;

/// The witnesses of one height.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HeightInput {
    /// SSZ `ReplayInputs`: the unsigned record, as the Batch's blobs carry it.
    #[serde(with = "serde_bytes")]
    pub record: Vec<u8>,
    /// SSZ `SigningKey` of the sequencer that signed the winning Bid.
    #[serde(with = "serde_bytes")]
    pub bid_key: Vec<u8>,
    /// SSZ `SigningKey` of the validator that signed the result.
    #[serde(with = "serde_bytes")]
    pub validator_key: Vec<u8>,
    /// The native signatures: the winning Bid's, then the result's.
    pub signatures: Vec<Vec<u8>>,
    /// SSZ `KeyRevealSidecar`s, one per key-reveal obligation of the record,
    /// in candidate order.
    pub reveals: Vec<Vec<u8>>,
}

impl HeightInput {
    /// Host side: the witnesses a signed record holds. `record` is the SSZ
    /// `ReplayRecord` of a height, as a node archives it.
    pub fn from_signed_record(record: &[u8]) -> Result<Self> {
        let signed = ReplayRecord::decode_canonical(record)?;
        let [bid_key, validator_key] = &signed.signer_keys[..] else {
            anyhow::bail!("signed record without its two signer keys");
        };
        Ok(Self {
            record: signed.replay_inputs().as_ssz_bytes(),
            bid_key: bid_key.as_ssz_bytes(),
            validator_key: validator_key.as_ssz_bytes(),
            signatures: signed
                .signatures()
                .into_iter()
                .map(<[u8]>::to_vec)
                .collect(),
            reveals: signed
                .key_reveal_witnesses
                .iter()
                .map(Encode::as_ssz_bytes)
                .collect(),
        })
    }
}

/// The signature guest's input. Nothing in it is trusted.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SignatureInput {
    /// The protocol schedule; committed after the journal.
    pub schedule: ScheduleWitness,
    /// The Metis `SignaturePublicValues` to prove, 152 bytes.
    #[serde(with = "serde_bytes")]
    pub journal: Vec<u8>,
    /// One per height of the Batch, from `startHeight` to `endHeight`.
    pub heights: Vec<HeightInput>,
}

/// The journal `heights` give as a Batch of their own: the heights and the
/// BlockIDs of their records, and the fold of the obligations they leave
/// open. No signature is checked. A Batch whose Manifest gives another
/// journal names other records than these.
pub fn journal_of(heights: &[HeightInput]) -> Result<SignaturePublicValues> {
    let records = heights
        .iter()
        .map(|h| ReplayInputs::from_ssz_bytes(&h.record).map_err(|e| anyhow!("record SSZ: {e:?}")))
        .collect::<Result<Vec<_>>>()?;
    let (first, last) = (
        records.first().context("no height")?,
        records.last().context("no height")?,
    );
    let network = B256::from(first.body.context.network_instance_id);
    let version = first.body.context.protocol_version;
    let parent = B256::from(first.header.parent_id);
    let (start, end) = (first.header.height, last.header.height);
    let mut auth = initial_auth_list_commitment(network, version, start, end, parent);

    for record in &records {
        auth = append_auth_height(auth, record.header.height, &record.auth_roots()?)?;
    }

    Ok(SignaturePublicValues {
        network_instance_id: network,
        protocol_version: version,
        signature_proof_version: SIGNATURE_PROOF_VERSION,
        start_height: start,
        end_height: end,
        parent_block_id: parent,
        last_block_id: derive_block_id(HeaderRoot(Hash(last.header.tree_hash_root().0)))
            .0
            .0
            .into(),
        auth_list_commitment: auth,
    })
}

/// Check every signature of the Batch and return the bytes to commit:
/// `input.journal` and the schedule commitment. Any failed check is an error,
/// so the guest panics and no proof exists.
pub fn verify(input: &SignatureInput) -> Result<[u8; JOURNAL_BYTES]> {
    let expected = SignaturePublicValues::decode(&input.journal)?;
    let schedule = input.schedule.open()?;
    ensure!(
        expected.protocol_version == schedule.version,
        "journal of another protocol version than the schedule's"
    );
    let mut verifier = SignatureBatchVerifier::new(
        expected,
        SIGNATURE_PROOF_VERSION,
        schedule.replay(expected.network_instance_id)?,
    )?;
    for height in &input.heights {
        let record = ReplayInputs::from_ssz_bytes(&height.record)
            .map_err(|e| anyhow!("record SSZ: {e:?}"))?;
        let key = |bytes: &[u8]| {
            SigningKey::from_ssz_bytes(bytes).map_err(|e| anyhow!("signing key SSZ: {e:?}"))
        };
        let (bid_key, validator_key) = (key(&height.bid_key)?, key(&height.validator_key)?);
        // A height has two signed obligations: the winning Bid, by its
        // sequencer, and the block, by the validator. `push` refuses any
        // other number of signatures.
        let keys = [&bid_key, &validator_key];
        let signatures: Vec<&[u8]> = height.signatures.iter().map(Vec::as_slice).collect();
        let reveals = height
            .reveals
            .iter()
            .map(|bytes| {
                KeyRevealSidecar::from_ssz_bytes(bytes)
                    .map_err(|e| anyhow!("key reveal sidecar SSZ: {e:?}"))
            })
            .collect::<Result<Vec<_>>>()?;
        verifier.push(&record, &keys, &signatures, &reveals)?;
    }

    let mut out = [0; JOURNAL_BYTES];
    out[..SIGNATURE_PUBLIC_VALUES_BYTES].copy_from_slice(&verifier.finish()?.encode());
    out[SIGNATURE_PUBLIC_VALUES_BYTES..].copy_from_slice(schedule.commitment.as_slice());
    Ok(out)
}

//! The Metis aggregation guest: joins the DA proofs and signature proofs of
//! m >= 1 contiguous Batches and the range proofs covering them into one
//! settlement proof. It commits `abi.encode(SettlementPublicValues)`, the
//! bytes Metis `L1Settlement.acceptRange` rebuilds, followed by the four
//! words of [`ProgramWords`]: the keys of the three sub-programs and the
//! configuration hash of the range proofs. The verifier adapter of a proof
//! configuration appends the four words it pins before it verifies the proof.
//!
//! It verifies the sub-proofs in this order: every DA proof in Batch order,
//! then every signature proof in Batch order, then every range proof in
//! height order. It checks:
//!
//! - every DA proof under the DA program key, every signature proof under the
//!   signature program key and every range proof under the range program key,
//!   and commits the three keys;
//! - the same network, protocol version and protocol schedule everywhere, and
//!   one configuration hash and one Gloas slot across the range proofs;
//! - consecutive Batches: heights continue, execution times do not go back,
//!   and each Batch's parent BlockID is the previous Batch's last BlockID;
//! - per Batch, the signature journal is about the Batch the DA proof is
//!   about: the same network, protocol version, first and last height,
//!   parent and last BlockID and `authListCommitment`;
//! - within each Batch, its range proofs start at the Batch's initial replay
//!   accumulator, initial obligations commitment and parent BlockID, chain
//!   both without gaps, and end at the Batch's `replayCommitment`,
//!   `authListCommitment` and last BlockID. Since the DA and the range guests
//!   accumulate the records they read from the same start to the same end,
//!   they read the same records; and since the range guest folds the
//!   signature obligations its replay derives from the parent state into the
//!   commitment the signature program proved signatures for, every obligation
//!   of the replayed history is signed;
//! - every range proof's post-state equals the next one's parent state, in all
//!   fields, also across Batches;
//! - every range proof's History Facts list matches its digest; the lists are
//!   merged into one sorted set, and every fact of it is authenticated under
//!   a finalized Ethereum checkpoint whose ID is committed as
//!   `historyCheckpointID` (see [`history`]).
//!
//! Publication is `L1Settlement`'s to check. The guest commits
//! `rangePublicationCommitment` over the packed range of the Batches and,
//! per Batch, the full publication word of its `blobCount` blobs, `2^N - 1`.
//! `acceptRange` computes the same commitment from the range of the claim and
//! the words `publishedBitmap` holds, so the proof verifies only if every
//! blob position of every Batch is published.
//!
//! What is committed as given: the settlement instance and the
//! `proofConfigHash`, which `L1Settlement` supplies from its own storage and
//! from the configuration the caller selects.
//!
//! The signature proof version of a journal is not compared: the signature
//! program accepts only the version it pins, and its key is committed.
//!
//! The History Facts encoding and digest are defined here: only the range and
//! aggregation programs read them.
use alloy_primitives::{B256, U256, keccak256};
use alloy_sol_types::{SolValue, sol};
use anyhow::{Result, anyhow, ensure};
use metis_da::DaPublicValues;
use metis_protocol::{
    ProtocolVersion, proof_artifact::initial_replay_commitment,
    signature_batch::initial_auth_list_commitment,
};
use serde::{Deserialize, Serialize};

pub mod history;
#[cfg(feature = "witness")]
pub mod witness;
mod words;
pub use history::{Fact, HistoryWitness, authenticate_history};
pub use metis_da_blob::settlement::{
    MAX_SETTLEMENT_BATCHES, batch_commitment, range_publication_commitment, replay_commitment,
};
pub use words::{decode_da, decode_range, decode_signature};

sol! {
    /// Same as metis `L1Settlement.sol`.
    #[derive(Debug, PartialEq, Eq)]
    struct OutboxCheckpoint {
        bool present;
        bytes32 identity;
        bytes32 root;
        uint64 count;
    }

    /// Same as metis `L1Settlement.sol`.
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

    /// The public values `L1Settlement.acceptRange` rebuilds; field for
    /// field metis `SettlementPublicValues`: ten fields, 28 words.
    #[derive(Debug, PartialEq, Eq)]
    struct SettlementPublicValues {
        bytes32 network;
        /// Settlement instance ID.
        bytes32 instance;
        /// The proof configuration the settlement is accepted under.
        bytes32 proofConfigHash;
        /// Commitment to the protocol schedule through the version of the
        /// settlement (`L1Settlement.scheduleCommitments`).
        bytes32 scheduleCommitment;
        /// [`batch_commitment`] of the ordered BatchIDs.
        bytes32 batchCommitment;
        /// [`replay_commitment`] of the Batches' replay commitments.
        bytes32 replayCommitment;
        /// Commitment to the packed range and the full publication words.
        bytes32 rangePublicationCommitment;
        bytes32 historyCheckpointID;
        StateAnchor parent;
        StateAnchor post;
    }

    /// What the guest commits after [`SettlementPublicValues`]: the words a
    /// verifier adapter pins. Four words.
    #[derive(Debug, PartialEq, Eq)]
    struct ProgramWords {
        bytes32 rangeVkeyCommitment;
        bytes32 daVkeyCommitment;
        bytes32 signatureVkeyCommitment;
        /// Hash of the configuration the range proofs ran under.
        bytes32 configHash;
    }

    /// Public values of a range proof, committed as `abi.encode(RangePublicValues)`:
    /// replaying the unsigned records of heights `startHeight..=endHeight` of
    /// one Batch from `parent` yields `post`, provided the signature
    /// obligations folded from `authBefore` to `authAfter` are signed. 33 words.
    #[derive(Debug, PartialEq, Eq)]
    struct RangePublicValues {
        /// Metis network instance ID.
        bytes32 network;
        /// Commitment to the protocol schedule the replay ran under.
        bytes32 scheduleCommitment;
        /// Protocol version of the records, the last of that schedule.
        uint32 protocolVersion;
        /// BatchID of the Batch the records belong to.
        bytes32 batch;
        /// Hash of the configuration the replay ran under.
        bytes32 configHash;
        /// First replayed height.
        uint64 startHeight;
        /// Last replayed height.
        uint64 endHeight;
        /// Batch replay accumulator before `startHeight`.
        bytes32 accumulatorBefore;
        /// Batch replay accumulator after `endHeight`.
        bytes32 accumulatorAfter;
        /// Commitment to the Batch's signature obligations before
        /// `startHeight`, as given.
        bytes32 authBefore;
        /// `authBefore` extended by the obligations of every replayed height
        /// (Metis `append_auth_height`).
        bytes32 authAfter;
        /// [`history_facts_digest`] of the L1 history facts the replay consumed.
        bytes32 historyFactsDigest;
        /// First Gloas slot of L1 under the configuration,
        /// `type(uint64).max` if Gloas is not scheduled.
        uint64 gloasSlot;
        /// State at `startHeight - 1`.
        StateAnchor parent;
        /// State at `endHeight`.
        StateAnchor post;
    }
}

/// What the aggregation guest proves.
#[derive(Debug, PartialEq, Eq)]
pub struct Settlement {
    pub values: SettlementPublicValues,
    pub programs: ProgramWords,
}

impl Settlement {
    /// The bytes the guest commits: `abi.encode(values)`, then the four
    /// words of `programs`.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.values.abi_encode();
        out.extend(self.programs.abi_encode());
        out
    }
}

impl SettlementPublicValues {
    /// The bytes `L1Settlement.acceptRange` gives the verifier.
    pub fn encode(&self) -> Vec<u8> {
        self.abi_encode()
    }
}

impl RangePublicValues {
    pub fn encode(&self) -> Vec<u8> {
        self.abi_encode()
    }

    /// Strict decoding: the bytes must be the canonical encoding.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        decode_range(bytes)
    }
}

/// What a signature proof commits, 184 bytes: Metis `SignaturePublicValues`
/// (the network, the protocol version and the signature proof version as 4
/// bytes big-endian, the two heights as 8, the two BlockIDs and the
/// `authListCommitment`), then the commitment to the protocol schedule. The
/// signatures of every obligation folded into `auth_list_commitment` verify
/// under `protocol_version`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignatureJournal {
    pub network: B256,
    pub protocol_version: u32,
    /// The signature proof version the program pins.
    pub signature_proof_version: u32,
    pub start_height: u64,
    pub end_height: u64,
    pub parent_block_id: B256,
    pub last_block_id: B256,
    pub auth_list_commitment: B256,
    pub schedule_commitment: B256,
}

/// Bytes of an encoded [`SignatureJournal`].
pub const SIGNATURE_JOURNAL_BYTES: usize = 184;

impl SignatureJournal {
    /// The bytes the signature program commits.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(SIGNATURE_JOURNAL_BYTES);
        out.extend_from_slice(self.network.as_slice());
        out.extend_from_slice(&self.protocol_version.to_be_bytes());
        out.extend_from_slice(&self.signature_proof_version.to_be_bytes());
        out.extend_from_slice(&self.start_height.to_be_bytes());
        out.extend_from_slice(&self.end_height.to_be_bytes());
        out.extend_from_slice(self.parent_block_id.as_slice());
        out.extend_from_slice(self.last_block_id.as_slice());
        out.extend_from_slice(self.auth_list_commitment.as_slice());
        out.extend_from_slice(self.schedule_commitment.as_slice());
        out
    }

    /// Strict decoding: exactly 184 bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        decode_signature(bytes)
    }
}

/// Input of the aggregation guest. Nothing in it is trusted.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AggregationInput {
    /// Ziren key digest of the DA program; committed as `daVkeyCommitment`.
    pub da_vkey: [u32; 8],
    /// Ziren key digest of the signature program; committed as
    /// `signatureVkeyCommitment`.
    pub signature_vkey: [u32; 8],
    /// Ziren key digest of the range program; committed as `rangeVkeyCommitment`.
    pub range_vkey: [u32; 8],
    /// Settlement instance ID; committed as given.
    pub instance: [u8; 32],
    /// The proof configuration of the settlement; committed as given.
    pub proof_config_hash: [u8; 32],
    /// Public values of the DA proofs, one per Batch, in height order.
    pub da: Vec<Vec<u8>>,
    /// Journals of the signature proofs, one per Batch, in height order.
    pub signatures: Vec<Vec<u8>>,
    /// Public values of the range proofs, in height order. None spans two Batches.
    pub ranges: Vec<Vec<u8>>,
    /// Per range proof, the History Facts it consumed, strictly ascending.
    pub facts: Vec<Vec<Vec<u8>>>,
    /// The finalized checkpoint and what authenticates the merged facts
    /// under it.
    pub history: HistoryWitness,
}

/// Domain of [`history_facts_digest`].
pub const HISTORY_FACTS_TAG: &[u8] = b"METIS_HISTORY_FACTS_V1";

/// Most blobs of a Batch a publication word has a bit for. The protocol's
/// limit is lower.
pub const MAX_BLOBS: u32 = 256;

/// The publication word `L1Settlement.publishedBitmap` holds for a Batch of
/// `blobs` blobs once all are published: `2^blobs - 1`.
pub fn full_bitmap(blobs: u32) -> Result<U256> {
    ensure!(
        (1..=MAX_BLOBS).contains(&blobs),
        "blob count outside the bitmap"
    );
    Ok(U256::MAX >> (MAX_BLOBS - blobs))
}

/// The `range` of a settlement's claim: the first and last height and the
/// first and last execution time of its Batches, 8 bytes big-endian each
/// (metis `range_word`).
pub fn range_word(first: &DaPublicValues, last: &DaPublicValues) -> B256 {
    let mut range = [0; 32];
    range[..8].copy_from_slice(&first.startHeight.to_be_bytes());
    range[8..16].copy_from_slice(&last.endHeight.to_be_bytes());
    range[16..24].copy_from_slice(&first.startExecutionTime.to_be_bytes());
    range[24..].copy_from_slice(&last.endExecutionTime.to_be_bytes());
    B256::from(range)
}

/// Digest of a list of encoded [`Fact`]s: `keccak256(abi.encode(keccak256(tag), facts))`.
pub fn history_facts_digest(facts: &[Vec<u8>]) -> B256 {
    let facts: Vec<alloy_primitives::Bytes> = facts.iter().map(|f| f.clone().into()).collect();
    keccak256((keccak256(HISTORY_FACTS_TAG), facts).abi_encode_params())
}

/// The key commitment a verifier adapter holds for a Ziren key digest: its
/// eight words, big-endian.
pub fn vkey_commitment(vkey: &[u32; 8]) -> B256 {
    let mut bytes = [0u8; 32];
    for (chunk, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(vkey) {
        *chunk = word.to_be_bytes();
    }
    B256::from(bytes)
}

/// The checks `L1Settlement.acceptRange` makes on the anchors of a settlement,
/// apart from those against its own state: from `parent` to `post` the
/// execution height does not go back and advances at most one per consensus
/// height, an unchanged execution height keeps the execution state and Outbox,
/// an absent Outbox is all zero, and a present Outbox stays present, keeps its
/// domain, and neither loses messages nor changes its root without a new one.
pub fn check_anchors(parent: &StateAnchor, post: &StateAnchor) -> Result<()> {
    ensure!(
        post.consensusHeight > parent.consensusHeight,
        "consensus height does not advance"
    );
    ensure!(
        post.executionHeight >= parent.executionHeight
            && post.executionHeight - parent.executionHeight
                <= post.consensusHeight - parent.consensusHeight,
        "execution height goes back or outruns the consensus height"
    );
    ensure!(
        post.executionHeight != parent.executionHeight
            || (post.executionBlockHash == parent.executionBlockHash
                && post.executionStateRoot == parent.executionStateRoot
                && post.outbox == parent.outbox),
        "execution state changes at an unchanged execution height"
    );
    let (before, after) = (&parent.outbox, &post.outbox);
    ensure!(
        after.present
            || (after.identity == B256::ZERO && after.root == B256::ZERO && after.count == 0),
        "absent Outbox is not zero"
    );
    if before.present {
        ensure!(
            after.present && after.identity == before.identity,
            "Outbox disappears or changes its domain"
        );
        ensure!(after.count >= before.count, "Outbox loses messages");
        ensure!(
            after.count != before.count || after.root == before.root,
            "Outbox root changes without a message"
        );
    }

    Ok(())
}

/// Run every aggregation check and return what the guest commits.
/// `verify(vkey, public_values)` must verify one proof of that program with
/// those exact public values, and panic if there is none.
pub fn aggregate(
    input: &AggregationInput,
    mut verify: impl FnMut(&[u32; 8], &[u8]),
) -> Result<Settlement> {
    ensure!(!input.da.is_empty(), "no Batch");
    ensure!(!input.ranges.is_empty(), "no range proof");
    ensure!(
        input.facts.len() == input.ranges.len(),
        "one facts list per range proof"
    );

    ensure!(
        input.signatures.len() == input.da.len(),
        "one signature proof per Batch"
    );

    // 1. Sub-proofs: every DA proof, then every signature proof, then every
    // range proof.
    let das = input
        .da
        .iter()
        .map(|bytes| {
            verify(&input.da_vkey, bytes);
            decode_da(bytes)
        })
        .collect::<Result<Vec<_>>>()?;
    let signatures = input
        .signatures
        .iter()
        .map(|bytes| {
            verify(&input.signature_vkey, bytes);
            SignatureJournal::decode(bytes)
        })
        .collect::<Result<Vec<_>>>()?;
    let ranges = input
        .ranges
        .iter()
        .map(|bytes| {
            verify(&input.range_vkey, bytes);
            RangePublicValues::decode(bytes)
        })
        .collect::<Result<Vec<_>>>()?;

    // 2. One network, protocol version and schedule everywhere, and one
    // configuration across the range proofs.
    let first = &das[0];
    let context = (
        first.network,
        first.scheduleCommitment,
        first.protocolVersion,
    );
    ensure!(
        das.iter()
            .all(|d| (d.network, d.scheduleCommitment, d.protocolVersion) == context)
            && signatures
                .iter()
                .all(|s| (s.network, s.schedule_commitment, s.protocol_version) == context)
            && ranges
                .iter()
                .all(|r| (r.network, r.scheduleCommitment, r.protocolVersion) == context),
        "network, protocol version or schedule differs"
    );
    let (network, schedule, version) = context;
    let config_hash = ranges[0].configHash;
    ensure!(
        ranges.iter().all(|r| r.configHash == config_hash),
        "configuration differs"
    );

    // 3. Consecutive Batches.
    for pair in das.windows(2) {
        ensure!(
            pair[0].endHeight.checked_add(1) == Some(pair[1].startHeight)
                && pair[0].endExecutionTime <= pair[1].startExecutionTime
                && pair[0].lastBlockId == pair[1].parentBlockId,
            "Batches are not consecutive"
        );
    }

    // 4. Per Batch, the signature proof is about the DA proof's Batch.
    for (da, signature) in das.iter().zip(&signatures) {
        ensure!(
            signature.start_height == da.startHeight
                && signature.end_height == da.endHeight
                && signature.parent_block_id == da.parentBlockId
                && signature.last_block_id == da.lastBlockId
                && signature.auth_list_commitment == da.authListCommitment,
            "signature proof is not of Batch {}",
            da.batch
        );
    }

    // 5. Within each Batch, the range proofs cover it and chain its replay
    // accumulator and its obligations commitment.
    let mut next = ranges.iter();
    let mut range = next.next();
    for da in &das {
        let start = range.ok_or_else(|| anyhow!("Batch {} has no range proof", da.batch))?;
        ensure!(
            start.batch == da.batch
                && start.startHeight == da.startHeight
                && start.accumulatorBefore
                    == initial_replay_commitment(
                        network,
                        da.startHeight,
                        da.endHeight,
                        da.parentBlockId
                    )
                && start.authBefore
                    == initial_auth_list_commitment(
                        network,
                        ProtocolVersion(version),
                        da.startHeight,
                        da.endHeight,
                        da.parentBlockId
                    )
                && start.parent.consensusBlockID == da.parentBlockId,
            "range proofs do not start at Batch {}",
            da.batch
        );
        let mut current = start;
        loop {
            ensure!(
                current.batch == da.batch
                    && current.startHeight <= current.endHeight
                    && current.parent.consensusHeight.checked_add(1) == Some(current.startHeight)
                    && current.post.consensusHeight == current.endHeight,
                "range proof heights are inconsistent"
            );
            range = next.next();
            if current.endHeight == da.endHeight {
                break;
            }
            let following = range
                .filter(|r| r.batch == da.batch)
                .ok_or_else(|| anyhow!("range proofs end inside Batch {}", da.batch))?;
            ensure!(
                current.endHeight.checked_add(1) == Some(following.startHeight)
                    && current.accumulatorAfter == following.accumulatorBefore
                    && current.authAfter == following.authBefore,
                "range proofs are not consecutive in Batch {}",
                da.batch
            );
            current = following;
        }
        ensure!(
            current.accumulatorAfter == da.replay
                && current.authAfter == da.authListCommitment
                && current.post.consensusBlockID == da.lastBlockId,
            "range proofs do not end at Batch {}",
            da.batch
        );
    }

    ensure!(range.is_none(), "range proofs beyond the last Batch");

    // 6. State continuity across all range proofs, Batch boundaries included.
    for pair in ranges.windows(2) {
        ensure!(
            pair[0].post == pair[1].parent,
            "range proof states do not chain"
        );
    }

    // 7. L1 history.
    for (range, facts) in ranges.iter().zip(&input.facts) {
        ensure!(
            facts.windows(2).all(|pair| pair[0] < pair[1]),
            "facts list is not strictly ascending"
        );
        ensure!(
            history_facts_digest(facts) == range.historyFactsDigest,
            "facts list differs from its range proof"
        );
    }

    let gloas_slot = ranges[0].gloasSlot;
    ensure!(
        ranges.iter().all(|r| r.gloasSlot == gloas_slot),
        "Gloas slot differs"
    );
    let mut merged: Vec<&[u8]> = input.facts.iter().flatten().map(Vec::as_slice).collect();
    merged.sort_unstable();
    merged.dedup();
    let checkpoint = authenticate_history(&input.history, &merged, gloas_slot)?;

    // 8. The publication `L1Settlement` has to find: all blobs of every Batch.
    let bitmaps = das
        .iter()
        .map(|d| full_bitmap(d.blobCount))
        .collect::<Result<Vec<_>>>()?;
    let range = range_word(first, &das[das.len() - 1]);

    // 9. The settled transition as a whole.
    let (parent, post) = (&ranges[0].parent, &ranges[ranges.len() - 1].post);
    check_anchors(parent, post)?;

    // 10. Output.
    let values = |field: fn(&DaPublicValues) -> B256| das.iter().map(field).collect::<Vec<_>>();
    Ok(Settlement {
        values: SettlementPublicValues {
            network,
            instance: input.instance.into(),
            proofConfigHash: input.proof_config_hash.into(),
            scheduleCommitment: schedule,
            batchCommitment: batch_commitment(&values(|d| d.batch))?,
            replayCommitment: replay_commitment(&values(|d| d.replay))?,
            rangePublicationCommitment: range_publication_commitment(range, &bitmaps),
            historyCheckpointID: checkpoint,
            parent: parent.clone(),
            post: post.clone(),
        },
        programs: ProgramWords {
            rangeVkeyCommitment: vkey_commitment(&input.range_vkey),
            daVkeyCommitment: vkey_commitment(&input.da_vkey),
            signatureVkeyCommitment: vkey_commitment(&input.signature_vkey),
            configHash: config_hash,
        },
    })
}

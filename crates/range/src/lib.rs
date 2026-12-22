//! Inputs, replay and public values of the Metis range guest.
//!
//! A range proof replays the unsigned records of consecutive heights of one
//! Batch with Metis `RangeReplay`, either from Genesis or from an accepted
//! parent, and commits [`RangePublicValues`]. The aggregation guest joins
//! range proofs to each other, to the Batch's DA proof and to the Batch's
//! signature proof.
//!
//! The records carry no signatures. The replay authenticates everything else
//! about a record against the parent state: its height, parent, network and
//! profiles, the validator and the winning sequencer as the parent state
//! binds them, the auction, the selection and the result. It returns, per
//! height, the roots of the signature obligations this leaves open: the
//! winning Bid by the sequencer's key, the result by the validator's key,
//! and the key-reveal proofs of possession. The guest folds them into a rolling commitment, as it folds
//! the records into the replay accumulator: `authAfter` is `authBefore`
//! extended by Metis `append_auth_height(auth, height, roots)` for every
//! height. `authBefore` is an input and is committed as given. A range proof
//! therefore shows a transition only on the condition that those obligations
//! are signed; aggregation requires the fold of a whole Batch to run from the
//! Batch's initial commitment to the `authListCommitment` the signature
//! program proved signatures for.
//!
//! L1 sources are not authenticated by the replay either: it runs with Metis
//! `Finality::External`, which checks only that a source's fields are those
//! of its execution header and that its finalized Beacon header proves that
//! header's hash. No light client runs. What the replay trusts is therefore
//! exactly:
//!
//! - the parent state, committed as `parent`;
//! - the rollup configuration, committed as [`RollupConfig::hash`];
//! - that the obligations folded into `authAfter` are signed;
//! - that the execution block of every L1 source it used is finalized
//!   Ethereum history. The sources are committed as History Facts (see
//!   [`fact`]), and the aggregation guest authenticates each under a
//!   checkpoint registered on L1. A range proof is sound only together with
//!   those checks.
//!
//! The source protocol profile is pinned here. The replay computes the
//! protocol and execution profiles of every height from the protocol's
//! profile definition, which is compiled into `metis-execution-stf`, and the
//! Hub upgrade heights of the rollup configuration, and rejects a record
//! whose `open.protocol_profile` or `open.execution_profile` is another
//! (`signed instance or profile mismatch`). Since the records are the ones
//! the DA proof read, the source profile the DA proof commits is that
//! profile; this guest does not commit it again.
//!
//! `instance`, `profile` and `batch` are settlement context that the replay
//! does not use. They are committed as given; aggregation checks `instance`
//! and `batch` against the DA proof of the Batch and commits `profile`.
use alloy_primitives::{B256, Bytes, U256, keccak256};
use alloy_sol_types::SolValue;
use anyhow::{Context, Result, anyhow, ensure};
use metis_aggregation::{
    Fact, OutboxCheckpoint, RangePublicValues, StateAnchor, history_facts_digest,
};
use metis_execution_stf::replay::{GenesisIdentity, OutboxSchedule, ParentState, RangeReplay};
use metis_protocol::{
    bridge::Checkpoint,
    l1::{Anchor, Authority, BLOB_FORKS, BeaconPreset, Finality},
    normal::{Head, ReplayInputs},
    signature_batch::append_auth_height,
};
use serde::{Deserialize, Serialize};
use ssz::Decode;
use std::collections::BTreeSet;

#[cfg(feature = "archive")]
pub mod archive;

/// Domain tag of [`RollupConfig::hash`], as in `SettlementRange.sol`.
pub const ROLLUP_CONFIG_TAG: &[u8] = b"METIS_ROLLUP_CONFIG_V1";

/// Domain tag of [`authority_hash`], as in `SettlementRange.sol`.
pub const L1_AUTHORITY_TAG: &[u8] = b"METIS_L1_AUTHORITY_V1";

alloy_sol_types::sol! {
    /// One fork of [`AuthorityWords`]: `L1BlobFork` of `SettlementRange.sol`.
    struct BlobForkWords {
        bool hasTime;
        uint64 time;
        bool hasSchedule;
        uint64 max;
        uint64 baseFeeUpdateFraction;
    }

    /// The words [`authority_hash`] hashes, as [`authority_words`] gives
    /// them: the tag and `L1Authority` of `SettlementRange.sol`.
    struct AuthorityWords {
        bytes32 tag;
        uint8 preset;
        uint64 chainId;
        bytes32 executionGenesis;
        uint64 genesisTime;
        bytes32 genesisValidatorsRoot;
        uint64 slotSeconds;
        uint64 fuluEpoch;
        uint64 gloasEpoch;
        bytes32 checkpoint;
        bytes4 forkVersion;
        bool hasGloasVersion;
        bytes4 gloasVersion;
        bool hasOsaka;
        uint64 osakaTime;
        bool hasAmsterdam;
        uint64 amsterdamTime;
        BlobForkWords[7] blobForks;
    }
}

const _: () = assert!(BLOB_FORKS == 7);

/// The hash of an L1 authority, a word of [`RollupConfig::hash`]:
/// `keccak256` over the ABI encoding of the tag and the fields the replay
/// reads, 52 words, an absent value as a zero word. `l1AuthorityHash` of
/// `SettlementRange.sol` computes the same.
///
/// It is of the parsed authority, so the fields of `authority.json` that the
/// replay does not read, the order of its keys and its spacing do not change
/// it.
pub fn authority_hash(a: &Authority) -> B256 {
    keccak256(authority_words(a).abi_encode())
}

/// The words of `a` that [`authority_hash`] hashes. An absent value is zero
/// with its flag false.
pub fn authority_words(a: &Authority) -> AuthorityWords {
    let gloas_version = a.light_client.gloas_version;
    AuthorityWords {
        tag: keccak256(L1_AUTHORITY_TAG),
        preset: match a.preset {
            BeaconPreset::Mainnet => 0,
            BeaconPreset::Minimal => 1,
        },
        chainId: a.chain.chain_id,
        executionGenesis: a.genesis.0.into(),
        genesisTime: a.beacon_genesis.genesis_time,
        genesisValidatorsRoot: a.beacon_genesis.genesis_validators_root.0.into(),
        slotSeconds: a.slot_seconds,
        fuluEpoch: a.fulu_epoch,
        gloasEpoch: a.gloas_epoch,
        checkpoint: a.light_client.checkpoint.0.into(),
        forkVersion: a.light_client.fork_version.0.into(),
        hasGloasVersion: gloas_version.is_some(),
        gloasVersion: gloas_version.map(|v| v.0).unwrap_or_default().into(),
        hasOsaka: a.chain.osaka_time.is_some(),
        osakaTime: a.chain.osaka_time.unwrap_or_default(),
        hasAmsterdam: a.chain.amsterdam_time.is_some(),
        amsterdamTime: a.chain.amsterdam_time.unwrap_or_default(),
        blobForks: a.chain.blob_forks().map(|(time, schedule)| BlobForkWords {
            hasTime: time.is_some(),
            time: time.unwrap_or_default(),
            hasSchedule: schedule.is_some(),
            max: schedule.map_or(0, |s| s.max),
            baseFeeUpdateFraction: schedule.map_or(0, |s| s.base_fee_update_fraction),
        }),
    }
}

/// The Metis network configuration a replay runs under: the Genesis manifest
/// identity, the execution Genesis height, the Outbox domain schedule and the
/// L1 authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollupConfig {
    /// Metis network instance ID.
    pub instance: B256,
    pub chain_id: u64,
    pub execution_profile: B256,
    /// Hub upgrade heights, `[0, 0]` for none.
    pub upgrades: [u64; 2],
    /// Execution height of Genesis.
    pub execution_genesis: u64,
    /// Outbox domain schedule, if the network has an Outbox.
    pub outbox: Option<Schedule>,
    /// The L1 authority, as parsed from `authority.json`.
    pub authority: Authority,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub initial: B256,
    /// Activation height and domain of the successor.
    pub successor: Option<(u64, B256)>,
}

impl RollupConfig {
    /// The `rollupConfigHash` the range guest commits and a Metis
    /// `ProofConfig` holds:
    ///
    /// `keccak256(abi.encode(keccak256(ROLLUP_CONFIG_TAG), instance, chainId,
    /// executionProfile, upgrades[0], upgrades[1], executionGenesis,
    /// hasOutbox, outboxInitial, hasSuccessor, successorHeight,
    /// successorDomain, authorityHash))`, absent values zero.
    ///
    /// | Word | Type | Value |
    /// | --- | --- | --- |
    /// | `instance` | bytes32 | Metis network instance ID |
    /// | `chainId` | uint64 | Execution chain ID |
    /// | `executionProfile` | bytes32 | Execution profile ID of the Genesis manifest |
    /// | `upgrades[0]`, `upgrades[1]` | uint64 | Hub upgrade heights, zero for none |
    /// | `executionGenesis` | uint64 | Execution height of Genesis |
    /// | `hasOutbox`, `outboxInitial` | bool, bytes32 | Whether there is an Outbox, and its initial domain (`L1Settlement.outboxDomain`) |
    /// | `hasSuccessor`, `successorHeight`, `successorDomain` | bool, uint64, bytes32 | The scheduled successor domain (`outboxActivationE`, `successorOutboxDomain`) |
    /// | `authorityHash` | bytes32 | [`authority_hash`] of the L1 authority |
    ///
    /// Thirteen words, 416 bytes. `rollupConfigHash` of `SettlementRange.sol`
    /// computes the same.
    pub fn hash(&self) -> B256 {
        let outbox = self.outbox.unwrap_or(Schedule {
            initial: B256::ZERO,
            successor: None,
        });
        let (activation, successor) = outbox.successor.unwrap_or_default();
        keccak256(
            (
                keccak256(ROLLUP_CONFIG_TAG),
                self.instance,
                self.chain_id,
                self.execution_profile,
                self.upgrades[0],
                self.upgrades[1],
                self.execution_genesis,
                self.outbox.is_some(),
                outbox.initial,
                outbox.successor.is_some(),
                activation,
                successor,
                authority_hash(&self.authority),
            )
                .abi_encode_params(),
        )
    }
}

/// Where the replay starts.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Start {
    /// At Genesis: its SSZ `normal::Head` and the JSON L1 evidence its
    /// source is authenticated with. Checked by `RangeReplay::from_genesis`.
    Genesis { head: Vec<u8>, evidence: String },
    /// At an accepted parent height, see [`ParentInput`].
    Parent(Box<ParentInput>),
}

/// The parent state `RangeReplay::from_parent` authenticates.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ParentInput {
    /// SSZ `normal::Header` of the parent height.
    pub header: Vec<u8>,
    /// RLP of the execution header the parent header names by hash: the
    /// parent's own block if the parent is a NORMAL height, else the last
    /// execution block before it. It gives the execution height and state
    /// root, which the result header does not carry.
    pub execution_header: Vec<u8>,
    /// Outbox checkpoint after the parent height.
    pub outbox: Option<OutboxState>,
    /// L1 source the parent CL state publishes.
    pub published: L1Source,
    /// CL frontier opening the `L1_ANCHOR` leaf against the parent consensus root.
    pub source_frontier: Vec<u8>,
    /// Execution trie nodes of the parent's latest L1Origin record.
    pub origin_nodes: Vec<Vec<u8>>,
}

/// `metis_protocol::bridge::Checkpoint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxState {
    pub identity: B256,
    pub root: B256,
    pub count: u64,
}

/// `metis_protocol::l1::Anchor`, fees big-endian.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1Source {
    pub finalized: B256,
    pub fork_version: [u8; 4],
    pub slot: u64,
    pub execution: B256,
    pub number: u64,
    pub state: B256,
    pub time: u64,
    pub base_fee: U256,
    pub blob_fee: U256,
}

impl From<&Anchor> for L1Source {
    fn from(a: &Anchor) -> Self {
        Self {
            finalized: a.finalized.into(),
            fork_version: a.fork_version,
            slot: a.slot,
            execution: a.execution.into(),
            number: a.number,
            state: a.state.into(),
            time: a.time,
            base_fee: a.base_fee,
            blob_fee: a.blob_fee,
        }
    }
}

impl From<&L1Source> for Anchor {
    fn from(s: &L1Source) -> Self {
        Self {
            finalized: s.finalized.0,
            fork_version: s.fork_version,
            slot: s.slot,
            execution: s.execution.0,
            number: s.number,
            state: s.state.0,
            time: s.time,
            base_fee: s.base_fee,
            blob_fee: s.blob_fee,
        }
    }
}

/// The inputs of one height, as `RangeReplay::advance_unsigned` takes them.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HeightInput {
    /// SSZ `ReplayInputs`, the unsigned record: the bytes the DA proof decoded.
    pub record: Vec<u8>,
    /// RLP replay Witness.
    pub witness: Vec<u8>,
    /// Execution header (NORMAL) or candidate header, else empty.
    pub header: Vec<u8>,
    pub requests: Vec<Vec<u8>>,
    pub release_code: Vec<Vec<u8>>,
    /// JSON L1 History authenticating a new source, if the height needs one.
    pub history: Option<String>,
}

/// The range guest's input.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RangeInput {
    pub config: RollupConfig,
    /// Settlement instance ID, committed as given.
    pub settlement_instance: B256,
    /// Settlement profile ID, committed as given.
    pub settlement_profile: B256,
    /// BatchID of the Batch the heights belong to, committed as given.
    pub batch: B256,
    /// Batch replay accumulator before the first height.
    pub accumulator_before: B256,
    /// Commitment to the Batch's signature obligations before the first
    /// height: Metis `initial_auth_list_commitment` for the first range of a
    /// Batch, else the `authAfter` of the range before. Committed as given.
    pub auth_before: B256,
    pub start: Start,
    /// At least one height, consecutive from the start's height + 1.
    pub heights: Vec<HeightInput>,
}

/// One step of the Batch replay accumulator (Metis `ReplayAccumulator::push_replay`)
/// over the SSZ `ReplayInputs` of a height:
/// `keccak256(keccak256("METIS_REPLAY_STEP_V1") ‖ accumulator ‖
/// keccak256(keccak256("METIS_REPLAY_RECORD_V1") ‖ height ‖ len ‖ record))`,
/// height 8 and length 4 bytes big-endian.
pub fn replay_step(accumulator: B256, height: u64, record: &[u8]) -> Result<B256> {
    let len = u32::try_from(record.len())?;
    let mut preimage = Vec::with_capacity(44 + record.len());
    preimage.extend_from_slice(keccak256(b"METIS_REPLAY_RECORD_V1").as_slice());
    preimage.extend_from_slice(&height.to_be_bytes());
    preimage.extend_from_slice(&len.to_be_bytes());
    preimage.extend_from_slice(record);
    let record = keccak256(preimage);
    let mut step = Vec::with_capacity(96);
    step.extend_from_slice(keccak256(b"METIS_REPLAY_STEP_V1").as_slice());
    step.extend_from_slice(accumulator.as_slice());
    step.extend_from_slice(record.as_slice());
    Ok(keccak256(step))
}

/// The part of an L1 evidence the replay reads: the finalized light-client
/// header and the execution header. A bootstrap, committee updates and
/// signatures are for a light client, which the replay does not run.
pub fn bare_evidence(evidence: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "light": {
            "version": evidence["light"]["version"],
            "data": { "finalized_header": evidence["light"]["data"]["finalized_header"] },
        },
        "header": evidence["header"],
    })
}

/// [`bare_evidence`] of a History's evidence. The History's execution and
/// Beacon ancestry are for the light client too.
pub fn bare_history(history: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "Evidence": bare_evidence(&history["Evidence"]) })
}

/// The History [`Fact`] of an L1 source the replay used, whose finality the
/// aggregation guest authenticates.
/// Encoded facts order by slot.
pub fn fact(source: &Anchor) -> Vec<u8> {
    Fact {
        slot: source.slot,
        beacon: source.finalized.into(),
        execution: source.execution.into(),
    }
    .encode()
}

/// First Gloas slot of the authority's L1, `u64::MAX` if Gloas is not
/// scheduled (`gloasEpoch` of `u64::MAX`).
pub fn gloas_slot(authority: &Authority) -> u64 {
    let slots_per_epoch = match authority.preset {
        BeaconPreset::Mainnet => 32,
        BeaconPreset::Minimal => 8,
    };
    authority.gloas_epoch.saturating_mul(slots_per_epoch)
}

/// The [`StateAnchor`] of a replayed head and its Outbox checkpoint.
pub fn state_anchor(head: &Head, outbox: Option<Checkpoint>) -> StateAnchor {
    let outbox = outbox.map_or(
        OutboxCheckpoint {
            present: false,
            identity: B256::ZERO,
            root: B256::ZERO,
            count: 0,
        },
        |c| OutboxCheckpoint {
            present: true,
            identity: c.identity,
            root: c.root,
            count: c.count,
        },
    );
    StateAnchor {
        consensusHeight: head.h,
        consensusBlockID: head.block_id.into(),
        consensusStateRoot: head.consensus_root.into(),
        executionHeight: head.e,
        executionBlockHash: head.execution_hash.into(),
        executionStateRoot: head.execution_root.into(),
        outbox,
    }
}

/// The replay's output: its public values and the History Facts behind
/// `historyFactsDigest`, which the aggregation input carries.
#[derive(Debug, PartialEq, Eq)]
pub struct RangeOutput {
    pub public_values: RangePublicValues,
    pub facts: Vec<Vec<u8>>,
}

/// Replay `input.heights` and return the public values; any failed check is an error.
pub fn replay(input: &RangeInput) -> Result<RangeOutput> {
    ensure!(!input.heights.is_empty(), "empty range");
    let config = &input.config;
    let authority = config.authority.clone();
    let gloas_slot = gloas_slot(&authority);
    let identity = GenesisIdentity {
        instance: config.instance,
        chain_id: config.chain_id,
        execution_profile: config.execution_profile,
        upgrades: config.upgrades,
    };
    let schedule = config.outbox.map(|s| OutboxSchedule {
        initial: s.initial,
        successor: s.successor,
    });
    let mut facts = BTreeSet::new();
    let mut range = match &input.start {
        Start::Genesis { head, evidence } => {
            let head =
                Head::from_ssz_bytes(head).map_err(|e| anyhow!("Genesis head SSZ: {e:?}"))?;
            ensure!(
                head.e == config.execution_genesis,
                "Genesis head differs from the execution Genesis height"
            );
            let evidence: serde_json::Value =
                serde_json::from_str(evidence).context("Genesis evidence JSON")?;
            RangeReplay::from_genesis(
                head,
                identity,
                schedule,
                authority,
                Finality::External,
                &evidence,
            )?
        }
        Start::Parent(resume) => RangeReplay::from_parent(
            identity,
            config.execution_genesis,
            schedule,
            authority,
            Finality::External,
            ParentState {
                header: &resume.header,
                execution_header: &resume.execution_header,
                outbox: resume.outbox.map(|c| Checkpoint {
                    identity: c.identity,
                    root: c.root,
                    count: c.count,
                }),
                published: (&resume.published).into(),
                source_frontier: &resume.source_frontier,
                origin_nodes: resume
                    .origin_nodes
                    .iter()
                    .cloned()
                    .map(Bytes::from)
                    .collect(),
            },
        )?,
    };

    // The starting parent L1 anchor: INHERIT steps reuse it, so a range that
    // only inherits still commits to it.
    facts.insert(fact(range.published()));
    let parent = state_anchor(range.head(), range.outbox());
    let mut accumulator = input.accumulator_before;
    let mut auth = input.auth_before;
    for height in &input.heights {
        let history: Option<serde_json::Value> = height
            .history
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .context("History JSON")?;
        let bytes =
            |items: &[Vec<u8>]| -> Vec<Bytes> { items.iter().cloned().map(Bytes::from).collect() };
        // The accumulator is over the given bytes. It reaches the DA proof's
        // only if they are the canonical bytes the DA proof decoded, so the
        // encoding needs no check here.
        let record = ReplayInputs::from_ssz_bytes(&height.record)
            .map_err(|e| anyhow!("record SSZ: {e:?}"))?;
        let (_, roots) = range.advance_unsigned(
            record,
            &height.witness,
            &height.header,
            &bytes(&height.requests),
            &bytes(&height.release_code),
            history.as_ref(),
        )?;
        accumulator = replay_step(accumulator, range.head().h, &height.record)?;
        // The obligations the replay derived from the parent roles, still to
        // be shown signed.
        auth = append_auth_height(auth, range.head().h, &roots)?;
        if history.is_some() {
            // The source this History authenticated: pending, or already published.
            facts.insert(fact(range.pending().unwrap_or(range.published())));
        }
    }

    let post = state_anchor(range.head(), range.outbox());

    // As `L1Settlement.acceptRange` requires of a present Outbox: its domain
    // is the configured one at the post execution height.
    let domain = config.outbox.map(|s| match s.successor {
        Some((activation, next)) if post.executionHeight >= activation => next,
        _ => s.initial,
    });
    ensure!(
        !post.outbox.present || domain == Some(post.outbox.identity),
        "Outbox domain differs from the configured one"
    );
    let facts: Vec<Vec<u8>> = facts.into_iter().collect();
    Ok(RangeOutput {
        public_values: RangePublicValues {
            network: config.instance,
            instance: input.settlement_instance,
            profile: input.settlement_profile,
            batch: input.batch,
            rollupConfigHash: config.hash(),
            startHeight: parent.consensusHeight + 1,
            endHeight: post.consensusHeight,
            accumulatorBefore: input.accumulator_before,
            accumulatorAfter: accumulator,
            authBefore: input.auth_before,
            authAfter: auth,
            historyFactsDigest: history_facts_digest(&facts),
            gloasSlot: gloas_slot,
            parent,
            post,
        },
        facts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::b256;

    const VECTOR_AUTHORITY: &str = r#"{
        "preset": "minimal",
        "chain": {
            "chainId": 754157,
            "cancunTime": 0,
            "pragueTime": 0,
            "osakaTime": 0,
            "bpo1Time": 10,
            "amsterdamTime": 1795874074,
            "blobSchedule": {
                "cancun": {"target": 3, "max": 6, "baseFeeUpdateFraction": 3338477},
                "prague": {"target": 6, "max": 9, "baseFeeUpdateFraction": 5007716},
                "bpo3": {"target": 9, "max": 12, "baseFeeUpdateFraction": 111}
            }
        },
        "genesis": "0x5555555555555555555555555555555555555555555555555555555555555555",
        "beaconGenesis": {"genesis_time": "1795873690", "genesis_validators_root": "0x6666666666666666666666666666666666666666666666666666666666666666"},
        "slotSeconds": 3,
        "fuluEpoch": "0",
        "gloasEpoch": "16",
        "lightClient": {"Checkpoint": "0x7777777777777777777777777777777777777777777777777777777777777777", "ForkVersion": "0x060b81ed", "GloasVersion": "0x070b81ed"}
    }"#;

    fn vector_authority() -> Authority {
        serde_json::from_str(VECTOR_AUTHORITY).unwrap()
    }

    /// The hashes are of `cast abi-encode` of the same words, computed
    /// independently of this crate, and are also pinned for metis
    /// `l1AuthorityHash` (`testL1AuthorityHashVectors`).
    #[test]
    fn authority_hash_vectors() {
        let authority = vector_authority();
        let full = b256!("31baebf44f9ccdf6bde16130758b18ca92fb0b8aa6a5be2547e37e37aa05ad86");
        assert_eq!(authority_hash(&authority), full);

        // The same authority written another way: other key order and
        // spacing, mixed-case hex, and fields the replay does not read.
        let rewritten: Authority = serde_json::from_str(
            r#"{"lightClient":{"GloasVersion":"0x070B81ED","ForkVersion":"0x060b81ed","Checkpoint":"0x7777777777777777777777777777777777777777777777777777777777777777"},
            "gloasEpoch":"16","fuluEpoch":"0","slotSeconds":3,"unread":{"a":[1]},
            "beaconGenesis":{"genesis_fork_version":"0x000b81ed","genesis_validators_root":"0x6666666666666666666666666666666666666666666666666666666666666666","genesis_time":"1795873690"},
            "genesis":"0x5555555555555555555555555555555555555555555555555555555555555555",
            "chain":{"blobSchedule":{"bpo3":{"baseFeeUpdateFraction":111,"max":12},"bpo2":null,
            "prague":{"max":9,"baseFeeUpdateFraction":5007716,"target":6},"cancun":{"max":6,"baseFeeUpdateFraction":3338477}},
            "amsterdamTime":1795874074,"bpo1Time":10,"osakaTime":0,"pragueTime":0,"cancunTime":0,"londonBlock":0,
            "chainId":754157},"preset":"minimal"}"#,
        )
        .unwrap();
        assert_eq!(rewritten, authority);
        assert_eq!(authority_hash(&rewritten), full);

        // No Gloas: its version and the Amsterdam time are zero words.
        let mut no_gloas = authority.clone();
        no_gloas.gloas_epoch = u64::MAX;
        no_gloas.light_client.gloas_version = None;
        no_gloas.chain.amsterdam_time = None;
        assert_eq!(
            authority_hash(&no_gloas),
            b256!("75bb297820f11ec6b974d8d6e1ba7ae0987b955450ca5946ac9676f1bbfb7436")
        );

        // A field the replay reads is bound, also in the last fork.
        let mut other = authority.clone();
        other.slot_seconds = 2;
        assert_ne!(authority_hash(&other), full);
        let mut other = authority.clone();
        other.chain.bpo5_time = Some(0);
        assert_ne!(authority_hash(&other), full);
    }

    /// As [`authority_hash_vectors`], pinned for metis `rollupConfigHash`
    /// (`testRollupConfigHashVectors`).
    #[test]
    fn rollup_config_hash_vectors() {
        let config = RollupConfig {
            instance: B256::repeat_byte(0x11),
            chain_id: 1088,
            execution_profile: B256::repeat_byte(0x22),
            upgrades: [5, 9],
            execution_genesis: 7,
            outbox: Some(Schedule {
                initial: B256::repeat_byte(0x33),
                successor: Some((20, B256::repeat_byte(0x44))),
            }),
            authority: vector_authority(),
        };
        assert_eq!(
            config.hash(),
            b256!("f2607cd802b99cfe51f6a44954709f0ad32c48c9f141f70b2636692f12931f6c")
        );

        // No successor: its flag, height and domain are zero.
        let mut no_successor = config.clone();
        no_successor.outbox.as_mut().unwrap().successor = None;
        assert_eq!(
            no_successor.hash(),
            b256!("49793b9bef05d8b6f0b69241ad361d29a7e1595918640159364a8cb40fd5d028")
        );

        // No Outbox and no Hub upgrade.
        let bare = RollupConfig {
            upgrades: [0, 0],
            outbox: None,
            ..config.clone()
        };
        assert_eq!(
            bare.hash(),
            b256!("399891dc9b38c016dc6f5341523fa8fd747456f460de75e70de48844af30eed3")
        );

        // Every field is bound, the authority by its hash.
        let mut other = config.clone();
        other.authority.slot_seconds = 2;
        assert_ne!(other.hash(), config.hash());
        let mut other = config.clone();
        other.execution_genesis += 1;
        assert_ne!(other.hash(), config.hash());
    }
}

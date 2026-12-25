//! Authentication of the History Facts under a finalized Ethereum checkpoint
//! registered in Metis `HistoryRegistry`.
//!
//! A [`Fact`] names an L1 source the replay used: a finalized Beacon block,
//! by slot and root, and the execution block Metis pairs with it. Metis's L1
//! has Gloas active from its first block, so a Beacon block holds a builder's
//! bid (EIP-7732) and Metis pairs it with the parent of the bid's block. The
//! guest authenticates every fact of a settlement from one checkpoint:
//!
//! 1. The checkpoint is the finalized Beacon block `HistoryRegistry`
//!    registered from EIP-4788. Its ID is recomputed from its preimage, so
//!    `L1Settlement`'s check that the ID is registered binds every field.
//! 2. An SSZ branch from the checkpoint block's `body_root` gives the
//!    **checkpoint L1 block hash**: the hash of the parent of its bid's block.
//! 3. Execution headers hash-link that block down to the oldest fact's. Every
//!    fact's execution hash is one of them. This authenticates what a source
//!    gives the L2 state: its execution header holds the state root, time and
//!    fee fields the replay checks the source against.
//! 4. Beacon headers hash-link the checkpoint block down to the oldest fact's
//!    Beacon block by `parent_root`. Every fact's root and slot are those of
//!    one of them.
//!
//! No Beacon state is read: the witness is the checkpoint block's header and
//! execution branch, the execution headers, and the Beacon headers from the
//! checkpoint down to the oldest fact.
//!
//! **Step 4 does not tie a Beacon block to its execution block.** No
//! execution header names the Beacon block that builds on it, and Beacon
//! blocks whose payloads were withheld share one. The range guest checks the
//! pairing: the fact's Beacon header proves the execution hash in its body
//! (Metis `l1::external`). Here the Beacon block is shown to be finalized,
//! and the execution block too.
//!
//! Metis defines the checkpoint ID (`HistoryRegistry.sol`). The History Facts
//! encoding and digest are defined here, since only the range and aggregation
//! programs read them.
use alloy_primitives::{B256, keccak256};
use alloy_sol_types::SolValue;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Domain of the checkpoint ID (Metis `HistoryRegistry.DOMAIN`).
pub const CHECKPOINT_TAG: &[u8] = b"METIS_HISTORY_CHECKPOINT_V1";

/// Generalized index of `signed_execution_payload_bid.message.parent_block_hash`
/// in a Gloas `BeaconBlockBody` (go-ethereum `BodyIndexExecBlockHashGloas`).
pub const PARENT_HASH_GINDEX: u64 = 2856;

/// Encoded length of a [`Fact`].
pub const FACT_LEN: usize = 72;

/// An L1 source the replay used: the finalized Beacon block of `slot` has
/// root `beacon`, and `execution` is the parent of its bid's block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fact {
    pub slot: u64,
    pub beacon: B256,
    pub execution: B256,
}

impl Fact {
    /// `slot ‖ beacon ‖ execution`, the slot 8 bytes big-endian, so that
    /// encoded facts order by slot.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(FACT_LEN);
        out.extend_from_slice(&self.slot.to_be_bytes());
        out.extend_from_slice(self.beacon.as_slice());
        out.extend_from_slice(self.execution.as_slice());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() == FACT_LEN, "wrong fact length");
        Ok(Self {
            slot: u64::from_be_bytes(bytes[..8].try_into().expect("8 bytes")),
            beacon: B256::from_slice(&bytes[8..40]),
            execution: B256::from_slice(&bytes[40..]),
        })
    }
}

/// A `BeaconBlockHeader`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeaconHeader {
    pub slot: u64,
    pub proposer_index: u64,
    pub parent_root: [u8; 32],
    pub state_root: [u8; 32],
    pub body_root: [u8; 32],
}

impl BeaconHeader {
    /// SSZ hash tree root: the Beacon block root.
    pub fn root(&self) -> B256 {
        let zero = [0; 32];
        merkle_root(&[
            word(self.slot),
            word(self.proposer_index),
            self.parent_root,
            self.state_root,
            self.body_root,
            zero,
            zero,
            zero,
        ])
        .into()
    }
}

/// The finalized checkpoint the facts are authenticated under.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Checkpoint {
    /// `HistoryRegistry.network`.
    pub network: [u8; 32],
    /// `HistoryRegistry.instance`.
    pub instance: [u8; 32],
    /// `HistoryRegistry.historyVersion`.
    pub version: u32,
    /// Finalized checkpoint epoch the registry registered the block under.
    pub epoch: u64,
    /// Header of the finalized Beacon block.
    pub header: BeaconHeader,
    /// Hash of the parent of the bid's block of the finalized Beacon block.
    pub execution: [u8; 32],
    /// SSZ siblings from `execution` to `header.body_root`, leaf first, at
    /// [`PARENT_HASH_GINDEX`].
    pub execution_branch: Vec<[u8; 32]>,
}

/// What authenticates the merged History Facts of a settlement. Nothing in
/// it is trusted.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HistoryWitness {
    pub checkpoint: Checkpoint,
    /// RLP execution headers, newest first: the checkpoint's execution block,
    /// then each one's parent, down to the oldest fact's execution block.
    pub headers: Vec<Vec<u8>>,
    /// Beacon headers from the checkpoint block's parent down to the oldest
    /// fact's block, newest first. Empty if that block is the checkpoint's.
    pub ancestors: Vec<BeaconHeader>,
}

/// The ID `HistoryRegistry.registerFinalizedCheckpoint` registers:
/// `keccak256(abi.encode(keccak256(CHECKPOINT_TAG), network, instance, epoch,
/// slot, blockRoot, stateRoot, historyVersion))`.
pub fn checkpoint_id(
    network: B256,
    instance: B256,
    epoch: u64,
    slot: u64,
    block_root: B256,
    state_root: B256,
    version: u32,
) -> B256 {
    keccak256(
        (
            keccak256(CHECKPOINT_TAG),
            network,
            instance,
            epoch,
            slot,
            block_root,
            state_root,
            version,
        )
            .abi_encode_params(),
    )
}

/// Authenticate every merged History Fact under the witness's checkpoint and
/// return the checkpoint's ID.
///
/// `facts` are the encoded facts of all range proofs, strictly ascending.
pub fn authenticate_history(witness: &HistoryWitness, facts: &[&[u8]]) -> Result<B256> {
    let checkpoint = &witness.checkpoint;
    let head = &checkpoint.header;
    let block_root = head.root();
    ensure!(
        branch_root(
            checkpoint.execution,
            &checkpoint.execution_branch,
            PARENT_HASH_GINDEX
        )? == head.body_root,
        "execution branch differs from the checkpoint block body"
    );

    // The execution chain below the checkpoint: each header's hash.
    let mut chain = Vec::with_capacity(witness.headers.len());
    let mut expected = B256::from(checkpoint.execution);
    for raw in &witness.headers {
        let hash = keccak256(raw);
        ensure!(hash == expected, "execution headers do not hash-link");
        chain.push(hash);
        expected = parent_hash(raw)?;
    }

    // The Beacon chain below the checkpoint: each block's root and slot.
    let mut canon = Vec::with_capacity(witness.ancestors.len() + 1);
    canon.push((block_root, head.slot));
    let mut expected = B256::from(head.parent_root);
    for header in &witness.ancestors {
        ensure!(
            header.root() == expected,
            "Beacon headers below the checkpoint do not hash-link"
        );
        canon.push((expected, header.slot));
        expected = header.parent_root.into();
    }

    ensure!(!facts.is_empty(), "no history fact");

    // Newest fact first, as both chains run. A later slot never has an
    // earlier execution block, and slots that follow a withheld payload
    // share one.
    let (mut at, mut on) = (0, 0);
    let mut newer: Option<u64> = None;
    for bytes in facts.iter().rev() {
        let fact = Fact::decode(bytes)?;
        ensure!(
            newer.is_none_or(|slot| fact.slot < slot),
            "facts of one slot differ"
        );
        newer = Some(fact.slot);

        while chain.get(at).is_some_and(|hash| *hash != fact.execution) {
            at += 1;
        }
        ensure!(
            at < chain.len(),
            "fact is not in the checkpoint's execution history"
        );

        while canon.get(on).is_some_and(|(root, _)| *root != fact.beacon) {
            on += 1;
        }
        ensure!(
            canon.get(on).is_some_and(|(_, slot)| *slot == fact.slot),
            "fact's Beacon block is not in the checkpoint's history"
        );
    }

    // `at` and `on` are the oldest fact's.
    ensure!(
        on + 1 == canon.len(),
        "Beacon headers below the oldest fact"
    );
    ensure!(
        at + 1 == chain.len(),
        "execution headers below the oldest fact"
    );

    Ok(checkpoint_id(
        checkpoint.network.into(),
        checkpoint.instance.into(),
        checkpoint.epoch,
        head.slot,
        block_root,
        head.state_root.into(),
        checkpoint.version,
    ))
}

/// `parentHash` of an RLP execution header: its first field.
pub fn parent_hash(raw: &[u8]) -> Result<B256> {
    let (fields, tail) = rlp_item(raw, true)?;
    ensure!(tail.is_empty(), "bytes after the execution header");
    let (parent, _) = rlp_item(fields, false).context("short execution header")?;
    ensure!(parent.len() == 32, "execution header parent hash");
    Ok(B256::from_slice(parent))
}

/// Split the first RLP item off `bytes`: its payload and what follows. The
/// item must be a list if `list`, else a string.
fn rlp_item(bytes: &[u8], list: bool) -> Result<(&[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first().context("empty RLP")?;
    let (short, long) = if list { (0xc0, 0xf7) } else { (0x80, 0xb7) };
    if !list && tag < 0x80 {
        return Ok(bytes.split_at(1));
    }
    ensure!(tag >= short && (list || tag < 0xc0), "unexpected RLP kind");
    let (len, rest) = if tag <= long {
        (usize::from(tag - short), rest)
    } else {
        let width = usize::from(tag - long);
        let (digits, rest) = rest.split_at_checked(width).context("short RLP length")?;
        ensure!(width <= 4, "RLP length too long");
        let len = digits
            .iter()
            .fold(0usize, |n, d| (n << 8) | usize::from(*d));
        (len, rest)
    };
    rest.split_at_checked(len).context("short RLP payload")
}

fn pair(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(left);
    hasher.update(right);
    hasher.finalize().into()
}

/// SSZ `uint64`: little-endian in a 32-byte chunk.
fn word(n: u64) -> [u8; 32] {
    let mut out = [0; 32];
    out[..8].copy_from_slice(&n.to_le_bytes());
    out
}

/// Root of the binary Merkle tree over `leaves` (a power of two).
fn merkle_root(leaves: &[[u8; 32]]) -> [u8; 32] {
    debug_assert!(leaves.len().is_power_of_two());
    let mut layer = leaves.to_vec();

    while layer.len() > 1 {
        layer = layer
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[left, right]| pair(left, right))
            .collect();
    }

    layer[0]
}

/// Root of the tree that holds `leaf` at generalized index `gindex` with
/// these siblings, leaf first. The branch must be exactly as deep as the index.
pub fn branch_root(leaf: [u8; 32], siblings: &[[u8; 32]], mut gindex: u64) -> Result<[u8; 32]> {
    ensure!(
        siblings.len() == gindex.ilog2() as usize,
        "wrong branch depth"
    );
    Ok(siblings.iter().fold(leaf, |node, sibling| {
        let parent = if gindex & 1 == 1 {
            pair(sibling, &node)
        } else {
            pair(&node, sibling)
        };
        gindex >>= 1;
        parent
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rlp_items_split() {
        // ["cat", "", 0x7f, <56 bytes>]
        let long = [5u8; 56];
        let mut payload = vec![0x83, b'c', b'a', b't', 0x80, 0x7f, 0xb8, 56];
        payload.extend_from_slice(&long);
        let mut raw = vec![0xf8, payload.len() as u8];
        raw.extend_from_slice(&payload);

        let (mut rest, tail) = rlp_item(&raw, true).unwrap();
        assert!(tail.is_empty());
        for expected in [&b"cat"[..], b"", &[0x7f], &long] {
            let (item, tail) = rlp_item(rest, false).unwrap();
            assert_eq!(item, expected);
            rest = tail;
        }

        assert!(rest.is_empty());

        assert!(rlp_item(&raw, false).is_err(), "a list read as a string");
        assert!(rlp_item(&raw[..raw.len() - 1], true).is_err(), "truncated");
        assert!(rlp_item(&[], false).is_err());
        assert!(rlp_item(&[0xb8], false).is_err(), "missing length");
    }

    #[test]
    fn branch_depth_is_exact() {
        let leaf = [1; 32];
        let siblings = vec![[2; 32]; 11];
        assert!(branch_root(leaf, &siblings, PARENT_HASH_GINDEX).is_ok());
        assert!(branch_root(leaf, &siblings[..10], PARENT_HASH_GINDEX).is_err());
        let long = [siblings.clone(), vec![[0; 32]]].concat();
        assert!(branch_root(leaf, &long, PARENT_HASH_GINDEX).is_err());

        // Index 0b1100: a left child twice, then a right child.
        let first = pair(&leaf, &siblings[0]);
        let second = pair(&first, &siblings[1]);
        assert_eq!(
            branch_root(leaf, &siblings[..3], 0b1100).unwrap(),
            pair(&siblings[2], &second)
        );
    }
}

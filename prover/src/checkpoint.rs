//! Registration of a finalized Ethereum checkpoint in Metis
//! `HistoryRegistry`, which a settlement's History Facts are authenticated
//! under (`metis_aggregation::history`).
//!
//! `registerFinalizedCheckpoint` takes what a light-client finality update
//! holds: the attested Beacon header, the finalized one and the branch
//! between them. It finds the attested header's root in the EIP-4788 Beacon
//! roots contract under the timestamp of the L1 block that named the
//! attested block as its parent, so that timestamp is looked for here.
//!
//! Only the standard Beacon API is used: `light_client/finality_update`.
//! The Beacon roots contract keeps a root for about 27 hours (8191 slots),
//! which a fresh finality update is well inside. Registration is open to
//! anyone and registering the same checkpoint again changes nothing.
use crate::{blobs::Beacon, contracts::Header};
use alloy::{
    eips::BlockNumberOrTag,
    providers::{DynProvider, Provider},
    rpc::types::TransactionRequest,
};
use alloy_primitives::{Address, B256, U256, address};
use alloy_sol_types::SolValue;
use anyhow::{Context, Result, ensure};
use metis_aggregation::{
    history::{BeaconHeader, checkpoint_id},
    witness,
};

/// The EIP-4788 Beacon roots contract.
pub const BEACON_ROOTS: Address = address!("000F3df6D732807Ef1319fB7B8bB8522d0Beac02");

/// Slots the Beacon roots contract keeps a root for (EIP-4788
/// `HISTORY_BUFFER_LENGTH`).
pub const ROOTS_KEPT: u64 = 8191;

/// A checkpoint that can be registered now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The ID the registry gives it.
    pub id: B256,
    /// Timestamp the Beacon roots contract holds the attested root under.
    pub timestamp: u64,
    /// The attested header of the finality update.
    pub observed: BeaconHeader,
    /// Finalized checkpoint epoch of the attested state.
    pub epoch: u64,
    /// The finalized header of the finality update.
    pub finalized: BeaconHeader,
    /// SSZ siblings from the finalized block root to the attested state root.
    pub branch: Vec<B256>,
}

/// The registry's `Header` of a Beacon header.
pub fn header(h: &BeaconHeader) -> Header {
    Header {
        slot: h.slot,
        proposerIndex: h.proposer_index,
        parentRoot: h.parent_root.into(),
        stateRoot: h.state_root.into(),
        bodyRoot: h.body_root.into(),
    }
}

/// The finalized checkpoint epoch a finality branch starts with: its first
/// sibling is the SSZ `epoch` of `Checkpoint(epoch, root)`, a little-endian
/// uint64 padded to 32 bytes.
pub fn branch_epoch(branch: &[B256]) -> Result<u64> {
    let first = branch.first().context("empty finality branch")?;
    let (epoch, padding) = first.split_at(8);
    ensure!(
        padding.iter().all(|b| *b == 0),
        "finality branch does not start with an epoch"
    );
    Ok(u64::from_le_bytes(epoch.try_into().expect("8 bytes")))
}

/// The checkpoint of the Beacon node's latest finality update, if L1 already
/// holds the attested root: the block after the attested one is on L1.
/// `registry_identity` is the registry's network, instance and History
/// version.
pub async fn candidate(
    l1: &DynProvider,
    beacon: &Beacon,
    registry_identity: (B256, B256, u32),
) -> Result<Option<Candidate>> {
    let update = beacon
        .get("/eth/v1/beacon/light_client/finality_update")
        .await
        .context("light-client finality update")?;
    let data = &update["data"];
    let observed = witness::beacon_header(&data["attested_header"]["beacon"])?;
    let finalized = witness::beacon_header(&data["finalized_header"]["beacon"])?;
    let branch: Vec<B256> =
        serde_json::from_value(data["finality_branch"].clone()).context("finality branch")?;
    let epoch = branch_epoch(&branch)?;
    let root = observed.root();

    // EIP-4788 is keyed by the timestamp of the block that has the attested
    // block as its parent: the next slot's, or a later one's when slots were
    // missed. The contract no longer holds a root older than `ROOTS_KEPT`
    // slots, so the search ends there.
    let latest = l1
        .get_block_by_number(BlockNumberOrTag::Latest)
        .await?
        .context("latest L1 block not found")?
        .header
        .timestamp;
    let last = latest.min(beacon.time_of(observed.slot + ROOTS_KEPT));
    let step = beacon.seconds_per_slot();
    let mut timestamp = beacon.time_of(observed.slot + 1);
    let found = loop {
        if timestamp > last {
            break None;
        }
        let call = TransactionRequest::default()
            .to(BEACON_ROOTS)
            .input(U256::from(timestamp).abi_encode().into());

        match l1.call(call).await {
            Ok(held) if held.as_ref() == root.as_slice() => break Some(timestamp),
            Ok(_) => {}
            // The contract reverts for a timestamp it holds no root under.
            Err(e) if e.as_error_resp().is_some() => {}
            // A node that was not reached says nothing about the root.
            Err(e) => return Err(e).context("Beacon roots contract"),
        }

        timestamp += step;
    };
    let Some(timestamp) = found else {
        return Ok(None);
    };

    let (network, instance, version) = registry_identity;
    Ok(Some(Candidate {
        id: checkpoint_id(
            network,
            instance,
            epoch,
            finalized.slot,
            finalized.root(),
            finalized.state_root.into(),
            version,
        ),
        timestamp,
        observed,
        epoch,
        finalized,
        branch,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_of_a_finality_branch() {
        let mut first = [0; 32];
        first[..8].copy_from_slice(&0x0102_0304u64.to_le_bytes());
        let branch = [B256::from(first), B256::repeat_byte(7)];
        assert_eq!(branch_epoch(&branch).unwrap(), 0x0102_0304);

        // Not an SSZ uint64, or no branch.
        first[8] = 1;
        assert!(branch_epoch(&[B256::from(first)]).is_err());
        assert!(branch_epoch(&[]).is_err());
    }
}

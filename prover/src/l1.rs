//! Index of the L1 events the service needs, without a
//! separate index service: registered Batches, their blob publications and
//! history checkpoints. Only blocks up to the configured tag are scanned, so
//! with `safe` or `finalized` a reorg never removes an indexed event.
//!
//! `publishDA` emits `BatchRegistered(batchID, manifest)` the first time a
//! Batch is published and `DAPublished(batchID, groupIndex)` every time: the
//! blobs of that transaction are the Batch's blobs of that group of
//! [`BLOBS_PER_GROUP`] positions, checked by the contract against the
//! Manifest's `blobHashesRoot`, and their bits are set in
//! `publishedBitmap[batchID]`. The event carries no hashes; they are the
//! transaction's.
use crate::{
    contracts::{IHistoryRegistry, IL1Settlement},
    db::{Db, Publication},
};
use alloy::{
    eips::BlockNumberOrTag,
    providers::{DynProvider, Provider},
    rpc::types::{Filter, Log},
};
use alloy_primitives::{Address, B256, U256};
use alloy_sol_types::{SolEvent, SolValue};
use anyhow::{Context, Result, ensure};
use metis_aggregation::{MAX_BLOBS, full_bitmap};
use metis_da_blob::manifest::BLOBS_PER_GROUP;
use std::collections::HashMap;
use tracing::{info, warn};

/// Blocks per `eth_getLogs` call.
const SCAN_CHUNK: u64 = 2_000;

pub struct Indexer {
    pub provider: DynProvider,
    pub settlement: Address,
    pub registry: Address,
    pub start_block: u64,
    pub tag: BlockNumberOrTag,
}

/// Number of blobs of a Batch: `ceil(encodedLength / 130048)`, as
/// `L1Settlement` and the DA guest count them.
pub fn blob_count(manifest: &metis_da::Manifest) -> Result<u32> {
    Ok(manifest.blob_count()?.try_into()?)
}

impl Indexer {
    /// Scan from the stored cursor up to the tagged block. Returns that block.
    pub async fn sync(&self, db: &Db) -> Result<u64> {
        let target = self
            .provider
            .get_block_by_number(self.tag)
            .await?
            .context("tagged L1 block not found")?
            .header
            .number;
        let mut from = match db.cursor().await? {
            Some(done) => done + 1,
            None => self.start_block,
        };
        while from <= target {
            let to = (from + SCAN_CHUNK - 1).min(target);
            self.scan(db, from, to).await?;
            db.set_cursor(to).await?;
            from = to + 1;
        }

        Ok(target)
    }

    async fn scan(&self, db: &Db, from: u64, to: u64) -> Result<()> {
        let settlement = Filter::new()
            .address(self.settlement)
            .event_signature(vec![
                IL1Settlement::BatchRegistered::SIGNATURE_HASH,
                IL1Settlement::DAPublished::SIGNATURE_HASH,
            ])
            .from_block(from)
            .to_block(to);
        let registry = Filter::new()
            .address(self.registry)
            .event_signature(IHistoryRegistry::CheckpointRegistered::SIGNATURE_HASH)
            .from_block(from)
            .to_block(to);
        let mut times: HashMap<B256, u64> = HashMap::new();
        for log in self.provider.get_logs(&settlement).await? {
            self.settlement_log(db, &log, &mut times).await?;
        }
        for log in self.provider.get_logs(&registry).await? {
            let number = log.block_number.context("log without block")?;
            let e = IHistoryRegistry::CheckpointRegistered::decode_log(&log.inner)?.data;
            db.insert_checkpoint(self.registry, e.id, e.epoch, e.slot, number)
                .await?;
            info!(checkpoint = %e.id, slot = e.slot, "history checkpoint registered");
        }

        Ok(())
    }

    /// The versioned hashes of the blobs of transaction `hash`, in order.
    async fn blob_hashes(&self, hash: B256) -> Result<Vec<B256>> {
        let tx: serde_json::Value = self
            .provider
            .raw_request("eth_getTransactionByHash".into(), (hash,))
            .await
            .with_context(|| format!("eth_getTransactionByHash {hash}"))?;
        ensure!(!tx.is_null(), "publication transaction {hash} not found");
        serde_json::from_value(tx["blobVersionedHashes"].clone())
            .with_context(|| format!("transaction {hash} carries no blobs"))
    }

    async fn settlement_log(
        &self,
        db: &Db,
        log: &Log,
        times: &mut HashMap<B256, u64>,
    ) -> Result<()> {
        let number = log.block_number.context("log without block")?;
        let hash = log.block_hash.context("log without block hash")?;
        match log.topic0() {
            Some(&IL1Settlement::BatchRegistered::SIGNATURE_HASH) => {
                let e = IL1Settlement::BatchRegistered::decode_log(&log.inner)?.data;
                // The eight words the BatchID is of.
                let bytes = e.manifest.abi_encode();
                let Ok(manifest) = metis_da::decode_manifest(&bytes) else {
                    warn!(batch = %e.batchID, "undecodable manifest; skipped");
                    return Ok(());
                };
                ensure!(
                    manifest.id() == e.batchID,
                    "BatchRegistered {} with another manifest",
                    e.batchID
                );
                let blobs = blob_count(&manifest)?;
                db.insert_batch(
                    e.batchID,
                    &bytes,
                    manifest.start_height,
                    manifest.end_height,
                    manifest.parent_block_id,
                    manifest.last_block_id,
                    blobs,
                    number,
                )
                .await?;
                info!(batch = %e.batchID, start = manifest.start_height, end = manifest.end_height,
                    blobs, "Batch registered");
            }
            Some(&IL1Settlement::DAPublished::SIGNATURE_HASH) => {
                let e = IL1Settlement::DAPublished::decode_log(&log.inner)?.data;
                let tx = log.transaction_hash.context("log without transaction")?;
                let index = log.log_index.context("log without index")?;
                // `publishDA` takes every blob of its transaction: one group.
                let hashes = self.blob_hashes(tx).await?;
                ensure!(
                    (1..=BLOBS_PER_GROUP).contains(&hashes.len()),
                    "DAPublished of a group in transaction {tx} of {} blobs",
                    hashes.len()
                );
                let offset = e
                    .groupIndex
                    .checked_mul(BLOBS_PER_GROUP as u32)
                    .context("blob group index out of range")?;
                let time = match times.get(&hash) {
                    Some(t) => *t,
                    None => {
                        let t = self
                            .provider
                            .get_block_by_hash(hash)
                            .await?
                            .context("publication block not found")?
                            .header
                            .timestamp;
                        times.insert(hash, t);
                        t
                    }
                };
                db.insert_publication(e.batchID, tx, index, offset, &hashes, number, hash, time)
                    .await?;
            }
            _ => {}
        }

        Ok(())
    }
}

/// `publishedBitmap[batchID]` after `publications`: the bits
/// `offset..offset + count` of each, as `publishDA` sets them.
pub fn published_bitmap(publications: &[Publication]) -> Result<U256> {
    let mut bitmap = U256::ZERO;
    for p in publications {
        let offset = u32::try_from(p.blob_offset)?;
        let count = p.versioned_hashes.len() as u32;
        ensure!(
            count > 0
                && offset
                    .checked_add(count)
                    .is_some_and(|end| end <= MAX_BLOBS),
            "publication outside the bitmap"
        );
        bitmap |= full_bitmap(count)? << offset;
    }

    Ok(bitmap)
}

/// What the publications of a Batch of `blobs` blobs give once every
/// position is published, that is once `publishedBitmap[batchID]` is
/// `(1 << blobs) - 1`; `None` until then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// The versioned hash of every blob, in Batch order.
    pub hashes: Vec<B256>,
    /// Index in `publications` of the one that set the last missing bit: the
    /// bitmap is full in the state of its L1 block and of every later one.
    pub completed_by: usize,
}

/// See [`Published`]. `publications` are in the order L1 included them.
/// Two publications of one position carry the same hash, since the contract
/// checks both against the Manifest's root; anything else is an error.
pub fn published(blobs: u32, publications: &[Publication]) -> Result<Option<Published>> {
    let full = full_bitmap(blobs)?;
    let mut hashes: Vec<Option<B256>> = vec![None; blobs as usize];
    let mut completed_by = None;
    for (index, p) in publications.iter().enumerate() {
        let offset = usize::try_from(p.blob_offset)?;
        ensure!(
            !p.versioned_hashes.is_empty() && offset + p.versioned_hashes.len() <= hashes.len(),
            "publication outside the Batch"
        );
        for (slot, hash) in hashes[offset..].iter_mut().zip(&p.versioned_hashes) {
            let hash = B256::try_from(hash.as_slice()).context("versioned hash")?;
            ensure!(
                slot.is_none_or(|known| known == hash),
                "two publications of one blob position differ"
            );
            *slot = Some(hash);
        }
        if completed_by.is_none() && published_bitmap(&publications[..=index])? == full {
            completed_by = Some(index);
        }
    }

    Ok(completed_by.map(|completed_by| Published {
        hashes: hashes.into_iter().flatten().collect(),
        completed_by,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publication(block: i64, offset: i32, hashes: &[u8]) -> Publication {
        Publication {
            batch_id: vec![0; 32],
            tx_hash: vec![block as u8; 32],
            log_index: 0,
            blob_offset: offset,
            versioned_hashes: hashes.iter().map(|b| vec![*b; 32]).collect(),
            l1_block_number: block,
            l1_block_hash: vec![0; 32],
            l1_block_time: 0,
        }
    }

    #[test]
    fn bitmap_is_the_contract_arithmetic() {
        // `old | (((1 << count) - 1) << offset)`.
        let pubs = [publication(1, 3, &[4, 5]), publication(2, 0, &[1, 2])];
        assert_eq!(published_bitmap(&pubs).unwrap(), U256::from(0x1b));
        assert_eq!(published_bitmap(&pubs[..1]).unwrap(), U256::from(0x18));
        assert_eq!(published_bitmap(&[]).unwrap(), U256::ZERO);

        // The last position of the widest bitmap.
        let top = Publication {
            blob_offset: 255,
            ..publication(1, 0, &[9])
        };
        assert_eq!(published_bitmap(&[top]).unwrap(), U256::from(1) << 255);
        let beyond = Publication {
            blob_offset: 255,
            ..publication(1, 0, &[9, 9])
        };
        assert!(published_bitmap(&[beyond]).is_err());
    }

    #[test]
    fn a_batch_is_published_once_every_position_is() {
        let hashes: Vec<B256> = (1..=5u8).map(B256::repeat_byte).collect();

        // Positions 3..5, then 0..2: position 2 is missing.
        let mut pubs = vec![publication(1, 3, &[4, 5]), publication(2, 0, &[1, 2])];
        assert_eq!(published(5, &pubs).unwrap(), None);

        // An overlapping publication completes it; a later one changes nothing.
        pubs.push(publication(3, 1, &[2, 3]));
        pubs.push(publication(4, 0, &[1, 2, 3, 4, 5]));
        let done = published(5, &pubs).unwrap().unwrap();
        assert_eq!(done.hashes, hashes);
        assert_eq!(done.completed_by, 2);

        // In one transaction.
        let whole = [publication(7, 0, &[1, 2, 3, 4, 5])];
        assert_eq!(published(5, &whole).unwrap().unwrap().completed_by, 0);

        // Not the Batch's: beyond its blobs, or another hash at a position.
        assert!(published(4, &whole).is_err());
        let conflict = [publication(1, 0, &[1, 2, 3]), publication(2, 2, &[9, 4, 5])];
        assert!(published(5, &conflict).is_err());
        assert!(published(0, &[]).is_err());
    }

    #[test]
    fn blob_count_follows_the_encoded_length() {
        let manifest = |length: u64| metis_da::Manifest {
            network_instance_id: B256::ZERO,
            da_codec_version: metis_protocol::DACodecVersion(1),
            auth_list_commitment: B256::ZERO,
            start_height: 1,
            end_height: 1,
            start_execution_time: 1,
            end_execution_time: 1,
            parent_block_id: B256::ZERO,
            last_block_id: B256::ZERO,
            replay_commitment: B256::ZERO,
            encoded_length: length,
            blob_hashes_root: B256::ZERO,
        };
        let capacity = metis_da::BLOB_CAPACITY as u64;
        assert_eq!(capacity, 130_048);
        assert_eq!(blob_count(&manifest(1)).unwrap(), 1);
        assert_eq!(blob_count(&manifest(capacity)).unwrap(), 1);
        assert_eq!(blob_count(&manifest(capacity + 1)).unwrap(), 2);
        let most = metis_da::MAX_BATCH_BYTES as u64;
        assert_eq!(
            u64::from(blob_count(&manifest(most)).unwrap()),
            most / capacity
        );
        assert!(blob_count(&manifest(0)).is_err());
        assert!(blob_count(&manifest(most + 1)).is_err());
    }
}

//! The main loop: Postgres holds every
//! request, and each iteration derives from L1 what is still missing.
//!
//! 1. Index new L1 events (Batches, publications, checkpoints).
//! 2. Read the Accepted cursor; cancel requests it has settled.
//! 3. Plan the frontier: contiguous registered Batches from the cursor whose
//!    blob positions are all published, within the settlement's limits on
//!    the Batches and consensus heights of one settlement.
//! 4. Ask for a DA proof and a signature proof per frontier Batch, and range
//!    proofs over its heights.
//! 5. When enough leading Batches are proven, ask for an aggregation proof.
//! 6. Start queued requests while proving slots are free.
//! 7. Submit a finished aggregation with `acceptRange`.
use crate::{
    blobs::Beacon,
    config::Config,
    contracts::{
        IDevelopmentProofFixtures, IL1Settlement, IShrinkVerifier, Programs, ProofConfig,
        StateAnchor, check_proof_config, check_submission, settlement_claim,
    },
    db::{
        Batch, Commitments, Db, LOCK_TIMEOUT_SECS, LockLost, Request, RequestMode, RequestStatus,
        RequestType,
    },
    inputs::{
        self, BatchInfo, BatchProofs, ChildKeys, Proven, Settlement, SignedRecordUnavailable,
    },
    l1::{Indexer, published},
    metis_rpc::{MetisRpc, ReplayConfig},
    proving::{
        AggregationMode, Backend, Elfs, Prover, ShrinkPacket, Spool, Sub, onchain_proof,
        output_digest,
    },
};
use alloy::{
    network::EthereumWallet,
    providers::{DynProvider, Provider, ProviderBuilder},
    signers::local::PrivateKeySigner,
};
use alloy_primitives::{Address, B256, Bytes, keccak256};
use alloy_sol_types::SolValue;
use anyhow::{Context, Result, bail, ensure};
use metis_aggregation::aggregate;
use metis_range::{RollupConfig, Schedule};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;
use tracing::{error, info, warn};
use zkm_sdk::ZKMStdin;

/// How long a sent `acceptRange` is waited for before it is sent again.
const SENT_TIMEOUT: Duration = Duration::from_secs(600);

/// A task that stops with its owner.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `METIS_BLOCK_ID`, right-padded: the BlockID domain Metis derives BlockIDs
/// under (`genesis/profile.json` `BlockIDDomain`, `normal::Header::head`),
/// which the signature program pins.
pub const BLOCK_ID_DOMAIN: B256 = B256::new(metis_signature::BLOCK_ID_DOMAIN);

/// Everything a proving task needs; shared by all tasks.
struct Shared {
    config: Config,
    db: Db,
    rpc: MetisRpc,
    beacon: Beacon,
    replay_config: ReplayConfig,
    rollup: RollupConfig,
    settlement: Settlement,
    prover: Arc<Prover>,
    l1: DynProvider,
    settlement_address: Address,
    registry: Address,
    commitments: Commitments,
    /// `L1Settlement.MAX_SETTLED_HEIGHTS()`: most consensus heights one
    /// settlement advances.
    max_heights: u64,
}

pub struct Service {
    ctx: Arc<Shared>,
    indexer: Indexer,
    sender: DynProvider,
    pinner: Option<DynProvider>,
    commitments: Commitments,
    tasks: HashMap<i64, JoinHandle<Result<()>>>,
    /// Failures of ended tasks the database has not taken yet.
    unrecorded: Vec<(i64, anyhow::Error)>,
    /// The address `acceptRange` is sent from.
    sender_address: Address,
    /// The `acceptRange` sent and not yet seen mined.
    sent: Option<Sent>,
    /// Shrink mode: the `prepare` sent and not yet seen mined, the first of
    /// the two transactions of a proof.
    preparing: Option<Sent>,
    /// The aggregation request whose settlement is being refused.
    refused: Option<Refused>,
    /// The Batch last reported as advancing more heights than one settlement
    /// may, so that it is reported once and not in every loop.
    oversized: Option<B256>,
}

/// An `acceptRange`, or the `prepare` before it, sent and not yet seen mined.
struct Sent {
    /// The aggregation request it settles.
    request: i64,
    /// Its transactions: the first, and each that replaced it under the same
    /// nonce. At most one of them is mined.
    transactions: Vec<B256>,
    nonce: u64,
    max_fee: u128,
    priority_fee: u128,
    /// When the last of them was sent.
    at: Instant,
}

/// How long a proof's settlement must be refused, in every pass that tries
/// it, before the proof is given up. A refusal can pass: the anchor moves
/// between the read of it and the simulation, nodes behind one address are
/// at different heights, a block is replaced. None of that outlasts the two
/// epochs L1 takes to finalize, and a proof takes hours to make again.
const REFUSED_FOR: Duration = Duration::from_secs(15 * 60);

/// How often a settlement that stays refused is reported.
const REFUSAL_REPORTED_EVERY: Duration = Duration::from_secs(60);

/// A settlement refused in every pass that tried it since `since`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refused {
    /// The aggregation request.
    request: i64,
    since: Instant,
    /// When it was last reported.
    reported: Instant,
}

impl Refused {
    /// The refusal of `request` at `now`, after `last`: it goes on from
    /// `last` when that is of the same request, and starts otherwise.
    fn at(last: Option<Self>, request: i64, now: Instant) -> Self {
        match last {
            Some(last) if last.request == request => last,
            _ => Self {
                request,
                since: now,
                reported: now,
            },
        }
    }

    /// Whether the proof is given up at `now`.
    fn given_up(&self, now: Instant) -> bool {
        now.duration_since(self.since) >= REFUSED_FOR
    }
}

/// Whether the node ran the call and it reverted. A node that was not
/// reached, or that did not run the call, says nothing about the proof.
fn reverted(e: &alloy::contract::Error) -> bool {
    let alloy::contract::Error::TransportError(e) = e else {
        return false;
    };

    // Nodes word a revert differently; one that names none in its message
    // still returns the revert's data, a string of hex.
    e.as_error_resp().is_some_and(|answer| {
        answer.message.contains("revert")
            || answer
                .data
                .as_ref()
                .is_some_and(|data| serde_json::from_str::<Bytes>(data.get()).is_ok())
    })
}

/// The fee a transaction must offer to replace one that offered `fee`: an
/// eighth more, above the tenth nodes ask for, and at least `estimate`.
fn replacement_fee(fee: u128, estimate: u128) -> u128 {
    (fee + fee / 8 + 1).max(estimate)
}

/// The keys and configuration hash requests are made under.
pub fn commitments(prover: &Prover, rollup: &RollupConfig) -> Commitments {
    Commitments {
        da_vkey: metis_aggregation::vkey_commitment(&prover.da.vkey_words()),
        signature_vkey: metis_aggregation::vkey_commitment(&prover.signature.vkey_words()),
        range_vkey: metis_aggregation::vkey_commitment(&prover.range.vkey_words()),
        aggregation_vkey: prover.aggregation.vkey_bytes32(),
        rollup_config_hash: rollup.hash(),
    }
}

impl From<&Commitments> for Programs {
    fn from(c: &Commitments) -> Self {
        Self {
            aggregation_vkey: c.aggregation_vkey,
            range_vkey: c.range_vkey,
            da_vkey: c.da_vkey,
            signature_vkey: c.signature_vkey,
            rollup_config_hash: c.rollup_config_hash,
        }
    }
}

/// The verifier `acceptRange` calls now: the Ziren verifier, or in mock mode
/// Metis's development fixtures. It is a value of the proof configuration,
/// which the upgrade path can replace under a running service, so it is read
/// when it is used and not kept.
async fn range_verifier(ctx: &Shared) -> Result<Address> {
    let verifier = IL1Settlement::new(ctx.settlement_address, &ctx.l1)
        .rangeVerifier()
        .call()
        .await?;
    ensure!(
        verifier != Address::ZERO,
        "the settlement's proof configuration is withdrawn: it names no verifier"
    );
    Ok(verifier)
}

/// The settlement's proof configuration, zero values while it is withdrawn.
pub async fn stored_proof_config(l1: &DynProvider, settlement: Address) -> Result<ProofConfig> {
    IL1Settlement::new(settlement, l1)
        .proofConfig()
        .call()
        .await
        .with_context(|| format!("reading the proof configuration of settlement {settlement}"))
}

/// Whether a settlement from the anchor at consensus height `anchor` to a
/// Batch ending at `end` advances at most `max` heights, as `acceptRange`
/// requires.
pub fn within_heights(anchor: u64, end: u64, max: u64) -> bool {
    end.saturating_sub(anchor) <= max
}

impl Service {
    pub async fn new(config: Config) -> Result<Self> {
        let network = crate::proving::Network {
            endpoint: config.network_endpoint.clone(),
            token_file: config.network_token_file.clone(),
            timeout: config
                .network_proof_timeout_secs
                .map(std::time::Duration::from_secs),
        };

        // Before any connection: a network backend that cannot start.
        if config.backend == Backend::Network {
            network.check(config.aggregation_mode)?;
        }
        if config.backend == Backend::Spool {
            anyhow::ensure!(
                config.spool_dir.is_some(),
                "the spool backend needs SPOOL_DIR"
            );
        }

        let l1 = ProviderBuilder::new()
            .connect(&config.l1_rpc)
            .await?
            .erased();
        let chain_id = l1.get_chain_id().await?;
        let contract = IL1Settlement::new(config.settlement_address, &l1);
        let registry = contract.historyRegistry().call().await?;
        let verifier = contract.rangeVerifier().call().await?;
        let outbox_domain = contract.outboxDomain().call().await?;
        let successor = contract.successorOutboxDomain().call().await?;
        let activation = contract.outboxActivationE().call().await?;
        let settlement = Settlement {
            network: contract.network().call().await?,
            instance: contract.settlementInstance().call().await?,
            profile: contract.settlementProfile().call().await?,
            execution_genesis: config.execution_genesis,
            outbox: (outbox_domain != B256::ZERO).then_some(Schedule {
                initial: outbox_domain,
                successor: (activation != 0).then_some((activation, successor)),
            }),
        };

        // What `acceptRange` accepts in one settlement. A claim of more is
        // rejected, so the frontier is planned within both.
        let settled_batches = contract.MAX_SETTLED_BATCHES().call().await?;
        let settled_heights = contract.MAX_SETTLED_HEIGHTS().call().await?;
        ensure!(
            config.max_settlement_batches >= 1,
            "MAX_SETTLEMENT_BATCHES must be at least 1"
        );
        ensure!(
            alloy_primitives::U256::from(config.max_settlement_batches) <= settled_batches,
            "MAX_SETTLEMENT_BATCHES {} is more than the settlement accepts in one settlement ({settled_batches})",
            config.max_settlement_batches
        );
        let max_batches = config.max_settlement_batches;

        ensure!(
            config.max_settlement_heights >= 1,
            "MAX_SETTLEMENT_HEIGHTS must be at least 1"
        );
        ensure!(
            config.max_settlement_heights <= settled_heights,
            "MAX_SETTLEMENT_HEIGHTS {} is more than the settlement accepts in one settlement ({settled_heights})",
            config.max_settlement_heights
        );
        let max_heights = config.max_settlement_heights;

        let rpc = MetisRpc::new(&config.metis_rpc);
        let replay_config = rpc.replay_config().await?;
        let rollup = inputs::rollup_config(
            &replay_config.manifest,
            &replay_config.authority,
            settlement.execution_genesis,
            settlement.outbox,
        )?;
        ensure!(
            rollup.instance == settlement.network,
            "Metis node serves another network than the settlement"
        );
        let beacon = Beacon::connect(&config.l1_beacon_rpc).await?;

        // A spool's requests are named after the settlement, as the lock is:
        // the service that holds the lock is the only asker of that name.
        let spool = match (config.backend, &config.spool_dir) {
            (Backend::Spool, Some(dir)) => Some(Spool::open(
                dir,
                &format!("{chain_id}-{:x}", config.settlement_address),
            )?),
            _ => None,
        };
        let prover = {
            let c = config.clone();
            tokio::task::spawn_blocking(move || {
                Prover::new(
                    c.backend,
                    c.aggregation_mode,
                    &network,
                    spool,
                    c.shrink_export_dir.as_deref(),
                    Elfs {
                        da: &c.da_elf,
                        signature: &c.signature_elf,
                        range: &c.range_elf,
                        aggregation: &c.aggregation_elf,
                    },
                )
            })
            .await??
        };
        let commitments = commitments(&prover, &rollup);
        info!(
            da_vkey = %commitments.da_vkey,
            signature_vkey = %commitments.signature_vkey,
            range_vkey = %commitments.range_vkey,
            aggregation_vkey = %commitments.aggregation_vkey,
            rollup_config_hash = %commitments.rollup_config_hash,
            range_verifier = %verifier,
            max_batches,
            max_heights,
            "programs set up"
        );

        // L1Settlement verifies a proof of its configuration's aggregation
        // key over that configuration's rollup config hash and three child
        // key commitments, so a proof under any other would be rejected. Mock
        // mode makes no proof: its settlement's verifier is the development
        // fixtures contract, which accepts pinned pairs whatever the
        // configuration holds, as long as one is set.
        let stored = stored_proof_config(&l1, config.settlement_address).await?;
        check_proof_config(
            &(&commitments).into(),
            &stored,
            config.backend != Backend::Mock,
        )?;

        let mode = if config.backend == Backend::Mock {
            RequestMode::Mock
        } else {
            RequestMode::Real
        };
        let db = Db::connect(
            &config.database_url,
            chain_id,
            config.settlement_address,
            mode,
        )
        .await?;
        db.lock().await?;
        let cancelled = db.cancel_interrupted().await?;
        if cancelled > 0 {
            warn!(
                cancelled,
                "requests interrupted by the last shutdown; they will be asked again"
            );
        }

        // What that shutdown left in the spool goes with them, under the lock.
        if let Some(spool) = &prover.spool {
            let withdrawn = spool.withdraw_all()?;
            if withdrawn > 0 {
                warn!(withdrawn, "spooled requests of the last shutdown withdrawn");
            }
        }

        let signer = |key: &str| -> Result<EthereumWallet> {
            Ok(EthereumWallet::from(key.parse::<PrivateKeySigner>()?))
        };
        let sender_key: PrivateKeySigner = config.prover_private_key.parse()?;
        let sender_address = sender_key.address();
        let sender = ProviderBuilder::new()
            .wallet(EthereumWallet::from(sender_key))
            .connect(&config.l1_rpc)
            .await?
            .erased();
        let pinner = match (&config.pin_private_key, config.backend) {
            (Some(key), Backend::Mock) => Some(
                ProviderBuilder::new()
                    .wallet(signer(key)?)
                    .connect(&config.l1_rpc)
                    .await?
                    .erased(),
            ),
            (None, Backend::Mock) => {
                bail!("mock mode needs PIN_PRIVATE_KEY for the development verifier")
            }
            _ => None,
        };

        Ok(Self {
            indexer: Indexer {
                provider: l1.clone(),
                settlement: config.settlement_address,
                registry,
                start_block: config.l1_start_block,
                tag: config.l1_block_tag,
            },
            ctx: Arc::new(Shared {
                settlement_address: config.settlement_address,
                registry,
                commitments,
                max_heights,
                config,
                db,
                rpc,
                beacon,
                replay_config,
                rollup,
                settlement,
                prover: Arc::new(prover),
                l1,
            }),
            sender,
            pinner,
            commitments,
            tasks: HashMap::new(),
            unrecorded: Vec::new(),
            sender_address,
            sent: None,
            preparing: None,
            refused: None,
            oversized: None,
        })
    }

    /// Runs until another service takes the lock ([`LockLost`]). Any other
    /// failure of an iteration is logged and the next one is tried.
    pub async fn run(&mut self) -> Result<()> {
        // The lock is kept by its own task: a pass of the loop can take
        // longer than the lock's timeout, and must not lose the lock for it.
        // A lock that is lost stops the task, and the next pass the service.
        let ctx = self.ctx.clone();
        let _keep_lock = AbortOnDrop(tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(LOCK_TIMEOUT_SECS / 3));
            loop {
                every.tick().await;
                match ctx.db.refresh_lock().await {
                    Err(e) if e.is::<LockLost>() => return,
                    Err(e) => warn!("the lock was not refreshed: {e:#}"),
                    Ok(()) => {}
                }
            }
        }));
        loop {
            if let Err(e) = self.iteration().await {
                if e.is::<LockLost>() {
                    return Err(e);
                }
                error!("loop iteration failed: {e:#}");
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
            tokio::time::sleep(Duration::from_secs(self.ctx.config.loop_interval)).await;
        }
    }

    /// Give the lock up, for a service that stops when told to.
    pub async fn release_lock(&self) -> Result<()> {
        self.ctx.db.unlock().await
    }

    async fn iteration(&mut self) -> Result<()> {
        let ctx = self.ctx.clone();

        // First, so that a failing step below does not let the lock lapse.
        ctx.db.refresh_lock().await?;
        let l1_head = self.indexer.sync(&ctx.db).await?;
        let contract = IL1Settlement::new(ctx.settlement_address, &ctx.l1);
        let anchor = contract.currentAnchor().call().await?;
        let accepted = anchor.consensusHeight;
        let cancelled = ctx.db.cancel_settled(accepted).await?;
        if cancelled > 0 {
            info!(cancelled, accepted, "requests settled elsewhere cancelled");
        }
        self.restore_unsettled(accepted).await?;
        self.reap().await?;

        let frontier = self.frontier(&anchor).await?;
        info!(l1_head, accepted, frontier = frontier.len(), "loop");
        self.ask_batch_proofs(&frontier).await?;
        self.ask_aggregation(&anchor, &frontier).await?;
        self.start_queued().await?;
        self.relay(&anchor).await?;
        ctx.db.refresh_lock().await?;
        Ok(())
    }

    /// A settlement that was mined can leave the chain with its block. Its
    /// transaction then goes back to the nodes' pools and is mined again,
    /// or it is dropped: the cursor is back before the settlement, and
    /// nothing would send the proof again or ask for another. A settlement
    /// above the cursor whose transaction no node knows is made ready to
    /// send again. One the node still knows, pending or in a block this
    /// node's cursor is behind, is left alone.
    async fn restore_unsettled(&self, accepted: u64) -> Result<()> {
        let ctx = &self.ctx;
        for (id, tx) in ctx.db.relayed_above(accepted).await? {
            if ctx.l1.get_transaction_by_hash(tx).await?.is_none() {
                warn!(id, %tx, accepted, "settlement left the chain and its transaction is gone; sending the proof again");
                ctx.db.unrelay(id).await?;
            }
        }
        Ok(())
    }

    /// Contiguous registered Batches from the Accepted cursor whose blob
    /// positions are all published: `publishedBitmap[batchID]` is
    /// `(1 << blobs) - 1` in the L1 block scanned up to. The settlement does
    /// not check this itself, only that a Batch is registered: the proof
    /// does, so a Batch enters the frontier only once it holds.
    ///
    /// At most `MAX_SETTLEMENT_BATCHES` Batches that together advance at
    /// most `MAX_SETTLEMENT_HEIGHTS` consensus heights from the anchor, the limits of
    /// one `acceptRange`.
    ///
    /// Several Batches can be registered at one height on one parent. One
    /// that was refused `MAX_ATTEMPTS` times because of what it published
    /// ([`BatchRejected`]) is passed over for the next of them, so that
    /// another publication of the same heights can be settled. A failure of
    /// any other cause does not pass a Batch over.
    async fn frontier(&mut self, anchor: &StateAnchor) -> Result<Vec<Batch>> {
        let mut out = Vec::new();
        let mut start = anchor.consensusHeight + 1;
        let mut parent = anchor.consensusBlockID;
        while out.len() < self.ctx.config.max_settlement_batches {
            let mut next = None;
            for b in self.ctx.db.batches_at(start, parent).await? {
                let id = B256::from_slice(&b.batch_id);
                if self.ctx.db.batch_rejections(id, &self.commitments).await?
                    >= self.ctx.config.max_attempts
                {
                    warn!(batch = %id, start, "the Batch was rejected too often; passing it over");
                    continue;
                }
                let pubs = self.ctx.db.publications(id).await?;
                match published(b.blob_count as u32, &pubs) {
                    Ok(Some(_)) => {
                        next = Some(b);
                        break;
                    }
                    Ok(None) => {}
                    Err(e) => warn!(batch = %id, "publications unusable: {e:#}"),
                }
            }
            let Some(b) = next else { break };
            if !within_heights(
                anchor.consensusHeight,
                b.end_height as u64,
                self.ctx.max_heights,
            ) {
                let id = B256::from_slice(&b.batch_id);
                if out.is_empty() && self.oversized != Some(id) {
                    self.oversized = Some(id);
                    warn!(
                        batch = %id,
                        start,
                        end = b.end_height,
                        max_heights = self.ctx.max_heights,
                        "the next Batch alone advances more heights than one settlement may; it cannot be settled"
                    );
                }
                break;
            }
            start = b.end_height as u64 + 1;
            parent = B256::from_slice(&b.last_block_id);
            out.push(b);
        }

        Ok(out)
    }

    fn range_splits(&self, b: &Batch) -> Vec<(u64, u64)> {
        range_splits(
            b.start_height as u64,
            b.end_height as u64,
            self.ctx.config.range_proof_heights,
        )
    }

    async fn ask(
        &self,
        t: RequestType,
        start: u64,
        end: u64,
        batches: &[B256],
        checkpoint: Option<B256>,
    ) -> Result<()> {
        let db = &self.ctx.db;
        let failed = db
            .failures(t, start, end, batches, checkpoint, &self.commitments)
            .await?;
        if failed >= self.ctx.config.max_attempts {
            warn!(?t, start, end, "request failed too often; not retrying");
            return Ok(());
        }

        db.insert_request(t, start, end, batches, checkpoint, &self.commitments)
            .await?;
        info!(?t, start, end, "request added");
        Ok(())
    }

    async fn ask_batch_proofs(&self, frontier: &[Batch]) -> Result<()> {
        let Some(first) = frontier.first() else {
            return Ok(());
        };
        let after = first.start_height as u64 - 1;
        let db = &self.ctx.db;
        let live = |t| db.live_requests(t, after, &self.commitments);
        let da = live(RequestType::Da).await?;
        let signature = live(RequestType::Signature).await?;
        let range_requests = live(RequestType::Range).await?;
        for b in frontier {
            let id = B256::from_slice(&b.batch_id);
            let ids = [id];
            let (start, end) = (b.start_height as u64, b.end_height as u64);
            // One DA proof and one signature proof per Batch.
            for (t, have) in [(RequestType::Da, &da), (RequestType::Signature, &signature)] {
                if !have.iter().any(|r| r.batch_ids() == ids) {
                    self.ask(t, start, end, &ids, None).await?;
                }
            }
            for (s, e) in self.range_splits(b) {
                let have = range_requests.iter().any(|r| {
                    r.batch_ids() == ids && r.start_height as u64 == s && r.end_height as u64 == e
                });
                if !have {
                    self.ask(RequestType::Range, s, e, &ids, None).await?;
                }
            }
        }

        Ok(())
    }

    /// The leading frontier Batches whose DA, signature and range proofs are
    /// complete, each with the source protocol profile its DA proof commits,
    /// and when the proofs of the first of them were complete.
    async fn proven_prefix(
        &self,
        frontier: &[Batch],
    ) -> Result<(Vec<(Batch, B256)>, Option<chrono::NaiveDateTime>)> {
        let Some(first) = frontier.first() else {
            return Ok((vec![], None));
        };
        let after = first.start_height as u64 - 1;
        let db = &self.ctx.db;
        let done = |r: &Request| r.status == RequestStatus::Complete;
        let live = |t| db.live_requests(t, after, &self.commitments);
        let da = live(RequestType::Da).await?;
        let signature = live(RequestType::Signature).await?;
        let range_requests = live(RequestType::Range).await?;
        let mut out = Vec::new();
        let mut oldest = None;
        for b in frontier {
            let ids = [B256::from_slice(&b.batch_id)];
            let Some(d) = da.iter().find(|r| r.batch_ids() == ids && done(r)) else {
                break;
            };
            let Some(s) = signature.iter().find(|r| r.batch_ids() == ids && done(r)) else {
                break;
            };
            let Some(ranges) = range_proofs(&range_requests, ids[0], &self.range_splits(b)) else {
                break;
            };
            let complete_at = ranges
                .iter()
                .map(|r| r.updated_at)
                .chain([d.updated_at, s.updated_at])
                .max()
                .expect("non-empty");
            let values = metis_da::DaPublicValues::decode(
                d.public_values
                    .as_deref()
                    .context("DA proof without public values")?,
            )?;
            oldest = oldest.or(Some(complete_at));
            out.push((b.clone(), values.sourceProtocolProfile));
        }

        Ok((out, oldest))
    }

    async fn ask_aggregation(&self, anchor: &StateAnchor, frontier: &[Batch]) -> Result<()> {
        let start = anchor.consensusHeight + 1;
        let db = &self.ctx.db;
        let live = db
            .live_requests(RequestType::Aggregation, start - 1, &self.commitments)
            .await?;
        if live.iter().any(|r| r.start_height as u64 == start) {
            return Ok(());
        }
        let (proven, oldest) = self.proven_prefix(frontier).await?;
        let now = db.now().await?;

        // One settlement holds Batches of one source protocol profile only;
        // the aggregation guest rejects any other. The Manifest does not
        // name the profile: it is the one a Batch's DA proof commits.
        let profiles: Vec<B256> = proven.iter().map(|(_, profile)| *profile).collect();
        let group = &proven[..same_source_prefix(&profiles)];
        if group.is_empty() {
            return Ok(());
        }

        // A group that ends at a source profile change cannot grow.
        let closed = group.len() < proven.len();
        let waited = oldest
            .map(|t| (now - t).num_seconds().max(0) as u64)
            .unwrap_or_default();
        if !closed
            && group.len() < self.ctx.config.min_settlement_batches
            && waited < self.ctx.config.max_settlement_delay
        {
            return Ok(());
        }
        let ids: Vec<B256> = group
            .iter()
            .map(|(b, _)| B256::from_slice(&b.batch_id))
            .collect();
        let registry = self.indexer.registry;
        let checkpoint = match self.ctx.config.history_checkpoint_id {
            Some(id) => match db.checkpoint(registry, id).await? {
                Some(c) => c,
                None => {
                    warn!(%id, "HISTORY_CHECKPOINT_ID is not registered yet; waiting");
                    return Ok(());
                }
            },
            None => match db.latest_checkpoint(registry).await? {
                Some(c) => c,
                None => {
                    warn!("no history checkpoint registered yet; waiting");
                    return Ok(());
                }
            },
        };

        // The checkpoint must not be older than any L1 source the range
        // proofs used: the facts are authenticated below its block.
        let range_requests = db
            .live_requests(RequestType::Range, start - 1, &self.commitments)
            .await?;
        let mut newest = None;
        for r in range_requests.iter().filter(|r| {
            r.status == RequestStatus::Complete && r.batch_ids().iter().all(|id| ids.contains(id))
        }) {
            let facts = request_facts(r)?;
            newest = newest.max(crate::history::newest_slot(
                facts.iter().map(Vec::as_slice),
            )?);
        }

        if newest.is_some_and(|slot| slot > checkpoint.slot) {
            warn!(
                checkpoint = %checkpoint.id,
                slot = checkpoint.slot,
                newest,
                "history checkpoint is older than the newest L1 source; waiting for a later one"
            );
            return Ok(());
        }

        // Nor older than the publication that set the last bit of a Batch's
        // bitmap: the proof reads the bitmaps in the state the checkpoint
        // proves. From Gloas on that is the block below the checkpoint's.
        let gloas = metis_range::gloas_slot(&self.ctx.rollup.authority);
        let mut completed = None;
        for (b, _) in group {
            let pubs = db.publications(B256::from_slice(&b.batch_id)).await?;
            let Some(done) = published(b.blob_count as u32, &pubs)? else {
                warn!(batch = %B256::from_slice(&b.batch_id), "the Batch is no longer published in full; waiting");
                return Ok(());
            };
            let time = pubs[done.completed_by].l1_block_time as u64;
            completed = completed.max(Some(self.ctx.beacon.slot_at(time)));
        }

        if completed.is_some_and(|slot| !state_includes(checkpoint.slot, slot, gloas)) {
            warn!(
                checkpoint = %checkpoint.id,
                slot = checkpoint.slot,
                completed,
                "history checkpoint is older than the last publication; waiting for a later one"
            );
            return Ok(());
        }

        let end = group.last().expect("non-empty").0.end_height as u64;
        self.ask(
            RequestType::Aggregation,
            start,
            end,
            &ids,
            Some(checkpoint.id),
        )
        .await
    }

    /// Collect finished tasks; a task error fails its request.
    async fn reap(&mut self) -> Result<()> {
        let finished: Vec<i64> = self
            .tasks
            .iter()
            .filter(|(_, h)| h.is_finished())
            .map(|(id, _)| *id)
            .collect();
        for id in finished {
            let handle = self.tasks.remove(&id).expect("listed");
            let outcome = match handle.await {
                Ok(r) => r,
                Err(e) => Err(anyhow::anyhow!("task panicked: {e}")),
            };
            if let Err(e) = outcome {
                error!(id, "request failed: {e:#}");
                self.unrecorded.push((id, e));
            }
        }

        // A failure stays here until the database has it: lost, its request
        // would stay in progress and never be asked again.
        while let Some((id, e)) = self.unrecorded.last() {
            let (id, text) = (*id, format!("{e:#}"));
            if e.is::<BatchRejected>() {
                self.ctx.db.reject(id, &text).await?;
            } else if e.is::<InputUnavailable>() {
                self.ctx.db.fail_input(id, &text).await?;
            } else {
                self.ctx.db.fail(id, &text).await?;
            }
            self.unrecorded.pop();
        }

        Ok(())
    }

    async fn start_queued(&mut self) -> Result<()> {
        while (self.ctx.db.in_progress().await? as usize) < self.ctx.config.max_concurrent_proofs {
            let Some(request) = self.ctx.db.next_unrequested(&self.commitments).await? else {
                break;
            };
            if !self
                .ctx
                .db
                .transition(
                    request.id,
                    RequestStatus::Unrequested,
                    RequestStatus::WitnessGeneration,
                )
                .await?
            {
                continue;
            }
            info!(id = request.id, ?request.req_type, request.start_height, request.end_height, "proving");
            let ctx = self.ctx.clone();
            let id = request.id;
            self.tasks
                .insert(id, tokio::spawn(async move { prove(ctx, request).await }));
        }

        Ok(())
    }

    /// The selector a shrink proof is sent behind: the first four bytes of
    /// `VERIFIER_HASH()` of the shrink verifier, which is built for a Ziren
    /// version: the settlement names the aggregation program in each call.
    /// Read when a proof is sent, since the verifier can be deployed after
    /// the first proof is made. None in other modes.
    async fn shrink_selector(&self) -> Result<Option<[u8; 4]>> {
        let ctx = &self.ctx;
        if ctx.config.aggregation_mode != AggregationMode::Shrink {
            return Ok(None);
        }
        let address = self.shrink_verifier().await?;
        let verifier = IShrinkVerifier::new(address, &ctx.l1);
        let hint =
            "no shrink verifier answers there: set SHRINK_VERIFIER when rangeVerifier is a gateway";
        let hash = verifier
            .VERIFIER_HASH()
            .call()
            .await
            .with_context(|| format!("VERIFIER_HASH() of {address}: {hint}"))?;
        Ok(Some(hash[..4].try_into().expect("four bytes")))
    }

    /// The shrink verifier: `SHRINK_VERIFIER`, or the settlement's verifier.
    async fn shrink_verifier(&self) -> Result<Address> {
        match self.ctx.config.shrink_verifier {
            Some(address) => Ok(address),
            None => range_verifier(&self.ctx).await,
        }
    }

    /// The nonce and fees of a transaction sent now, and the transactions it
    /// replaces. They are set once and kept: a transaction that is not mined
    /// in time is replaced under its own nonce, at higher fees, so that two
    /// of one purpose are never both mined.
    async fn nonce_and_fees(
        &self,
        earlier: Option<Sent>,
        what: &str,
    ) -> Result<(u64, u128, u128, Vec<B256>)> {
        let estimate = self.sender.estimate_eip1559_fees().await?;
        Ok(match earlier {
            Some(sent) => {
                warn!(
                    id = sent.request,
                    nonce = sent.nonce,
                    "{what} was not mined; replacing it at higher fees"
                );
                (
                    sent.nonce,
                    replacement_fee(sent.max_fee, estimate.max_fee_per_gas),
                    replacement_fee(sent.priority_fee, estimate.max_priority_fee_per_gas),
                    sent.transactions,
                )
            }
            None => (
                self.sender
                    .get_transaction_count(self.sender_address)
                    .pending()
                    .await?,
                estimate.max_fee_per_gas,
                estimate.max_priority_fee_per_gas,
                Vec::new(),
            ),
        })
    }

    /// The node refused to settle `request` with its proof: `why`. A proof
    /// that stays refused for [`REFUSED_FOR`] is failed, which counts as an
    /// attempt, so that the Batches are proven again and not offered forever;
    /// after `MAX_ATTEMPTS` they are not asked for again.
    async fn refuse(&mut self, request: i64, why: String) -> Result<()> {
        let now = Instant::now();
        let started = self.refused.is_none_or(|last| last.request != request);
        let mut refused = Refused::at(self.refused, request, now);

        if refused.given_up(now) {
            error!(
                id = request,
                "settlement refused for {:?}; the proof is given up: {why}",
                now.duration_since(refused.since)
            );
            self.refused = None;
            return self.ctx.db.fail(request, &why).await;
        }

        if started || now.duration_since(refused.reported) >= REFUSAL_REPORTED_EVERY {
            warn!(id = request, "settlement refused: {why}");
            refused.reported = now;
        }

        self.refused = Some(refused);
        Ok(())
    }

    /// Shrink mode: whether the verifier holds, for this sender, what the
    /// first packet of the stored proof leaves, so that `acceptRange` can
    /// pass on the second. One transaction of a public node does not hold
    /// the proof, so the first packet goes to `prepare` of the verifier,
    /// which is sent here and waited for, one look per loop.
    ///
    /// A `prepare` that is mined and leaves another result is not sent
    /// again, at most of a block's gas each time: the proof is failed.
    async fn prepared(&mut self, request: i64, stored: &[u8], values: &[u8]) -> Result<bool> {
        let ctx = self.ctx.clone();
        let packet: ShrinkPacket = bincode::deserialize(stored)?;
        let key = self.commitments.aggregation_vkey;
        let expected = packet.prepared(key, values);
        let verifier = IShrinkVerifier::new(self.shrink_verifier().await?, &self.sender);
        if verifier.prepared(self.sender_address).call().await? == expected {
            self.preparing = None;
            return Ok(true);
        }

        // Read before the receipts, so that a nonce seen used here is the
        // nonce of a transaction whose receipt is there to find.
        let count = || self.sender.get_transaction_count(self.sender_address);
        let mined = count().await?;

        match &self.preparing {
            Some(sent) => {
                for &tx in &sent.transactions {
                    let Some(receipt) = ctx.l1.get_transaction_receipt(tx).await? else {
                        continue;
                    };
                    let sent_for = sent.request;
                    if !receipt.status() {
                        self.preparing = None;
                        bail!("prepare reverted: {tx}");
                    }

                    // What it left, in its own block, named by hash: a node
                    // that lags behind the receipt would answer with what
                    // was there before, and after a reorganization the
                    // block of that number is another one. A node that no
                    // longer has the block fails the call, and the next
                    // pass looks again.
                    let block = receipt.block_hash.context("receipt without block")?;
                    let kept = verifier
                        .prepared(self.sender_address)
                        .block(block.into())
                        .call()
                        .await?;

                    self.preparing = None;
                    // A `prepare` of an earlier request leaves that one's.
                    if sent_for == request && kept != expected {
                        let why = format!(
                            "prepare {tx} left {kept} with the verifier, not {expected}: \
                             another verifier build, or another user of the sender's key"
                        );
                        error!(id = request, "{why}; the proof is given up");
                        ctx.db.fail(request, &why).await?;
                    }
                    return Ok(false);
                }

                if mined > sent.nonce {
                    // Another transaction took the nonce: none of these is
                    // mined any more.
                    self.preparing = None;
                } else if sent.at.elapsed() < SENT_TIMEOUT {
                    return Ok(false);
                }
            }
            // After a restart a `prepare` may still be on its way. It costs
            // most of a block's gas, so it is not sent twice: the sender's
            // pending transaction is waited for as one sent here, and
            // replaced like it when it is not mined in time.
            None => {
                if count().pending().await? > mined {
                    self.preparing = Some(Sent {
                        request,
                        transactions: Vec::new(),
                        nonce: mined,
                        max_fee: 0,
                        priority_fee: 0,
                        at: Instant::now(),
                    });
                    return Ok(false);
                }
            }
        }

        let call = verifier.prepare(key, Bytes::from(packet.first), output_digest(values));
        if let Err(e) = call.call().await {
            if reverted(&e) {
                self.refuse(request, format!("prepare would revert: {e}"))
                    .await?;
                return Ok(false);
            }
            return Err(e).context("simulate prepare");
        }

        self.refused = None;
        let earlier = self.preparing.take();
        let replaces = earlier.is_some();
        let (nonce, max_fee, priority_fee, mut transactions) =
            self.nonce_and_fees(earlier, "prepare").await?;
        let sent = call
            .nonce(nonce)
            .max_fee_per_gas(max_fee)
            .max_priority_fee_per_gas(priority_fee)
            .send()
            .await
            .context("send prepare");

        // A replacement that was refused leaves the earlier ones waited for.
        if let Ok(pending) = &sent {
            info!(id = request, tx = %pending.tx_hash(), nonce, "prepare sent");
            transactions.push(*pending.tx_hash());
        }

        // A replacement that was refused keeps its nonce and fees, so that
        // the next one offers more.
        if replaces || !transactions.is_empty() {
            self.preparing = Some(Sent {
                request,
                transactions,
                nonce,
                max_fee,
                priority_fee,
                at: Instant::now(),
            });
        }

        sent.map(|_| false)
    }

    /// The proof bytes `acceptRange` takes for `request`, from the proof a
    /// real backend stored. None when they cannot be sent in this pass: a
    /// shrink proof whose first transaction is not mined yet, or a proof of
    /// another mode, which is cancelled.
    async fn stored_proof(&mut self, request: &Request, values: &[u8]) -> Result<Option<Bytes>> {
        let stored = request
            .proof
            .as_deref()
            .context("aggregation without proof")?;
        let selector = self.shrink_selector().await?;
        let mode = self.ctx.config.aggregation_mode;

        match onchain_proof(stored, mode, selector, self.sender_address) {
            // A shrink proof goes in two transactions: these bytes are its
            // second packet, which the verifier takes once it holds what
            // the first leaves.
            Ok(proof) => {
                let ready = mode != AggregationMode::Shrink
                    || self.prepared(request.id, stored, values).await?;
                Ok(ready.then(|| Bytes::from(proof)))
            }
            // Proved before a restart in another mode: this verifier route
            // cannot take it. Without the request the Batches are asked for
            // again, in this mode.
            Err(e) => {
                warn!(
                    id = request.id,
                    "aggregation proof cannot be sent in the configured mode ({e:#}); cancelling"
                );
                self.ctx
                    .db
                    .transition(
                        request.id,
                        RequestStatus::Complete,
                        RequestStatus::Cancelled,
                    )
                    .await?;
                Ok(None)
            }
        }
    }

    /// Submit the finished aggregation that starts at the Accepted cursor.
    async fn relay(&mut self, anchor: &StateAnchor) -> Result<()> {
        let ctx = self.ctx.clone();

        // A settlement already sent is waited for here, one look per loop, so
        // that the loop goes on and keeps the lock meanwhile.
        if let Some(sent) = &self.sent {
            for &tx in &sent.transactions {
                let Some(receipt) = ctx.l1.get_transaction_receipt(tx).await? else {
                    continue;
                };
                let id = sent.request;
                self.sent = None;
                ensure!(receipt.status(), "acceptRange reverted: {tx}");
                ctx.db.relayed(id, tx).await?;
                info!(id, %tx, "settled");
                return Ok(());
            }
            if sent.at.elapsed() < SENT_TIMEOUT {
                return Ok(());
            }
        }

        let start = anchor.consensusHeight + 1;
        let live = ctx
            .db
            .live_requests(RequestType::Aggregation, start - 1, &self.commitments)
            .await?;
        let Some(request) = live
            .into_iter()
            .find(|r| r.start_height as u64 == start && r.status == RequestStatus::Complete)
        else {
            return Ok(());
        };

        let committed = request
            .public_values
            .as_deref()
            .context("aggregation without public values")?;
        let guest = metis_aggregation::SettlementPublicValues::abi_decode(committed)?;

        // The Batches the aggregation covers, in the order it folded their IDs.
        let claim = settlement_claim(&guest, request.batch_ids());
        if StateAnchor::from(guest.parent.clone()) != *anchor {
            warn!(
                id = request.id,
                "aggregation does not start at the current anchor; cancelling"
            );
            ctx.db
                .transition(
                    request.id,
                    RequestStatus::Complete,
                    RequestStatus::Cancelled,
                )
                .await?;
            return Ok(());
        }

        // The bytes the settlement will verify the proof over: its own
        // identity and current anchor, the claim and its proof configuration's
        // values.
        let values = IL1Settlement::new(ctx.settlement_address, &ctx.l1)
            .proofPublicValues(claim.clone())
            .call()
            .await?;
        let proof = match &self.pinner {
            // Mock: there is no proof. The development verifier accepts
            // pinned pairs only, whatever the configuration holds.
            Some(pinner) => {
                if let Err(e) = check_submission(committed, &values, false) {
                    return self.refuse(request.id, format!("{e:#}")).await;
                }

                let proof = Bytes::from(keccak256(&values).to_vec());
                let fixtures = IDevelopmentProofFixtures::new(range_verifier(&ctx).await?, pinner);
                if !fixtures
                    .verify(values.clone(), proof.clone())
                    .call()
                    .await?
                {
                    let receipt = fixtures
                        .pin(values.clone(), proof.clone())
                        .send()
                        .await?
                        .get_receipt()
                        .await?;
                    ensure!(receipt.status(), "pin reverted");
                }
                proof
            }
            // A real proof verifies only over the bytes the guest committed.
            None => {
                if let Err(e) = check_submission(committed, &values, true) {
                    return self.refuse(request.id, format!("{e:#}")).await;
                }
                match self.stored_proof(&request, &values).await? {
                    Some(proof) => proof,
                    None => return Ok(()),
                }
            }
        };

        let contract = IL1Settlement::new(ctx.settlement_address, &self.sender);
        let call = contract.acceptRange(claim, proof);
        if let Err(e) = call.call().await {
            if reverted(&e) {
                return self
                    .refuse(request.id, format!("acceptRange would revert: {e}"))
                    .await;
            }
            return Err(e).context("simulate acceptRange");
        }

        self.refused = None;
        let earlier = self.sent.take();
        let (nonce, max_fee, priority_fee, mut transactions) =
            self.nonce_and_fees(earlier, "acceptRange").await?;
        let sent = call
            .nonce(nonce)
            .max_fee_per_gas(max_fee)
            .max_priority_fee_per_gas(priority_fee)
            .send()
            .await
            .context("send acceptRange");

        // A replacement that was refused leaves the earlier ones waited for.
        if let Ok(pending) = &sent {
            info!(id = request.id, tx = %pending.tx_hash(), nonce, start, end = request.end_height, "acceptRange sent");
            transactions.push(*pending.tx_hash());
        }

        if !transactions.is_empty() {
            self.sent = Some(Sent {
                request: request.id,
                transactions,
                nonce,
                max_fee,
                priority_fee,
                at: Instant::now(),
            });
        }

        sent.map(|_| ())
    }
}

/// Length of the leading run of `profiles` (the source protocol profiles of
/// Batches in height order) equal to the first: the Batches one settlement
/// can hold, by the boundary the aggregation guest enforces.
pub fn same_source_prefix(profiles: &[B256]) -> usize {
    profiles
        .iter()
        .position(|profile| *profile != profiles[0])
        .unwrap_or(profiles.len())
}

/// Whether the L1 state the checkpoint at slot `checkpoint` proves holds what
/// the block of slot `slot` wrote. Before Gloas a checkpoint proves its own
/// block's execution state; from Gloas on, that of the last block executed
/// before it.
pub fn state_includes(checkpoint: u64, slot: u64, gloas_slot: u64) -> bool {
    if checkpoint >= gloas_slot {
        slot < checkpoint
    } else {
        slot <= checkpoint
    }
}

/// The complete range proofs of `batch` over exactly `splits`, in their
/// order, or `None` while one is missing. Proofs of another split of the
/// same Batch, left by an earlier `RANGE_PROOF_HEIGHTS`, are not taken.
fn range_proofs<'a>(
    requests: &'a [Request],
    batch: B256,
    splits: &[(u64, u64)],
) -> Option<Vec<&'a Request>> {
    splits
        .iter()
        .map(|&(start, end)| {
            requests.iter().find(|r| {
                r.status == RequestStatus::Complete
                    && r.batch_ids() == [batch]
                    && r.start_height as u64 == start
                    && r.end_height as u64 == end
            })
        })
        .collect()
}

/// Split heights `start..=end` of a Batch into range proofs of at most `size` heights.
pub fn range_splits(start: u64, end: u64, size: u64) -> Vec<(u64, u64)> {
    let size = size.max(1);
    let mut out = Vec::new();
    let mut s = start;
    while s <= end {
        let e = s.saturating_add(size - 1).min(end);
        out.push((s, e));
        let Some(next) = e.checked_add(1) else { break };
        s = next;
    }
    out
}

/// The encoded History Facts a completed range request stored.
fn request_facts(r: &Request) -> Result<Vec<Vec<u8>>> {
    let facts: Vec<String> = serde_json::from_value(r.facts.clone().unwrap_or_default())?;
    Ok(facts
        .iter()
        .map(alloy_primitives::hex::decode)
        .collect::<Result<Vec<_>, _>>()?)
}

/// Marks an error of building a proof's input: the L1 or Metis node did not
/// serve what the input needs, for example state it has pruned. Such a
/// failure is retried without counting against `MAX_ATTEMPTS`, and the next
/// request may name a later checkpoint.
#[derive(Debug)]
struct InputUnavailable;

impl std::fmt::Display for InputUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("proof input unavailable")
    }
}

impl std::error::Error for InputUnavailable {}

/// Marks a failure that is the Batch's own: what it published on L1 does not
/// pass the check its proof makes. Only two failures are: the Blobs L1 holds
/// for the Batch fail the DA check against its Manifest, and the heights the
/// network signed are not the ones its Manifest names. Both give the same
/// answer when asked again. A failure while proving, a node that did not
/// answer or holds no signed record, and a replay the node's own records
/// fail are not the Batch's and are never marked.
#[derive(Debug)]
struct BatchRejected;

impl std::fmt::Display for BatchRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the Batch is rejected")
    }
}

impl std::error::Error for BatchRejected {}

/// Marks an input that was built and then failed the check its guest makes,
/// run natively before proving. The same input fails it again, so the failure
/// counts against `MAX_ATTEMPTS`; an aggregation is counted under its
/// checkpoint, and a later checkpoint starts over.
#[derive(Debug)]
struct CheckFailed;

impl std::fmt::Display for CheckFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the input fails its guest's check")
    }
}

impl std::error::Error for CheckFailed {}

/// Whether a failure to build an input is retried without being counted.
/// A height the node holds without signatures stays so, a rejected Batch
/// stays rejected and an input its guest refuses stays refused: those
/// failures count, and the request stops being asked after `MAX_ATTEMPTS`.
fn retried_uncounted(e: &anyhow::Error) -> bool {
    !e.is::<SignedRecordUnavailable>() && !e.is::<BatchRejected>() && !e.is::<CheckFailed>()
}

/// Build the input of `request`, prove it and store the result.
async fn prove(ctx: Arc<Shared>, request: Request) -> Result<()> {
    let started = std::time::Instant::now();
    let (stdin, facts, subproofs) = input(&ctx, &request).await.map_err(|e| {
        if retried_uncounted(&e) {
            e.context(InputUnavailable)
        } else {
            e
        }
    })?;
    prove_input(ctx, request, started, stdin, facts, subproofs).await
}

async fn input(ctx: &Shared, request: &Request) -> Result<Input> {
    Ok(match request.req_type {
        RequestType::Da => (da_stdin(ctx, request).await?, None, vec![]),
        RequestType::Signature => (signature_stdin(ctx, request).await?, None, vec![]),
        RequestType::Range => {
            let (stdin, facts) = range_stdin(ctx, request).await?;
            (stdin, Some(facts), vec![])
        }
        RequestType::Aggregation => {
            let (stdin, subproofs) = aggregation_stdin(ctx, request).await?;
            (stdin, None, subproofs)
        }
    })
}

/// A proof's stdin, the facts a range proof stores, and an aggregation's
/// sub-proofs.
type Input = (ZKMStdin, Option<serde_json::Value>, Vec<(Vec<u8>, Sub)>);

async fn prove_input(
    ctx: Arc<Shared>,
    request: Request,
    started: std::time::Instant,
    stdin: ZKMStdin,
    facts: Option<serde_json::Value>,
    subproofs: Vec<(Vec<u8>, Sub)>,
) -> Result<()> {
    ctx.db
        .set_witnessgen_duration(request.id, started.elapsed().as_millis() as u64)
        .await?;
    if !ctx
        .db
        .transition(
            request.id,
            RequestStatus::WitnessGeneration,
            RequestStatus::Prove,
        )
        .await?
    {
        return Ok(()); // cancelled meanwhile
    }
    let prover = ctx.prover.clone();
    let req_type = request.req_type;
    let proved = tokio::task::spawn_blocking(move || match req_type {
        RequestType::Da => prover.prove_compressed(&prover.da, stdin),
        RequestType::Signature => prover.prove_compressed(&prover.signature, stdin),
        RequestType::Range => prover.prove_compressed(&prover.range, stdin),
        RequestType::Aggregation => prover.prove_aggregation(stdin, &subproofs),
    })
    .await??;
    ctx.db
        .complete(
            request.id,
            &proved.public_values,
            facts,
            &proved.proof,
            proved.cycles,
            proved.duration_ms,
        )
        .await?;
    info!(id = request.id, ?req_type, cycles = ?proved.cycles, ms = proved.duration_ms, "proved");
    Ok(())
}

async fn da_stdin(ctx: &Shared, request: &Request) -> Result<ZKMStdin> {
    let id = request.batch_ids()[0];
    let b = ctx.db.batch(id).await?;
    let pubs = ctx.db.publications(id).await?;
    let done =
        published(b.blob_count as u32, &pubs)?.context("the Batch is not published in full")?;
    let blobs = ctx.beacon.batch_blobs(&done.hashes, &pubs).await?;
    let instance = ctx.settlement.instance;
    let input = tokio::task::spawn_blocking(move || {
        // The blobs are now known to be the ones L1 holds for the Batch.
        let input = inputs::da_input(b.manifest, instance, &done.hashes, blobs)?;
        // Admission: the Batch must verify natively before proving. What
        // fails here is on L1 and fails again: the Batch's own failure.
        metis_da::verify(&input)
            .context("Batch rejected by the native DA check")
            .context(BatchRejected)?;
        anyhow::Ok(input)
    })
    .await??;
    Ok(inputs::da_stdin(input))
}

async fn signature_stdin(ctx: &Shared, request: &Request) -> Result<ZKMStdin> {
    let id = request.batch_ids()[0];
    let b = ctx.db.batch(id).await?;
    let manifest = metis_da::Manifest::abi_decode(&b.manifest)?;
    let records = inputs::batch_records(&ctx.rpc, &manifest).await?;
    let input = inputs::signature_input(&manifest, &records)?;

    // Admission: every signature must verify natively, for the journal the
    // Manifest gives.
    let journal = tokio::task::spawn_blocking({
        let input = input.clone();
        move || metis_signature::verify(&input)
    })
    .await?
    .context("signatures rejected by the native check")
    .context(CheckFailed)?;

    // The journal on the left is of the heights the network signed, the one
    // on the right of the Batch's Manifest: the Batch names other heights.
    if journal[..] != input.journal[..] {
        return Err(
            anyhow::anyhow!("signature journal differs from the Batch's").context(BatchRejected),
        );
    }

    let mut stdin = ZKMStdin::new();
    stdin.write(&input);
    Ok(stdin)
}

async fn range_stdin(ctx: &Shared, request: &Request) -> Result<(ZKMStdin, serde_json::Value)> {
    let id = request.batch_ids()[0];
    let b = ctx.db.batch(id).await?;
    let anchor = IL1Settlement::new(ctx.settlement_address, &ctx.l1)
        .currentAnchor()
        .call()
        .await?;
    let batch = BatchInfo {
        id,
        start: b.start_height as u64,
        end: b.end_height as u64,
        parent_block_id: B256::from_slice(&b.parent_block_id),
    };
    let input = inputs::range_input(
        &ctx.rpc,
        &ctx.replay_config,
        &ctx.rollup,
        &ctx.settlement,
        &anchor.into(),
        &batch,
        request.start_height as u64,
        request.end_height as u64,
    )
    .await?;
    let output = tokio::task::spawn_blocking({
        let input = input.clone();
        move || metis_range::replay(&input)
    })
    .await?
    .context("heights rejected by the native replay")
    .context(CheckFailed)?;
    let facts = serde_json::to_value(
        output
            .facts
            .iter()
            .map(alloy_primitives::hex::encode_prefixed)
            .collect::<Vec<_>>(),
    )?;
    let mut stdin = ZKMStdin::new();
    stdin.write(&input);
    Ok((stdin, facts))
}

/// The aggregation input and, in the guest's order, the sub-proofs: every
/// DA proof, then every signature proof, then every range proof.
async fn aggregation_stdin(
    ctx: &Shared,
    request: &Request,
) -> Result<(ZKMStdin, Vec<(Vec<u8>, Sub)>)> {
    let c = &ctx.prover;
    let after = request.start_height as u64 - 1;
    let live = |t| ctx.db.live_requests(t, after, &ctx.commitments);
    let da = live(RequestType::Da).await?;
    let signature = live(RequestType::Signature).await?;
    let range_requests = live(RequestType::Range).await?;
    let complete = |r: &&Request| r.status == RequestStatus::Complete;
    let proven = |r: &Request, what: &str| -> Result<Proven> {
        Ok(Proven {
            public_values: r
                .public_values
                .clone()
                .with_context(|| format!("{what} proof without public values"))?,
            proof: r
                .proof
                .clone()
                .with_context(|| format!("{what} proof missing"))?,
            facts: vec![],
        })
    };
    let checkpoint = B256::from(
        request
            .history_checkpoint_id
            .as_deref()
            .map(<[u8; 32]>::try_from)
            .transpose()?
            .context("aggregation without checkpoint")?,
    );
    let mut batches = Vec::new();
    for id in request.batch_ids() {
        let ids = [id];
        let of = |requests: &[Request], what: &str| -> Result<Proven> {
            let r = requests
                .iter()
                .filter(complete)
                .find(|r| r.batch_ids() == ids)
                .with_context(|| format!("missing {what} proof"))?;
            proven(r, what)
        };
        // The Batch's heights are those of its DA request.
        let batch = da
            .iter()
            .filter(complete)
            .find(|r| r.batch_ids() == ids)
            .context("missing DA proof")?;
        let splits = range_splits(
            batch.start_height as u64,
            batch.end_height as u64,
            ctx.config.range_proof_heights,
        );
        let ranges = range_proofs(&range_requests, id, &splits).context("missing range proof")?;
        batches.push(BatchProofs {
            da: of(&da, "DA")?,
            signature: of(&signature, "signature")?,
            ranges: ranges
                .into_iter()
                .map(|r| {
                    Ok(Proven {
                        facts: request_facts(r)?,
                        ..proven(r, "range")?
                    })
                })
                .collect::<Result<_>>()?,
        });
    }

    let keys = ChildKeys {
        da: c.da.vkey_words(),
        signature: c.signature.vkey_words(),
        range: c.range.vkey_words(),
    };
    let (mut input, subproofs) =
        inputs::aggregation_parts(&keys, ctx.config.settlement_address, batches);

    // The L1 history the facts are authenticated with, under the checkpoint.
    let mut merged: Vec<&[u8]> = input.facts.iter().flatten().map(Vec::as_slice).collect();
    merged.sort_unstable();
    merged.dedup();
    let registered = ctx
        .db
        .checkpoint(ctx.registry, checkpoint)
        .await?
        .with_context(|| format!("checkpoint {checkpoint} is not indexed"))?;
    input.history = crate::history::witness(
        &ctx.l1,
        &ctx.beacon,
        ctx.registry,
        registered,
        &merged,
        metis_range::gloas_slot(&ctx.rollup.authority),
    )
    .await
    .context("history witness")?;

    // The published bitmaps of the Batches, in the state of the checkpoint's
    // execution block.
    let number =
        crate::history::block_number(&ctx.l1, input.history.checkpoint.execution.into()).await?;
    input.publications = crate::publications::witness(
        &ctx.l1,
        ctx.config.settlement_address,
        number,
        &request.batch_ids(),
    )
    .await
    .context("publication witness")?;

    // Admission: the sub-proofs must join up, and every Batch be published
    // in full in that state, before the expensive proof.
    let expected = tokio::task::spawn_blocking({
        let input = input.clone();
        move || aggregate(&input, |_, _| {})
    })
    .await?
    .context("sub-proofs do not aggregate")
    .context(CheckFailed)?;
    if expected.historyCheckpointID != checkpoint {
        return Err(anyhow::anyhow!("aggregation names another checkpoint").context(CheckFailed));
    }
    let mut stdin = ZKMStdin::new();
    stdin.write(&input);
    Ok((stdin, subproofs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settlement_advances_at_most_the_settled_heights() {
        // From the anchor at 100, 1,024 heights end at 1,124.
        assert!(within_heights(100, 101, 1024));
        assert!(within_heights(100, 1124, 1024));
        assert!(!within_heights(100, 1125, 1024));
        // The first settlement, from the genesis anchor.
        assert!(within_heights(0, 1024, 1024));
        assert!(!within_heights(0, 1025, 1024));
    }

    #[test]
    fn splits_a_batch_into_range_proofs() {
        assert_eq!(
            range_splits(1, 39, 10),
            vec![(1, 10), (11, 20), (21, 30), (31, 39)]
        );
        assert_eq!(range_splits(40, 40, 10), vec![(40, 40)]);
        assert_eq!(
            range_splits(5, 9, 0),
            vec![(5, 5), (6, 6), (7, 7), (8, 8), (9, 9)]
        );
    }

    #[test]
    fn a_settlement_group_ends_at_a_source_profile_change() {
        let of = |sources: &[u8]| {
            let profiles: Vec<B256> = sources.iter().map(|s| B256::repeat_byte(*s)).collect();
            same_source_prefix(&profiles)
        };
        assert_eq!(of(&[]), 0);
        assert_eq!(of(&[1]), 1);
        assert_eq!(of(&[1, 1, 1]), 3);
        assert_eq!(of(&[1, 1, 2, 2]), 2);
        assert_eq!(of(&[1, 2, 1]), 1);
    }

    #[test]
    fn a_checkpoint_state_holds_publications_up_to_its_executed_block() {
        const GLOAS: u64 = 100;
        // Before Gloas: the checkpoint's own block.
        assert!(state_includes(50, 49, GLOAS));
        assert!(state_includes(50, 50, GLOAS));
        assert!(!state_includes(50, 51, GLOAS));
        // From Gloas on: the block before the checkpoint's.
        assert!(state_includes(100, 99, GLOAS));
        assert!(!state_includes(100, 100, GLOAS));
        assert!(state_includes(120, 119, GLOAS));
        assert!(!state_includes(120, 120, GLOAS));
    }

    #[test]
    fn block_id_domain_is_the_profile_value() {
        // Metis genesis/profile.json "BlockIDDomain".
        let profile: B256 = "0x4d455449535f424c4f434b5f4944000000000000000000000000000000000000"
            .parse()
            .unwrap();
        assert_eq!(BLOCK_ID_DOMAIN, profile);
    }

    #[test]
    fn a_proof_is_given_up_once_refused_for_long_enough() {
        let start = Instant::now();
        let later = |secs| start + Duration::from_secs(secs);
        let first = Refused::at(None, 7, start);
        assert!(!first.given_up(start));

        // The same request goes on from its first refusal.
        let again = Refused::at(Some(first), 7, later(600));
        assert_eq!(again.since, start);
        assert!(!again.given_up(later(600)));
        assert!(!again.given_up(start + REFUSED_FOR - Duration::from_secs(1)));
        assert!(again.given_up(start + REFUSED_FOR));

        // Another request starts its own time.
        let other = Refused::at(Some(again), 8, later(900));
        assert_eq!(other.since, later(900));
        assert!(!other.given_up(later(900)));
    }

    #[test]
    fn only_a_call_the_node_ran_counts_as_reverted() {
        use alloy::{
            contract::Error,
            transports::{RpcError, TransportErrorKind},
        };
        let answer = |code: i64, message: &str| {
            let answer = serde_json::json!({ "code": code, "message": message });
            Error::TransportError(RpcError::ErrorResp(serde_json::from_value(answer).unwrap()))
        };
        assert!(reverted(&answer(3, "execution reverted")));
        assert!(reverted(&answer(
            3,
            "execution reverted: custom error 0x09bde339"
        )));

        // A node that words it otherwise still returns the revert's data.
        let data = serde_json::json!({ "code": -32015, "message": "VM execution error.", "data": "0x09bde339" });
        assert!(reverted(&Error::TransportError(RpcError::ErrorResp(
            serde_json::from_value(data).unwrap()
        ))));
        assert!(!reverted(&answer(-32005, "rate limit exceeded")));
        assert!(!reverted(&Error::TransportError(
            TransportErrorKind::backend_gone()
        )));
    }

    /// A height without a signed record is a counted failure; anything else
    /// that keeps an input from being built is retried.
    #[test]
    fn a_missing_signed_record_is_not_retried_forever() {
        let missing = anyhow::Error::new(SignedRecordUnavailable { height: 7 })
            .context("building the signature input");
        assert!(!retried_uncounted(&missing));
        assert!(missing.root_cause().to_string().contains("height 7"));
        assert!(retried_uncounted(&anyhow::anyhow!("connection refused")));
        let rejected = anyhow::anyhow!("blobs do not decode")
            .context(BatchRejected)
            .context("request 7");
        assert!(!retried_uncounted(&rejected));
        assert!(rejected.is::<BatchRejected>());
        assert!(!anyhow::anyhow!("connection refused").is::<BatchRejected>());
    }
}

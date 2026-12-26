//! The main loop: Postgres holds every
//! request, and each iteration derives from L1 what is still missing.
//!
//! 1. Index new L1 events (Batches, publications, checkpoints).
//! 2. Read the Accepted cursor; cancel requests it has settled.
//! 3. Plan the frontier: contiguous registered Batches from the cursor whose
//!    blob positions are all published and whose protocol version is the
//!    proof configuration's, within the limits on the Batches and consensus
//!    heights of one settlement.
//! 4. Ask for a DA proof and a signature proof per frontier Batch, and range
//!    proofs over its heights.
//! 5. When enough leading Batches are proven, ask for an aggregation proof
//!    under a registered history checkpoint, registering one if none is
//!    late enough.
//! 6. Start queued requests while proving slots are free, and build the
//!    input of one more, so that it is ready when a slot is.
//! 7. Submit a finished aggregation with `acceptRange`.
//! 8. Register the checkpoint the frontier will settle under, while its
//!    proofs are made.
//!
//! The next iteration follows after `LOOP_INTERVAL`, or as soon as a proof
//! is made.
use crate::{
    blobs::Beacon,
    checkpoint,
    config::Config,
    contracts::{
        Adapter, IDevelopmentProofFixtures, IHistoryRegistry, IL1Settlement, IMetisZirenVerifier,
        IShrinkVerifier, Programs, Route, SETTLEMENT_VALUES_BYTES, StateAnchor, check_proof_config,
        check_submission, settlement_claim, settlement_values,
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
use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_sol_types::SolValue;
use anyhow::{Context, Result, bail, ensure};
use metis_aggregation::aggregate;
use metis_da_blob::manifest::range_word;
use metis_range::{RollupConfig, ScheduleWitness};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::Arc,
    task::Poll,
    time::{Duration, Instant},
};
use tokio::{
    sync::Semaphore,
    task::{JoinError, JoinHandle},
};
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

/// How long a `registerFinalizedCheckpoint` is waited for.
const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(180);

/// How long a registered checkpoint is waited for in the index before
/// another is registered. The index follows the configured block tag, which
/// with `finalized` is two epochs behind.
const REGISTRATION_INDEXED_WITHIN: Duration = Duration::from_secs(30 * 60);

/// The longest pause between two looks at a transaction on its way.
const SENT_LOOKED_AT_EVERY: Duration = Duration::from_secs(4);

/// Requests whose input is built before a proving slot is free for them.
const PREPARED_AHEAD: usize = 1;

/// Everything a proving task needs; shared by all tasks.
struct Shared {
    /// The proving slots, `MAX_CONCURRENT_PROOFS` of them. A task holds one
    /// while it proves, not while it builds its input.
    slots: Semaphore,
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
    /// The registry's network, instance and History version.
    registry_identity: (B256, B256, u32),
    commitments: Commitments,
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
    /// The Batch last reported as of another protocol version than the proof
    /// configuration's, likewise.
    other_version: HashSet<B256>,
    /// The checkpoint last registered, or found registered, and not yet in
    /// the index.
    registering: Option<Registering>,
    /// The Batch whose newest L1 source was last asked of the node, and that
    /// source's slot.
    newest_source: Option<(B256, u64)>,
}

/// A checkpoint that is registered on L1 and that the index has yet to reach.
#[derive(Debug, Clone, Copy)]
struct Registering {
    /// Slot of its finalized block.
    slot: u64,
    at: Instant,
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

/// The keys and configuration requests are made under.
pub fn commitments(prover: &Prover, rollup: &RollupConfig, proof_config_hash: B256) -> Commitments {
    Commitments {
        da_vkey: metis_aggregation::vkey_commitment(&prover.da.vkey_words()),
        signature_vkey: metis_aggregation::vkey_commitment(&prover.signature.vkey_words()),
        range_vkey: metis_aggregation::vkey_commitment(&prover.range.vkey_words()),
        aggregation_vkey: prover.aggregation.vkey_bytes32(),
        config_hash: rollup.hash(),
        proof_config_hash,
    }
}

impl From<&Commitments> for Programs {
    fn from(c: &Commitments) -> Self {
        Self {
            aggregation_vkey: c.aggregation_vkey,
            range_vkey: c.range_vkey,
            da_vkey: c.da_vkey,
            signature_vkey: c.signature_vkey,
            config_hash: c.config_hash,
        }
    }
}

/// The proof configuration `hash` as the settlement holds it; zero values
/// for a hash that was never approved.
pub async fn stored_route(l1: &DynProvider, settlement: Address, hash: B256) -> Result<Route> {
    let stored = IL1Settlement::new(settlement, l1)
        .proofConfigs(hash)
        .call()
        .await
        .with_context(|| {
            format!("reading proof configuration {hash} of settlement {settlement}")
        })?;
    Ok(Route {
        verifier: stored.verifier,
        protocol_version: stored.protocolVersion,
        history_version: stored.historyVersion,
        enabled: stored.enabled,
    })
}

/// What the verifier adapter at `verifier` pins.
pub async fn stored_adapter(l1: &DynProvider, verifier: Address) -> Result<Adapter> {
    let adapter = IMetisZirenVerifier::new(verifier, l1);
    let read = async {
        anyhow::Ok(Adapter {
            programs: Programs {
                aggregation_vkey: adapter.aggregationVkey().call().await?,
                range_vkey: adapter.rangeVkeyCommitment().call().await?,
                da_vkey: adapter.daVkeyCommitment().call().await?,
                signature_vkey: adapter.signatureVkeyCommitment().call().await?,
                config_hash: adapter.configHash().call().await?,
            },
            proof_config_hash: adapter.proofConfigHash().call().await?,
        })
    };
    read.await
        .with_context(|| format!("reading the verifier {verifier}: it is not a MetisZirenVerifier"))
}

/// The verifier `acceptRange` calls under the service's proof configuration:
/// the adapter, or in mock mode Metis's development fixtures. The
/// configuration can be disabled under a running service, so it is read when
/// it is used.
async fn range_verifier(ctx: &Shared) -> Result<Address> {
    let hash = ctx.settlement.proof_config_hash;
    let route = stored_route(&ctx.l1, ctx.settlement_address, hash).await?;
    ensure!(
        route.enabled,
        "the proof configuration {hash} of the settlement is disabled"
    );
    Ok(route.verifier)
}

/// The protocol schedule of the settlement through `version`: its initial
/// version and its upgrades up to the one that activates `version`.
async fn schedule_through(
    l1: &DynProvider,
    settlement: Address,
    version: u32,
) -> Result<ScheduleWitness> {
    let contract = IL1Settlement::new(settlement, l1);
    let initial = contract.initialProtocolVersion().call().await?;
    let mut upgrades = Vec::new();

    if initial != version {
        let count = contract.upgradeCount().call().await?;
        let mut index = U256::ZERO;

        loop {
            ensure!(
                index < count,
                "protocol version {version} is not in the settlement's schedule"
            );
            let upgrade = contract.upgrades(index).call().await?;
            upgrades.push((upgrade.timestamp, upgrade.version));

            if upgrade.version == version {
                break;
            }
            index += U256::from(1);
        }
    }

    Ok(ScheduleWitness { initial, upgrades })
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
        let hash = config.proof_config_hash;
        let route = stored_route(&l1, config.settlement_address, hash).await?;
        ensure!(
            route.verifier != Address::ZERO,
            "the settlement has no proof configuration {hash}"
        );

        // The schedule the guests replay under is the one the settlement
        // committed for the version of the configuration.
        let version = route.protocol_version;
        let schedule = schedule_through(&l1, config.settlement_address, version).await?;
        let schedule_commitment = contract.scheduleCommitments(version).call().await?;
        let opened = schedule.open()?;
        ensure!(
            opened.version.0 == version && opened.commitment == schedule_commitment,
            "the settlement's upgrades do not give the schedule commitment {schedule_commitment} \
             it holds for protocol version {version}"
        );

        // A checkpoint is of the registry's History version when it is
        // registered, and `acceptRange` takes one of the configuration's.
        let registry_identity = crate::history::identity(&l1, registry).await?;
        ensure!(
            registry_identity.2 == route.history_version,
            "the History registry registers checkpoints of version {}, and the proof \
             configuration {hash} takes version {}",
            registry_identity.2,
            route.history_version
        );
        let outbox_domain = contract.outboxDomain().call().await?;
        let settlement = Settlement {
            network: contract.network().call().await?,
            instance: contract.settlementInstance().call().await?,
            proof_config_hash: hash,
            schedule,
            version,
            schedule_commitment,
            execution_genesis: config.execution_genesis,
            outbox: (outbox_domain != B256::ZERO).then_some(outbox_domain),
        };

        // What `acceptRange` accepts in one settlement. A claim of more is
        // rejected, so the frontier is planned within it.
        let settled_batches = contract.MAX_BATCHES().call().await?;
        ensure!(
            config.max_settlement_batches >= 1,
            "MAX_SETTLEMENT_BATCHES must be at least 1"
        );
        ensure!(
            U256::from(config.max_settlement_batches) <= settled_batches,
            "MAX_SETTLEMENT_BATCHES {} is more than the settlement accepts in one settlement ({settled_batches})",
            config.max_settlement_batches
        );
        let max_batches = config.max_settlement_batches;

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
        let commitments = commitments(&prover, &rollup, hash);
        info!(
            da_vkey = %commitments.da_vkey,
            signature_vkey = %commitments.signature_vkey,
            range_vkey = %commitments.range_vkey,
            aggregation_vkey = %commitments.aggregation_vkey,
            config_hash = %commitments.config_hash,
            proof_config_hash = %hash,
            protocol_version = version,
            verifier = %route.verifier,
            max_batches,
            "programs set up"
        );

        // The verifier of the configuration verifies a proof of the
        // aggregation key it pins over the configuration hash and three
        // child key commitments it pins, so a proof under any other would be
        // rejected. Mock mode makes no proof: its settlement's verifier is
        // the development fixtures contract, which accepts pinned pairs.
        let adapter = match config.backend {
            Backend::Mock => None,
            _ => Some(stored_adapter(&l1, route.verifier).await?),
        };
        check_proof_config(hash, &route, &(&commitments).into(), adapter.as_ref())?;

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
                slots: Semaphore::new(config.max_concurrent_proofs),
                settlement_address: config.settlement_address,
                registry,
                registry_identity,
                commitments,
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
            other_version: HashSet::new(),
            registering: None,
            newest_source: None,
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
            self.pause().await;
        }
    }

    /// Wait for the next pass: `LOOP_INTERVAL`, less while a transaction is
    /// on its way, and no longer than until a proof is made. A task that
    /// failed does not end the pause: its request is asked for again in the
    /// next pass, and a node that is down is not to be asked without a break.
    async fn pause(&mut self) {
        let mut pause = Duration::from_secs(self.ctx.config.loop_interval);
        if self.sent.is_some() || self.preparing.is_some() {
            pause = pause.min(SENT_LOOKED_AT_EVERY);
        }
        let until = tokio::time::Instant::now() + pause;

        while let Ok((id, outcome)) =
            tokio::time::timeout_at(until, next_ended(&mut self.tasks)).await
        {
            if self.ended(id, outcome) {
                return;
            }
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
        self.register_ahead(&frontier).await;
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
    /// `(1 << blobs) - 1` in the L1 block scanned up to. The proof commits
    /// to that word for every Batch and the settlement to the one it holds,
    /// so a Batch enters the frontier only once it is published in full.
    ///
    /// At most `MAX_SETTLEMENT_BATCHES` Batches.
    ///
    /// A Batch of another protocol version than the proof configuration's
    /// does not enter the frontier: `acceptRange` takes Batches of one
    /// version under a configuration of that version, and the guests replay
    /// under its rules only. The frontier ends where no Batch of the
    /// service's version is registered.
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
                    // A Batch of another version is not the service's to
                    // settle, and another Batch at this height may be.
                    Ok(Some(_)) if self.of_own_version(&b).await? => {
                        next = Some(b);
                        break;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => {}
                    Err(e) => warn!(batch = %id, "publications unusable: {e:#}"),
                }
            }
            let Some(b) = next else { break };
            start = b.end_height as u64 + 1;
            parent = B256::from_slice(&b.last_block_id);
            out.push(b);
        }

        Ok(out)
    }

    /// Whether the settlement gives the execution times of `b` the protocol
    /// version of the service's proof configuration.
    async fn of_own_version(&mut self, b: &Batch) -> Result<bool> {
        let ctx = &self.ctx;
        let own = ctx.settlement.version;
        let manifest = metis_da::decode_manifest(&b.manifest)?;
        let contract = IL1Settlement::new(ctx.settlement_address, &ctx.l1);
        let first = contract
            .versionAt(manifest.start_execution_time)
            .call()
            .await?;
        let last = contract
            .versionAt(manifest.end_execution_time)
            .call()
            .await?;
        if (first, last) == (own, own) {
            return Ok(true);
        }

        let id = B256::from_slice(&b.batch_id);

        if self.other_version.insert(id) {
            warn!(
                batch = %id,
                start = b.start_height,
                first,
                last,
                own,
                "the next Batch is of another protocol version than the proof configuration's; \
                 it is left to a service of that version's configuration"
            );
        }
        Ok(false)
    }

    /// The heights of each range proof of `b`, `RANGE_PROOF_HEIGHTS` a proof.
    fn range_splits(&self, b: &Batch) -> Vec<(u64, u64)> {
        range_splits(
            b.start_height as u64,
            b.end_height as u64,
            self.ctx.config.range_proof_heights,
        )
    }

    /// Add a request for a proof of type `t` over `start..=end`, unless the
    /// same request has failed `MAX_ATTEMPTS` times already.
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

    /// Ask for the proofs of every frontier Batch that are not asked for yet:
    /// one DA proof, one signature proof and its range proofs.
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
    /// complete, and when the proofs of the first of them were complete.
    async fn proven_prefix(
        &self,
        frontier: &[Batch],
    ) -> Result<(Vec<Batch>, Option<chrono::NaiveDateTime>)> {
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
            oldest = oldest.or(Some(complete_at));
            out.push(b.clone());
        }

        Ok((out, oldest))
    }

    /// Ask for the aggregation proof of the proven Batches at the head of the
    /// frontier, once there are `MIN_SETTLEMENT_BATCHES` of them or the first
    /// has waited `MAX_SETTLEMENT_DELAY`, under a registered checkpoint that
    /// is not older than their newest L1 source. Without such a checkpoint
    /// one is registered and the request waits for it.
    async fn ask_aggregation(&mut self, anchor: &StateAnchor, frontier: &[Batch]) -> Result<()> {
        let ctx = self.ctx.clone();
        let start = anchor.consensusHeight + 1;
        let db = &ctx.db;
        let live = db
            .live_requests(RequestType::Aggregation, start - 1, &self.commitments)
            .await?;
        if live.iter().any(|r| r.start_height as u64 == start) {
            return Ok(());
        }
        let (group, oldest) = self.proven_prefix(frontier).await?;
        if group.is_empty() {
            return Ok(());
        }

        let now = db.now().await?;
        let waited = oldest
            .map(|t| (now - t).num_seconds().max(0) as u64)
            .unwrap_or_default();
        if group.len() < ctx.config.min_settlement_batches
            && waited < ctx.config.max_settlement_delay
        {
            return Ok(());
        }
        let ids: Vec<B256> = group
            .iter()
            .map(|b| B256::from_slice(&b.batch_id))
            .collect();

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

        let registry = self.indexer.registry;
        let named = ctx.config.history_checkpoint_id;
        let registered = match named {
            Some(id) => db.checkpoint(registry, id).await?,
            None => db.latest_checkpoint(registry).await?,
        };
        let late_enough = registered.filter(|c| newest.is_none_or(|slot| slot <= c.slot));
        let Some(checkpoint) = late_enough else {
            match (named, registered) {
                (Some(id), None) => {
                    warn!(%id, "HISTORY_CHECKPOINT_ID is not registered yet; waiting")
                }
                (Some(id), Some(c)) => warn!(
                    %id,
                    slot = c.slot,
                    newest,
                    "HISTORY_CHECKPOINT_ID is older than the newest L1 source; it cannot be used"
                ),
                (None, _) => self.register_checkpoint(newest).await,
            }
            return Ok(());
        };

        // `acceptRange` takes a checkpoint of the History version of the
        // proof configuration, which a registry upgrade leaves behind.
        let version = IHistoryRegistry::new(registry, &ctx.l1)
            .checkpointVersions(checkpoint.id)
            .call()
            .await?;
        if version != ctx.registry_identity.2 {
            warn!(
                checkpoint = %checkpoint.id,
                version,
                "the history checkpoint is of another History version than the proof configuration's"
            );

            if named.is_none() {
                self.register_checkpoint(newest).await;
            }
            return Ok(());
        }

        let end = group.last().expect("non-empty").end_height as u64;
        self.ask(
            RequestType::Aggregation,
            start,
            end,
            &ids,
            Some(checkpoint.id),
        )
        .await
    }

    /// Register the checkpoint the frontier will settle under while its
    /// proofs are made. It takes L1 minutes to index one, which
    /// [`Self::ask_aggregation`] would otherwise wait for with every proof
    /// done.
    ///
    /// The newest L1 source is here the node's word, of the last of the
    /// `MIN_SETTLEMENT_BATCHES` Batches a settlement needs. It only decides
    /// whether a checkpoint is registered now: which one is settled under
    /// is decided by the facts the range proofs commit.
    async fn register_ahead(&mut self, frontier: &[Batch]) {
        let config = &self.ctx.config;
        if !config.register_checkpoints || config.history_checkpoint_id.is_some() {
            return;
        }
        let needed = config.min_settlement_batches.max(1);
        let Some(last) = frontier.get(needed - 1) else {
            return;
        };

        if let Err(e) = self.try_register_ahead(last).await {
            warn!("history checkpoint not registered ahead: {e:#}");
        }
    }

    async fn try_register_ahead(&mut self, last: &Batch) -> Result<()> {
        let ctx = self.ctx.clone();
        let id = B256::from_slice(&last.batch_id);
        let newest = match self.newest_source {
            Some((batch, slot)) if batch == id => slot,
            _ => {
                let at = ctx.rpc.replay_input(last.end_height as u64).await?;
                self.newest_source = Some((id, at.published.slot));
                at.published.slot
            }
        };
        let registered = ctx.db.latest_checkpoint(ctx.registry).await?;

        if registered.is_some_and(|c| newest <= c.slot) {
            return Ok(());
        }
        self.try_register_checkpoint(Some(newest)).await
    }

    /// Register the checkpoint of the Beacon node's latest finality update,
    /// for a settlement whose newest L1 source is of slot `newest`. Nothing
    /// is sent while that checkpoint is still older than the source, while
    /// L1 does not hold its attested root yet, or while one registered here
    /// is on its way into the index.
    ///
    /// A registration that fails is logged and tried again in a later pass:
    /// the proofs of other Batches do not wait for it.
    async fn register_checkpoint(&mut self, newest: Option<u64>) {
        if let Err(e) = self.try_register_checkpoint(newest).await {
            warn!(newest, "history checkpoint not registered: {e:#}");
        }
    }

    async fn try_register_checkpoint(&mut self, newest: Option<u64>) -> Result<()> {
        let ctx = self.ctx.clone();

        if !ctx.config.register_checkpoints {
            warn!(
                newest,
                "no history checkpoint late enough is registered; waiting for one"
            );
            return Ok(());
        }

        if self.registering.is_some_and(|r| {
            newest.is_none_or(|slot| slot <= r.slot) && r.at.elapsed() < REGISTRATION_INDEXED_WITHIN
        }) {
            return Ok(());
        }

        // A settlement or its `prepare` on its way keeps the sender's nonce.
        if self.sent.is_some() || self.preparing.is_some() {
            return Ok(());
        }

        // A checkpoint is registered under the registry's History version,
        // which an upgrade of the registry changes. One of another version
        // than the proof configuration's cannot be used.
        let registry = IHistoryRegistry::new(ctx.registry, &self.sender);
        let version = registry.historyVersion().call().await?;
        let own = ctx.registry_identity.2;
        if version != own {
            warn!(
                version,
                own,
                "the History registry registers checkpoints of another version than the proof \
                 configuration's; none is registered"
            );
            return Ok(());
        }

        let found = checkpoint::candidate(&ctx.l1, &ctx.beacon, ctx.registry_identity).await?;
        let Some(candidate) = found else {
            info!("L1 does not hold the latest finality update's attested root yet; waiting");
            return Ok(());
        };
        let slot = candidate.finalized.slot;

        if newest.is_some_and(|newest| newest > slot) {
            info!(
                slot,
                newest, "the finalized checkpoint is older than the newest L1 source; waiting"
            );
            return Ok(());
        }

        if registry.checkpointVersions(candidate.id).call().await? == 0 {
            let call = registry.registerFinalizedCheckpoint(
                U256::from(candidate.timestamp),
                checkpoint::header(&candidate.observed),
                candidate.epoch,
                checkpoint::header(&candidate.finalized),
                candidate.branch.clone(),
            );
            let receipt = tokio::time::timeout(REGISTRATION_TIMEOUT, async {
                anyhow::Ok(call.send().await?.get_receipt().await?)
            })
            .await
            .context("registerFinalizedCheckpoint was not mined in time")?
            .context("registerFinalizedCheckpoint")?;
            ensure!(
                receipt.status(),
                "registerFinalizedCheckpoint reverted: {}",
                receipt.transaction_hash
            );
            info!(checkpoint = %candidate.id, slot, tx = %receipt.transaction_hash, "history checkpoint registered");
        }

        self.registering = Some(Registering {
            slot,
            at: Instant::now(),
        });
        Ok(())
    }

    /// Take the task of request `id`, which ended with `outcome`, off the
    /// list. Whether it succeeded; a failure is kept for [`Self::reap`].
    fn ended(&mut self, id: i64, outcome: Result<Result<()>, JoinError>) -> bool {
        self.tasks.remove(&id);
        let outcome = outcome.unwrap_or_else(|e| Err(anyhow::anyhow!("task panicked: {e}")));

        if let Err(e) = outcome {
            error!(id, "request failed: {e:#}");
            self.unrecorded.push((id, e));
            return false;
        }
        true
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
            let outcome = self.tasks.get_mut(&id).expect("listed").await;
            self.ended(id, outcome);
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
        let most = self.ctx.config.max_concurrent_proofs + PREPARED_AHEAD;
        while (self.ctx.db.in_progress().await? as usize) < most {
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
            info!(id = request.id, ?request.req_type, request.start_height, request.end_height, "preparing");
            let ctx = self.ctx.clone();
            let id = request.id;
            self.tasks
                .insert(id, tokio::spawn(async move { prove(ctx, request).await }));
        }

        Ok(())
    }

    /// The selector a shrink proof is sent behind: the first four bytes of
    /// `VERIFIER_HASH()` of the shrink verifier at `address`.
    async fn shrink_selector(&self, address: Address) -> Result<[u8; 4]> {
        let hash = IShrinkVerifier::new(address, &self.ctx.l1)
            .VERIFIER_HASH()
            .call()
            .await
            .with_context(|| format!("VERIFIER_HASH() of {address}"))?;
        Ok(hash[..4].try_into().expect("four bytes"))
    }

    /// The shrink verifier: the Ziren verifier the adapter of the proof
    /// configuration names. The adapter is read through the configuration,
    /// which fails once that is disabled.
    async fn shrink_verifier(&self) -> Result<Address> {
        let adapter = range_verifier(&self.ctx).await?;
        Ok(IMetisZirenVerifier::new(adapter, &self.ctx.l1)
            .verifier()
            .call()
            .await?)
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

    /// Shrink mode: whether the verifier at `address` holds, for this sender, what the
    /// first packet of the stored proof leaves, so that `acceptRange` can
    /// pass on the second. One transaction of a public node does not hold
    /// the proof, so the first packet goes to `prepare` of the verifier,
    /// which is sent here and waited for, one look per loop.
    ///
    /// A `prepare` that is mined and leaves another result is not sent
    /// again, at most of a block's gas each time: the proof is failed.
    async fn prepared(
        &mut self,
        request: i64,
        address: Address,
        stored: &[u8],
        values: &[u8],
    ) -> Result<bool> {
        let ctx = self.ctx.clone();
        let packet: ShrinkPacket = bincode::deserialize(stored)?;
        let key = self.commitments.aggregation_vkey;
        let expected = packet.prepared(key, values);
        let verifier = IShrinkVerifier::new(address, &self.sender);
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
        let mode = self.ctx.config.aggregation_mode;

        // Shrink mode only: the verifier, and the selector of its proofs.
        let verifier = match mode {
            AggregationMode::Shrink => Some(self.shrink_verifier().await?),
            _ => None,
        };
        let selector = match verifier {
            Some(address) => Some(self.shrink_selector(address).await?),
            None => None,
        };

        match onchain_proof(stored, mode, selector, self.sender_address) {
            // A shrink proof goes in two transactions: these bytes are its
            // second packet, which the verifier takes once it holds what
            // the first leaves.
            Ok(proof) => {
                let ready = match verifier {
                    Some(address) => self.prepared(request.id, address, stored, values).await?,
                    None => true,
                };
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
        let guest = metis_aggregation::SettlementPublicValues::abi_decode(
            committed
                .get(..SETTLEMENT_VALUES_BYTES)
                .context("short aggregation public values")?,
        )?;

        // The Batches the aggregation covers, in the order it folded their
        // IDs, and the range of their Manifests.
        let ids = request.batch_ids();
        let (first, last) = (
            ids.first().context("aggregation without Batches")?,
            ids.last().context("aggregation without Batches")?,
        );
        let manifest = async |id: B256| -> Result<metis_da::Manifest> {
            metis_da::decode_manifest(&ctx.db.batch(id).await?.manifest)
        };
        let range = range_word(&manifest(*first).await?, &manifest(*last).await?);
        let claim = settlement_claim(&guest, ids.clone(), range);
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

        // The values the settlement will verify the proof over: its own
        // identity and current anchor, the proof configuration, the claim
        // and the publication words it holds for the Batches.
        let reader = IL1Settlement::new(ctx.settlement_address, &ctx.l1);
        let mut bitmaps = Vec::with_capacity(ids.len());

        for id in &ids {
            bitmaps.push(reader.publishedBitmap(*id).call().await?);
        }

        let hash = ctx.settlement.proof_config_hash;
        let settlement = settlement_values(
            ctx.settlement.network,
            ctx.settlement.instance,
            hash,
            ctx.settlement.schedule_commitment,
            anchor.clone(),
            &claim,
            &bitmaps,
        )?;

        if let Err(e) = check_submission(committed, &settlement, &(&self.commitments).into()) {
            return self.refuse(request.id, format!("{e:#}")).await;
        }

        let proof = match &self.pinner {
            // Mock: there is no proof. The development verifier accepts
            // pinned pairs only: the values the settlement gives it.
            Some(pinner) => {
                let values = Bytes::from(settlement.abi_encode());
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

            // A real proof verifies over the bytes the guest committed: the
            // settlement's values and the four words the adapter appends.
            None => match self.stored_proof(&request, committed).await? {
                Some(proof) => proof,
                None => return Ok(()),
            },
        };

        let contract = IL1Settlement::new(ctx.settlement_address, &self.sender);
        let call = contract.acceptRange(hash, claim, proof);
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

/// The next of `tasks` to end, with its outcome. It must then leave `tasks`:
/// a handle gives its outcome once. Without tasks this never returns.
async fn next_ended<T>(tasks: &mut HashMap<i64, JoinHandle<T>>) -> (i64, Result<T, JoinError>) {
    std::future::poll_fn(|cx| {
        for (id, task) in tasks.iter_mut() {
            if let Poll::Ready(outcome) = Pin::new(task).poll(cx) {
                return Poll::Ready((*id, outcome));
            }
        }
        Poll::Pending
    })
    .await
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
    let slot = ctx.slots.acquire().await?;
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
    info!(
        id = request.id,
        ?req_type,
        request.start_height,
        request.end_height,
        "proving"
    );
    let proved = tokio::task::spawn_blocking(move || match req_type {
        RequestType::Da => prover.prove_compressed(&prover.da, stdin),
        RequestType::Signature => prover.prove_compressed(&prover.signature, stdin),
        RequestType::Range => prover.prove_compressed(&prover.range, stdin),
        RequestType::Aggregation => prover.prove_aggregation(stdin, &subproofs),
    })
    .await??;
    drop(slot);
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
    let schedule = ctx.settlement.schedule.clone();
    let input = tokio::task::spawn_blocking(move || {
        // The blobs are now known to be the ones L1 holds for the Batch.
        let input = inputs::da_input(&schedule, b.manifest, &done.hashes, blobs)?;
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
    let manifest = metis_da::decode_manifest(&b.manifest)?;
    let records = inputs::batch_records(&ctx.rpc, &manifest).await?;
    let input = inputs::signature_input(&manifest, &ctx.settlement.schedule, &records)?;

    // The journal on the left is of the records the network signed, the one
    // on the right of the Batch's Manifest: the Batch names other records.
    // Checked first, since the signature check below refuses such a Batch
    // too, and that refusal would not pass the Batch over.
    let signed = metis_signature::journal_of(&input.heights)
        .context("the node's records give no journal")
        .context(CheckFailed)?;

    if signed.encode()[..] != input.journal[..] {
        return Err(
            anyhow::anyhow!("signature journal differs from the Batch's").context(BatchRejected),
        );
    }

    // Admission: every signature must verify natively.
    tokio::task::spawn_blocking({
        let input = input.clone();
        move || metis_signature::verify(&input)
    })
    .await?
    .context("signatures rejected by the native check")
    .context(CheckFailed)?;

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
    let (mut input, subproofs) = inputs::aggregation_parts(
        &keys,
        ctx.settlement.instance,
        ctx.settlement.proof_config_hash,
        batches,
    );

    // The L1 history the facts are authenticated with, under the checkpoint.
    let mut merged: Vec<&[u8]> = input.facts.iter().flatten().map(Vec::as_slice).collect();
    merged.sort_unstable();
    merged.dedup();
    let registered = ctx
        .db
        .checkpoint(ctx.registry, checkpoint)
        .await?
        .with_context(|| format!("checkpoint {checkpoint} is not indexed"))?;
    input.history =
        crate::history::witness(&ctx.l1, &ctx.beacon, ctx.registry, registered, &merged)
            .await
            .context("history witness")?;

    // Admission: the sub-proofs must join up before the expensive proof.
    let expected = tokio::task::spawn_blocking({
        let input = input.clone();
        move || aggregate(&input, |_, _| {})
    })
    .await?
    .context("sub-proofs do not aggregate")
    .context(CheckFailed)?;

    if expected.values.historyCheckpointID != checkpoint {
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

    #[tokio::test]
    async fn the_task_that_ends_first_is_taken_first() {
        let mut tasks = HashMap::new();
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        tasks.insert(1, tokio::spawn(async move { wait.await.is_ok() }));
        tasks.insert(2, tokio::spawn(async { true }));

        let (id, outcome) = next_ended(&mut tasks).await;
        assert_eq!((id, outcome.unwrap()), (2, true));
        tasks.remove(&2);

        // None ended: the wait goes on, and giving it up loses nothing.
        let short = Duration::from_millis(20);
        let none = tokio::time::timeout(short, next_ended(&mut tasks)).await;
        assert!(none.is_err());
        go.send(()).unwrap();
        let (id, outcome) = next_ended(&mut tasks).await;
        assert_eq!((id, outcome.unwrap()), (1, true));
        tasks.remove(&1);

        let none = tokio::time::timeout(short, next_ended(&mut tasks)).await;
        assert!(none.is_err());

        // A panic is an outcome too.
        tasks.insert(3, tokio::spawn(async { panic!("of the test") }));
        let (id, outcome) = next_ended(&mut tasks).await;
        assert!(id == 3 && outcome.unwrap_err().is_panic());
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

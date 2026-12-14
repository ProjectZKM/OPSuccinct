# Metis prover service

Watches Metis `L1Settlement`, proves Batches with the [DA](guest/da.md),
[signature](guest/signature.md), [range](guest/range.md) and
[aggregation](guest/aggregation.md) guests and settles them with
`acceptRange`. A Postgres `requests` table is the state machine, and every
loop iteration derives from L1 what is still missing, so a restart needs no
in-memory state.

> **Not production-ready.**
>
> - It needs Metis's `L1Settlement` with
>   `acceptRange(bytes32 configName, SettlementClaim, bytes)` and named proof
>   configurations (`proofConfigs`), and a Metis node with the replay RPC (`metis_getReplayInput`, `metis_getReplayWitness`,
>   `metis_getReplayParent`, `metis_getReplayConfig`).
> - No `acceptRange` has been sent against this interface of the settlement.
>   The service has proven one Batch against it and simulated the settlement,
>   in [shrink mode](e2e.md#the-shrink-mode-of-the-service); the Groth16
>   settlements recorded in [docs/e2e.md](e2e.md) were sent against an
>   earlier one, with the same four guests. What is tested is listed under
>   [Tests](#tests).
> - `acceptRange` takes a proof configuration name (`PROOF_CONFIG_NAME`) and
>   a claim: the IDs of the Batches in height order, the replay commitment,
>   the history checkpoint and the post anchor. `L1Settlement` folds the IDs
>   into the batch commitment the proof carries. `L1Settlement` builds the rest of the 13 fields the
>   aggregation guest commits from its own state (`proofPublicValues`): its
>   network, instance, address and profile, its current anchor as the
>   parent, and the named configuration's rollup config hash and range, DA
>   and signature key commitments. It verifies the proof over them with its
>   Ziren verifier (`rangeVerifier()`) under the configuration's
>   `aggregationVkey`.
> - The transaction carries no Manifest: the aggregation guest proves that
>   every Batch is published in full, from `publishedBitmap` in the
>   settlement's storage at the checkpoint's L1 block.
> - A range proof that does not start at Genesis resumes from two openings of
>   the parent's state, which it takes from `metis_getReplayParent`.
> - A height whose NORMAL candidate was rejected for its execution hash is
>   replayed with that candidate's header, which the node returns as
>   `candidateHeader` only for heights it installed since it keeps them.
> - The signatures of a Batch are proven from the signed records of the
>   node (`record` of `metis_getReplayInput`). A node that recovered a
>   height from DA has no signed record of it (`record` is null) and cannot
>   serve the signature proof of that height's Batch: the request fails with
>   that reason and, after `MAX_ATTEMPTS` failures, is not asked again. The
>   Batch is not settled without its signature proof. Point `METIS_RPC` at a
>   node that installed the heights with their signatures.
> - The history witness relies on the Beacon node serving
>   `light_client/bootstrap` for the checkpoint's block root.
> - L1 is scanned only up to the `safe` (or `finalized`) block; there is no
>   reorg rollback.

## Loop

Every `LOOP_INTERVAL` seconds, after refreshing its
[lock](#one-service-per-settlement):

1. **Index L1** (`prover/src/l1.rs`): `BatchRegistered(batchID, manifest)`,
   `DAPublished(batchID, offset, count)` and `HistoryRegistry`
   `CheckpointRegistered`, up to `L1_BLOCK_TAG`. A publication is the blob
   transaction that emitted `DAPublished`: its blobs are the Batch's at
   positions `offset..offset + count`, and their versioned hashes are read
   from the transaction (`eth_getTransactionByHash`).
2. **Read the Accepted cursor** (`currentAnchor()`) and cancel requests it
   has settled.
3. **Plan the frontier**: registered Batches contiguous from the cursor
   (`startHeight`, `parentBlockId`) whose blob positions are all published,
   that is whose `publishedBitmap` is `(1 << N) - 1` for the
   `N = ceil(encodedLength / 126976)` blobs of the Manifest, fewest blobs
   first, at most `MAX_SETTLEMENT_BATCHES`.
4. **Ask for proofs**: per frontier Batch one DA proof, one signature proof
   and range proofs of at most `RANGE_PROOF_HEIGHTS` heights over it.
5. **Ask for an aggregation** once `MIN_SETTLEMENT_BATCHES` leading Batches
   have all their proofs, or `MAX_SETTLEMENT_DELAY` seconds after the proofs
   of the first of them were complete, or at once when the group ends at a
   profile change and cannot grow. It names the latest registered
   checkpoint, or `HISTORY_CHECKPOINT_ID` if that is set. It waits while that checkpoint is
   older than the newest L1 source the range proofs used, or than the
   publication that completed the bitmap of one of the Batches: the proof
   reads the bitmaps in the state the checkpoint proves, its own block's
   before Gloas and the block below it from Gloas on. A group ends where the
   source protocol profile changes; the profile of a Batch is the one its DA
   proof commits.
6. **Prove** queued requests while fewer than `MAX_CONCURRENT_PROOFS` run,
   aggregations first. Each input is first checked natively (DA check,
   signature verification, range replay, aggregation), so a bad Batch never
   reaches the prover.
7. **Settle**: for the finished aggregation that starts at the cursor, the
   service reads `proofPublicValues(configName, claim)` from the settlement
   and, with a real backend, requires them to be the bytes the proof
   commits. Then `acceptRange(configName, claim, proof)` is simulated and
   sent. In mock mode the configuration's four values are not compared, and
   the pair `(values, keccak256(values))` is first pinned on
   `DevelopmentProofFixtures`, which is the settlement's verifier there.
   A sent `acceptRange` whose receipt has not come is waited for over the
   next passes, for 10 minutes, before it is sent again. An aggregation that
   does not start at the cursor is cancelled.

A request whose proof fails `MAX_ATTEMPTS` times is not asked again; an
aggregation is counted under its checkpoint, so a later checkpoint starts
over. A request whose input could not be read from the nodes, for example
L1 state the node has pruned, is asked again without being counted; a
signature request for a height the node has no signed record of is counted,
and so is an input that was read and then fails its guest's check run
natively (the signature check, the replay, the aggregation).
A Batch whose Blobs fail the DA check against its Manifest, or whose Manifest
names other heights than the network signed, is rejected: asking again gives
the same answer. After `MAX_ATTEMPTS` rejections the Batch is passed over for
another one registered at the same height on the same parent, if there is
one. No other failure passes a Batch over.
A restart cancels the requests that were running (not counted as failures).
Requests are planned, counted and started under the four program keys and
the rollup configuration hash, so upgrading a program retires the old rows
and their failure counts.
An aggregation proof stored under another `AGGREGATION_PROOF_MODE` is
cancelled when the service comes to send it, and asked for again.

### One service per settlement

One service runs per settlement contract and database. It holds a lock in
the database (`chain_locks`), owned by its process, and refreshes it at the
start and the end of every pass. A second service stops at startup with
"another prover holds the lock", and one whose lock was taken stops in its
next pass. A lock not refreshed for 120 seconds can be taken over. A stopped
service does not release its lock, so start the next one 120 seconds later.

## Proofs of a settlement

| Proof | Per | Input | Commits |
| --- | --- | --- | --- |
| DA | Batch | The settlement instance, the BlockID domain, `abi.encode(Manifest)`, the ordered blob versioned hashes, the blobs, a KZG commitment and proof per blob | The Batch, its heights and BlockIDs, its replay and obligations commitments, its blob count |
| Signature | Batch | The 208-byte journal the Manifest gives, and per height the unsigned record, the keys, signatures and key-reveal sidecars of the node's signed record | The journal |
| Range | at most `RANGE_PROOF_HEIGHTS` heights of a Batch | The unsigned records and Witnesses, the start (Genesis, or the parent's headers and openings), and the Batch's replay accumulator and obligations commitment before the range | Both anchors, both commitments before and after, the History Facts digest |
| Aggregation | settlement | The public values of every sub-proof, the History Facts, the history witness and the publication witness. The sub-proofs are written in the order the guest verifies them: every DA proof, every signature proof, every range proof | The 13 settlement fields |

The obligations commitment of a Batch starts at
`auth_init(network, sourceProfile, startHeight, endHeight, parentBlockId)`;
a range that starts inside a Batch takes the commitment after the earlier
heights, folded from their records. The aggregation guest requires the chain
of a Batch's range proofs to end at the Manifest's `authListCommitment`,
which the DA proof and the signature journal also commit.

## Data sources

| Data | From |
| --- | --- |
| Batches, publications and their blob hashes, checkpoints, Accepted cursor, the proof configuration | L1 execution RPC (`L1_RPC`) |
| Publication witness | `L1_RPC` `eth_getProof` of the settlement at the checkpoint's execution block: its account and `publishedBitmap[batchID]` of each Batch (mapping at storage slot 10), 100 storage keys per request. That block is finalized and can be older than the state a default node keeps, so `L1_RPC` must be an archive node or keep enough state history. reth answers `eth_getProof` only for the newest block by default (error 4444, `distance to target block exceeds maximum proof window`): start it with `--rpc.eth-proof-window` set to cover the oldest checkpoint a settlement may use. The aggregation check verifies every proof |
| History witness | Checkpoint block: Beacon API `/eth/v1/beacon/headers/{slot}` and `/eth/v1/beacon/light_client/bootstrap/{root}`. Execution headers from the checkpoint's execution block down to the oldest L1 source: `L1_RPC` `eth_getBlockByHash`, `eth_getBlockByNumber`. Beacon header per source before Gloas: `/eth/v1/beacon/headers/{root}`. From Gloas on, the Beacon headers from the checkpoint down to the oldest source, by the same endpoint. The registry's `network`, `instance`, `historyProfile`: `L1_RPC`. The aggregation check verifies every hash |
| Blobs | Beacon API (`L1_BEACON_RPC`) `/eth/v1/beacon/blobs/{root}`; every blob's KZG commitment is recomputed and must hash to the wanted versioned hash |
| Signed and unsigned records, witnesses, execution headers, L1 History, published and pending L1 sources, parent openings, Genesis files | Metis node (`METIS_RPC`): `metis_getReplayInput`, `metis_getReplayWitness`, `metis_getReplayParent`, `metis_getReplayConfig` |

A range proof of heights `s..=e` resumes after `s - 1`: the result header,
the execution header and the two state openings are those of
`metis_getReplayParent(s - 1)`; the Outbox checkpoint there is the anchor on
L1 when `s - 1` is the accepted height, otherwise the post-state of a native
replay from the accepted height. The History of a source pending after
`s - 1` (`pendingHistory`) is supplied again at `s` when the record of `s`
plans the same successor and has no History of its own. Everything taken
from the node is checked by the programs, natively here and again in the
guests.

## Run

```sh
guest/build.sh da && guest/build.sh signature && guest/build.sh range && guest/build.sh aggregation
cp prover/.env.example .env   # fill in
cargo run --release -p metis-prover --bin prover
```

`PROVER_BACKEND` selects where proofs are made:

| Backend | Proofs |
| --- | --- |
| `mock` | None: every guest is only executed, and the proofs are placeholders |
| `cpu`, `cuda` | Ziren SDK, in this process |
| `network` | A Ziren proving network. The service sets the programs up locally for their keys, sends each program with its input, and polls for the proof |
| `spool` | Another process, through a directory: the service writes each request under `SPOOL_DIR` and reads the proof back from there |

DA, signature and range proofs are compressed; the aggregation proof is
`AGGREGATION_PROOF_MODE` (`groth16`, `plonk` or `shrink`, see
[shrink proofs](#shrink-proofs)). All settings:
`cargo run -p metis-prover --bin prover -- --help`.

The four ELFs are read from `DA_ELF`, `SIGNATURE_ELF`, `RANGE_ELF` and
`AGGREGATION_ELF` (default: where `guest/build.sh` leaves them), in every
mode. The service sets them up for their keys and logs, as `programs set
up`, the range, DA and signature key commitments, the aggregation key and
the rollup config hash. It then reads the configuration named
`PROOF_CONFIG_NAME` from the settlement (`proofConfigs`) and stops if the
settlement accepts none under that name, or, with a real backend, if any of
its five values differs: a proof under other programs would be rejected.
Mock mode makes no proof and does not compare the values.

The network backend needs:

```sh
PROVER_BACKEND=network
ENDPOINT=https://...             # gRPC endpoint of the proving network
FLEET_TOKEN_FILE=/path/to/token  # user token, sent with every request
```

`NETWORK_PROOF_TIMEOUT_SECS` (unset: no limit) gives up on one proof, which
is then asked for again. It applies to the network, cpu, cuda and spool
backends, and does not bound the shrink the service runs itself.

- The network makes compressed and Groth16 proofs, so the service refuses
  to start with `AGGREGATION_PROOF_MODE=plonk`. With `shrink` it asks the
  network for a compressed aggregation proof and shrinks it itself.
- For an `https://` endpoint the SDK also reads `CA_CERT_PATH` (a private CA)
  and `DOMAIN_NAME` (server name, if not the endpoint's host). It reads
  `ZKM_PROOF_POLL_INTERVAL` (milliseconds), `SHARD_SIZE` and `MAX_PROVER_NUM`
  too.
- A network may accept only programs registered with it. The four ELFs must
  be the ones whose keys the proof configuration holds: the startup check of
  the keys is the same as for a local backend.
- `MAX_CONCURRENT_PROOFS` bounds the requests in flight. The compressed DA,
  signature and range proofs go to the network inside the aggregation request, as its
  recursion inputs.

The spool backend is for a machine whose GPUs are given only to scheduled
jobs that have no network access. The service runs where it reaches the
nodes and the database; the job proves:

```sh
PROVER_BACKEND=spool
SPOOL_DIR=/shared/spool          # seen by the service and by the job
```

```sh
# In the job. Proves every request that is ready; --watch keeps waiting.
spool-prove --backend cuda --watch /shared/spool
```

- A request is a directory holding `program.elf`, `stdin.bin`, `kind`
  (`compressed`, `groth16` or `plonk`) and, written last, `ready`. The
  answer is `proof.bin` or `error.txt`.
- `spool-prove` proves each request in a child process, and answers with
  an error for a child that died, so a crash of the SDK's prover fails the
  request instead of leaving the service waiting.
- `spool-prove` needs what the SDK backend needs: for `cuda` a reachable GPU
  server (`CUDA_RUN_DOCKER=0` and `CUDA_ENDPOINT` when it cannot start the
  container itself), and for Groth16 or PLONK the circuit artifacts of the
  SDK version under `~/.zkm/circuits`, present beforehand when the job
  cannot download them.
- The service still sets the programs up locally, for their keys.

## Shrink proofs

With `AGGREGATION_PROOF_MODE=shrink` the settlement is proven for the
[Solidity shrink verifier](../contracts/ziren-shrink-verifier/) instead of
Groth16 or PLONK:

1. The backend makes a compressed proof of the aggregation (a spooled
   request of kind `compressed`).
2. The service shrinks it in its own process, on its CPUs, to a
   `CompactShrink<Keccak256Suite>` proof and verifies that natively.
3. It encodes the proof as a raw packet of its wire profile, with derived
   sumchecks, and stores it.
4. `acceptRange` gets the four selector bytes of `ZirenShrinkZKMVerifier`
   (`0xf7f1a72c`) followed by the packet.

The settlement's `rangeVerifier` must reach a `ZirenShrinkZKMVerifier` built
for the aggregation program: directly, or through a `ZKMVerifierGateway`
holding its route. The verifier pins the aggregation key and the proof's
shape, so it is built from one shrink proof of that program. With
`SHRINK_EXPORT_DIR` set, the service leaves every shrink proof there as
`shrink.bin`, `application_vk.bin` and `public_values.bin`:

```sh
cargo run --release -p ziren-shrink-export --features machine --example export_fixture -- \
  replay $SHRINK_EXPORT_DIR $WORK/proof --derived
```

Then build and deploy as from step 3 of
[the reproduction](development.md#3-build-the-verifier). Until the
verifier is deployed and routed, `acceptRange` would revert and the service
does not send it; the proof stays stored and the service tries again on every
pass of its loop.

- The shrink runs where the service runs, whatever the backend. One
  aggregation proof took 455 s on 48 CPU threads, and the packet is
  246,750 bytes ([run](e2e.md#the-shrink-mode-of-the-service)).
- The native check uses the proof's own shrink key, so it checks the proof
  and not the key. The approved key is the one the deployed verifier pins.
- The mock backend has no shrink proof: the service refuses to start with
  `PROVER_BACKEND=mock` and this mode.
- The log line `shrunk` carries the duration, the packet size and the
  profile ID.

The settlement cannot be sent as one ordinary transaction yet: it is larger
than a node's transaction pool takes and needs more gas than a transaction
may use. [The run](e2e.md#the-shrink-mode-of-the-service) has the
measurements.

## Changing the proof configuration

`L1Settlement` stores proof configurations by name; the service proves and
settles under `PROOF_CONFIG_NAME` (default
`keccak256("metis_genesis_proof_config")`, the one given at initialization).
A rebuilt guest, a new Ziren version or a changed network configuration (Hub
upgrade heights, Outbox schedule, L1 authority) gives other keys or another
rollup config hash, and needs a new configuration:

1. Start the service with the new ELFs. It logs its five values as `programs
   set up` and, with a real backend, stops if they differ from the named
   configuration, or if the name is not accepted.
2. The settlement's upgrade authority approves them under a new name
   (`approveProofConfig`, through the proxy admin, with the implementation
   the proxy already has) and gives the current configuration a retirement
   time. The settlement Owner cannot change a configuration, and at most two
   are accepted at a time. Neither the implementation nor the settlement
   profile changes.
3. Start the service with `PROOF_CONFIG_NAME` set to that name, then stop the
   old one. Requests are keyed by the program keys and the rollup config
   hash, so work done under the old ones is not reused; unsettled Batches
   are proven again.
4. From the retirement time on (`proofConfigRetiresAt`), proofs of the old
   guests are rejected. Until then they still settle; a service started
   under a configuration that has a retirement time logs it.

## Database

Migrations in `prover/migrations/` run at startup:

- `01_init.sql`: the `requests` table, the L1 index and the lock.
- `02_claim_settlement.sql` adds the signature program's key to `requests`,
  replaces the `publications` table and clears the L1 index, which is then
  scanned again from `L1_START_BLOCK`.
- `03_batch_rejected.sql` adds `requests.batch_rejected`, which marks a
  failure that is the Batch's own.
- `04_lock_owner.sql` adds `chain_locks.owner`.

A migration that ran is checked against its file at every start, so a
database made before a file changed has to be made again.

## Tests

```sh
cargo test -p metis-prover   # CI runs the unit tests only: --lib
# With the database tests, and the L1 index part of the anvil test:
TEST_DATABASE_URL=postgres://... cargo test -p metis-prover
# Publication witness of a deployed L1Settlement, from a live execution node:
METIS_LIVE_L1=http://... METIS_LIVE_SETTLEMENT=0x... \
    cargo test -p metis-prover --lib live_publication_witness -- --ignored --nocapture
```

- `prover/tests/node.rs` serves a Metis history archive through a mock of the
  node's replay RPC and builds range and signature inputs from it: ranges
  split at every height replay natively and chain to the whole Batch, and a
  height without a signed record fails the signature input.
- `prover/tests/l1.rs` deploys Metis's compiled `L1Settlement` behind a
  transparent proxy, `HistoryRegistry` and `DevelopmentProofFixtures` on a
  local `anvil` (it needs `anvil`, `cast` and the Metis checkout's
  `contracts/out` beside this repository, and says so when one is missing):
  the startup check against the genesis configuration, a second and a third
  configuration approved through the proxy admin, the bytes compared before
  a submission, a two-blob Batch published in two blob transactions, the
  index of it and its bitmap witness.
- `prover/tests/db.rs` runs against Postgres when `TEST_DATABASE_URL` is set.
- `prover/tests/spool.rs` (ignored) has `spool-prove` answer for a prover
  that dies.

# Metis prover service

Watches Metis `L1Settlement`, proves Batches with the [DA](guest/da.md),
[signature](guest/signature.md), [range](guest/range.md) and
[aggregation](guest/aggregation.md) guests and settles them with
`acceptRange`. A Postgres `requests` table is the state machine, and every
loop iteration derives from L1 what is still missing, so a restart needs no
in-memory state.

> **Not production-ready.**
>
> - It needs a Metis whose `L1Settlement` and node have the interface under
>   [What it needs from Metis](#what-it-needs-from-metis).
> - One Batch has been settled against this interface of the settlement, on
>   a devnet and in [shrink mode](e2e.md#settled-in-two-transactions), and
>   none with Groth16: the Groth16 settlements recorded in
>   [docs/e2e.md](e2e.md) were sent against an earlier one. What is tested
>   is listed under [Tests](#tests).
> - L1 is scanned only up to the `safe` (or `finalized`) block; there is no
>   reorg rollback.
> - A node that recovered a height from DA cannot serve the signature proof
>   of that height's Batch, and the Batch is then not settled.

## What it needs from Metis

- **The settlement.** `L1Settlement` with
  `acceptRange(SettlementClaim, bytes)` and one proof configuration
  (`proofConfig`). The claim is the IDs of the Batches in
  height order, the replay commitment, the history checkpoint and the post
  anchor. [Settlement proof](settlement.md#acceptance) describes what the
  contract checks and how it builds the 13 public values
  (`proofPublicValues`) the aggregation guest commits.
- **The node.** A Metis node with the replay RPC: `metis_getReplayInput`,
  `metis_getReplayWitness`, `metis_getReplayParent`, `metis_getReplayConfig`.
  - A range proof that does not start at Genesis resumes from two openings
    of the parent's state, which it takes from `metis_getReplayParent`.
  - A height whose NORMAL candidate was rejected for its execution hash is
    replayed with that candidate's header. The node returns it as
    `candidateHeader`, only for heights it installed since it keeps them.
  - The signatures of a Batch are proven from the node's signed records
    (`record` of `metis_getReplayInput`). A node that recovered a height
    from DA has none (`record` is null): the signature request fails with
    that reason and, after `MAX_ATTEMPTS` failures, is not asked again.
    Point `METIS_RPC` at a node that installed the heights with their
    signatures.
- **The Beacon node.** The history witness relies on it serving
  `light_client/bootstrap` for the checkpoint's block root.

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
   first, at most `MAX_SETTLEMENT_BATCHES` and together at most
   `MAX_SETTLEMENT_HEIGHTS` consensus heights from the cursor. The
   settlement checks only that a Batch is registered; that every position is
   published is checked here and by the proof.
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
   service reads `proofPublicValues(claim)` from the settlement
   and, with a real backend, requires them to be the bytes the proof
   commits. Then `acceptRange(claim, proof)` is simulated and
   sent. In mock mode the configuration's four values are not compared, and
   the pair `(values, keccak256(values))` is first pinned on
   `DevelopmentProofFixtures`, which is the settlement's verifier there.
   A sent `acceptRange` whose receipt has not come is waited for over the
   next passes, for 10 minutes. Then it is replaced: sent again under the
   same nonce, at fees an eighth higher or the current estimate if that is
   more, so that at most one of them is mined. An aggregation that does not
   start at the cursor is cancelled. A settlement that was mined and left
   the chain in a reorganization is sent again once no node knows its
   transaction any more; while one does, it is waited for.

### Failures

A request that fails is asked for again, as a new request. What the failure
was decides whether it counts:

| Failure | Counts against `MAX_ATTEMPTS` | Then |
| --- | --- | --- |
| The proof failed, or timed out | Yes | Not asked again after `MAX_ATTEMPTS` |
| The input was read and its guest's check, run natively, refuses it (the signature check, the replay, the aggregation) | Yes | Same |
| The node has no signed record of a height | Yes | Same |
| The Batch's Blobs fail the DA check against its Manifest, or its Manifest names other heights than the network signed | Yes, and against the Batch | After `MAX_ATTEMPTS` the Batch is passed over for another one registered at the same height on the same parent, if there is one |
| The input could not be read from the nodes, for example L1 state the node has pruned | No | Asked again on every pass |
| The service restarted while the request ran | No | The request is cancelled and asked again |
| The settlement refuses a finished aggregation: its public values are not the ones the settlement would verify, or the node reverts the simulation of `prepare` or `acceptRange`, in every pass for 15 minutes | Yes | The aggregation is proven again from the stored DA, signature and range proofs; not asked again after `MAX_ATTEMPTS` |

- No other failure than the fourth passes a Batch over.
- A node that is not reached, or that answers with an error that neither
  names a revert nor carries a revert's data, refuses nothing: the same
  proof is offered on the next pass. So is the proof of a transaction that
  was mined and reverted, which the next simulation decides about.
- The 15 minutes start at the first refusal and end with a simulation that
  passes. They are kept in memory: a restart starts them over.
- An aggregation is counted under its checkpoint, so a later checkpoint
  starts over.
- Requests are planned, counted and started under the four program keys and
  the rollup configuration hash, so upgrading a program retires the old rows
  and their failure counts.
- An aggregation proof stored under another `AGGREGATION_PROOF_MODE` is
  cancelled when the service comes to send it, and asked for again.

### One service per settlement

One service runs per settlement contract and database. It holds a lock in
the database (`chain_locks`), owned by its process, and refreshes it every
ten seconds, however long a pass of its loop takes. A second service stops at startup with
"another prover holds the lock", and one whose lock was taken stops in its
next pass. A service stopped with SIGTERM or SIGINT releases its lock, and
the next one can start at once. One that was killed or crashed does not: its
lock can be taken over once it has gone unrefreshed for 30 seconds, so start
the next one that much later.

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
| Publication witness | `L1_RPC` `eth_getProof` of the settlement at the checkpoint's execution block, 100 storage keys per request (see [L1 node requirements](#l1-node-requirements)) |
| History witness | Beacon API and `L1_RPC`, see [Witness and cost](l1-anchor.md#witness-and-cost) |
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

### L1 node requirements

The publication witness is the settlement's account and
`publishedBitmap[batchID]` of each Batch (the mapping at storage slot 10),
proven at the checkpoint's execution block. That block is finalized and can
be older than the state a default node keeps, so `L1_RPC` must be an archive
node, or keep enough state history, or checkpoints must be registered often
enough. reth answers `eth_getProof` only for the newest block by default
(error 4444, `distance to target block exceeds maximum proof window`): start
it with `--rpc.eth-proof-window` set to cover the oldest checkpoint a
settlement may use.

The service trusts neither witness: the aggregation check verifies every
proof and every hash of them before a proof is asked for.

## Run

Before the first run:

- Clone with `--recurse-submodules`.
- Install the `zkm` Rust toolchain (Ziren's `cargo ziren install`) and
  clang, which `guest/build.sh` needs. The toolchain has to be on rustc
  1.100 or later: Metis executes with `evm2` 1.0.0, which needs it, and the
  range guest compiles that code. Ziren's release `20260917` is rustc 1.94.
  Until a release has it, build one from rust 1.100 with Ziren's patches and
  name it with `ZKM_GUEST_TOOLCHAIN` (the default is `zkm`).
- Have a Postgres database. The service creates its tables.
- Have the settlement authorize the sender (`L1Settlement.setProver`).
- With a real backend, have the settlement accept a proof configuration of
  the four ELFs you built
  ([Changing the proof configuration](#changing-the-proof-configuration)).

```sh
guest/build.sh da && guest/build.sh signature && guest/build.sh range && guest/build.sh aggregation
cp prover/.env.example .env   # fill in
cargo run --release -p metis-prover --bin prover
```

`PROVER_BACKEND` selects where proofs are made:

| Backend | Proofs |
| --- | --- |
| `mock` | None: every guest is only executed, and the proofs are placeholders. A service with another backend does not see them, nor their failures, on the same database |
| `cpu`, `cuda` | Ziren SDK, in this process |
| `network` | A Ziren proving network. The service sets the programs up locally for their keys, sends each program with its input, and polls for the proof |
| `spool` | Another process, through a directory: the service writes each request under `SPOOL_DIR` and reads the proof back from there |

DA, signature and range proofs are compressed; the aggregation proof is
`AGGREGATION_PROOF_MODE` (`groth16`, `plonk` or `shrink`, see
[shrink proofs](#shrink-proofs)).

Settings are environment variables, read from `.env` too, or flags
(`cargo run -p metis-prover --bin prover -- --help`):

| Setting | Default | |
| --- | --- | --- |
| `DATABASE_URL` | required | Postgres connection string |
| `L1_RPC` | required | L1 execution JSON-RPC |
| `L1_BEACON_RPC` | required | L1 Beacon REST API |
| `METIS_RPC` | required | Metis node JSON-RPC with the replay RPC |
| `SETTLEMENT_ADDRESS` | required | `L1Settlement` (the proxy) |
| `PROVER_PRIVATE_KEY` | required | Key of an authorized prover, the sender of `acceptRange` |
| `PIN_PRIVATE_KEY` | none | Required with `mock`: the key that pins proofs on `DevelopmentProofFixtures` (its deployer) |
| `L1_START_BLOCK` | 0 | First L1 block to scan: the settlement's deployment block |
| `L1_BLOCK_TAG` | `safe` | Scan L1 up to `latest`, `safe` or `finalized` |
| `PROVER_BACKEND` | `mock` | See above |
| `AGGREGATION_PROOF_MODE` | `groth16` | `groth16`, `plonk` or `shrink` |
| `DA_ELF`, `SIGNATURE_ELF`, `RANGE_ELF`, `AGGREGATION_ELF` | Where `guest/build.sh` leaves them | The four programs |
| `ENDPOINT`, `FLEET_TOKEN_FILE` | none | Required with `network` |
| `SPOOL_DIR` | none | Required with `spool` |
| `NETWORK_PROOF_TIMEOUT_SECS` | no limit | Give up on one proof and ask again; every backend but `mock` |
| `SHRINK_EXPORT_DIR` | none | Shrink mode: where to leave every shrink proof for the verifier build |
| `SHRINK_VERIFIER` | `rangeVerifier` | Shrink mode: the shrink verifier, when `rangeVerifier` is a gateway |
| `RANGE_PROOF_HEIGHTS` | 10 | Most heights per range proof |
| `MIN_SETTLEMENT_BATCHES` | 1 | Settle once this many leading Batches are proven |
| `MAX_SETTLEMENT_BATCHES` | 64 | Most Batches per settlement, at most the settlement's `MAX_SETTLED_BATCHES` |
| `MAX_SETTLEMENT_HEIGHTS` | 1024 | Most consensus heights one settlement advances, at most the settlement's `MAX_SETTLED_HEIGHTS` |
| `MAX_SETTLEMENT_DELAY` | 600 | Seconds after which fewer than the minimum are settled |
| `MAX_CONCURRENT_PROOFS` | 1 | Proofs made at once |
| `MAX_ATTEMPTS` | 6 | Counted failures before a request is not asked again |
| `LOOP_INTERVAL` | 30 | Seconds between passes |
| `EXECUTION_GENESIS` | 0 | Execution height of Metis Genesis, part of the rollup configuration |
| `HISTORY_CHECKPOINT_ID` | the latest registered | The history checkpoint to settle under |

The four ELFs are read from `DA_ELF`, `SIGNATURE_ELF`, `RANGE_ELF` and
`AGGREGATION_ELF` (default: where `guest/build.sh` leaves them), in every
mode. The service sets them up for their keys and logs, as `programs set
up`, the range, DA and signature key commitments, the aggregation key and
the rollup config hash. It then reads the settlement's configuration
(`proofConfig`) and stops if it is withdrawn, or, with a real backend, if any
of its five values differs: a proof under other programs would be rejected.
It also reads the limits of one settlement, `MAX_SETTLED_BATCHES` and
`MAX_SETTLED_HEIGHTS`, and stops if `MAX_SETTLEMENT_BATCHES` is more than the
first or `MAX_SETTLEMENT_HEIGHTS` more than the second.
Mock mode makes no proof and does not compare the values.

The network backend needs:

```sh
PROVER_BACKEND=network
ENDPOINT=https://...             # gRPC endpoint of the proving network
FLEET_TOKEN_FILE=/path/to/token  # user token, sent with every request
```

`NETWORK_PROOF_TIMEOUT_SECS` (unset: no limit) gives up on one proof, which
is then asked for again. It applies to the network, cpu, cuda and spool
backends, and does not bound the shrink of a network's compressed
aggregation proof.

- The network makes compressed and Groth16 proofs, so the service refuses
  to start with `AGGREGATION_PROOF_MODE=plonk`. With `shrink` it asks the
  network for a compressed aggregation proof and shrinks it itself, on its
  CPUs.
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
# Built with: cargo build --release -p metis-prover --bin spool-prove
spool-prove --backend cuda --watch /shared/spool
```

- `--backend` is `mock`, `cpu` or `cuda` (default `cpu`, or
  `PROVER_BACKEND` of the job's environment).
- A request is a directory holding `program.elf`, `stdin.bin`, `kind`
  (`compressed`, `groth16`, `plonk` or `shrink`) and, written last, `ready`. The
  answer is `proof.bin` or `error.txt`. Its name starts with the kind, the
  L1 chain ID and the settlement address.
- A service that starts removes the requests of its settlement that an
  earlier one left, once it holds the lock, so that no proof is spent on a
  request nobody waits for. A request that was being proven then fails on
  the prover's side.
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

1. The cpu, cuda and spool backends make the aggregation proof in the
   SDK's shrink mode (a spooled request of kind `shrink`): a
   `CompactShrink<Keccak256Suite>` proof. A cuda backend, and a spool
   prover with `--backend cuda`, shrink on the GPU server. A network makes
   a compressed proof, which the service shrinks in its own process, on its
   CPUs. Every way makes the same proof.
2. The service verifies the shrink proof natively.
3. It encodes the proof as the two packets of its wire profile, with
   derived sumchecks, and stores them. Together they are the raw packet
   with one Merkle multiproof for each queried oracle in place of a path
   for each query, written from the query indices the native verification
   sampled. One transaction of a public node does not hold the proof: its
   pool takes 131,072 bytes, and the proof in one packet is 204,126.
4. The first packet (about 85 KB, its long runs of zero fields shortened;
   91 KB if it had none) goes to `prepare` of the shrink verifier,
   from the address that sends `acceptRange`. The verifier checks
   everything but the Merkle walks and keeps a hash for that address. The
   service sends it when the verifier does not hold that hash, and goes on
   when it does.
5. `acceptRange` gets the four selector bytes of the shrink verifier
   followed by the second packet (about 121 KB), which names the sender of
   the first. Its size varies with the positions the queries fall on, by a
   few KB, and stays under the pool's limit
   ([figures](e2e.md#the-shrink-mode-of-the-service)). The selector is the start of the verifier's
   `VERIFIER_HASH()`, which differs with the Ziren version and the build,
   so the service reads it from the verifier when it sends: from
   `rangeVerifier`, or from `SHRINK_VERIFIER` when `rangeVerifier` is a
   gateway. `prepare` goes to the same address.

The settlement's `rangeVerifier` must reach a shrink verifier built for
the service's Ziren version: directly, or through a `ZKMVerifierGateway`
holding its route. The verifier pins the shrink key, the recursion root
and the proof's shape, which are the same for every program of a Ziren
version, and takes the program as `programVKey`: the settlement passes
the aggregation key of its proof configuration. So it is built once per
Ziren version, from one shrink proof of any program. With
`SHRINK_EXPORT_DIR` set, the service leaves every shrink proof there as
`shrink.bin`, `application_vk.bin` and `public_values.bin`:

```sh
cargo run --release -p ziren-shrink-export --features machine --example export_fixture -- \
  replay $SHRINK_EXPORT_DIR $WORK/proof --derived
```

Then build and deploy as from step 3 of
[the shrink verifier guide](shrink-verifier.md#3-build-the-verifier). Until a
verifier is deployed where the service looks for one, it finds none to read
the selector from and sends nothing; the proof stays stored and the service
tries again on every pass of its loop. A verifier that is there and reverts
`prepare`, or a settlement that reverts `acceptRange` with it, is a refusal
([failures](#failures)): after 15 minutes of it the proof is given up and
made again. So point the service at the verifier, and the settlement or its
gateway at it, before the proof is made or in one step.

- A shrink proof stored by a service from before the two packets is not
  sent: its request is cancelled and the aggregation is proven again.
- The verifier must be built to take a proof in two transactions, the first
  packet with zero runs (`split-merkle` and `split-zero-runs`, which
  `scripts/build-native.py` sets). One built without either refuses
  `prepare`, and the service sends nothing.
- A shrink proof stored before the zero runs is still sent: the verifier
  takes its first packet too.
- A `prepare` that is not mined in ten minutes is replaced at higher fees,
  as `acceptRange` is. After a restart the service does not send one while
  a transaction of its address is pending, since it uses most of a block's
  gas: it waits for that transaction as for one it sent, and replaces it
  after ten minutes.
- A `prepare` that is mined and leaves another result with the verifier
  than the service expects is not sent again: the proof is failed, which
  counts against `MAX_ATTEMPTS`. Nothing else should use the sender's key
  with that verifier.
- The two transactions were measured on a local node
  ([figures](../contracts/ziren-shrink-verifier/README.md#two-transactions)).
  The service has settled a Batch with them on a devnet
  ([run](e2e.md#settled-in-two-transactions)).
- A GPU server with the device compact shrink made an aggregation proof and
  shrank it in 14 s, and the packet is 204,126 bytes
  ([run](e2e.md#the-shrink-mode-of-the-service)). An older server proves the
  shrink on its own CPUs, which took minutes.
- A spool prover must know the `shrink` kind: an older one answers the
  request with an error.
- The native check is against the compact shrink key the service's own
  Ziren derives from setup, not the proof's: a proof from a prover of another
  Ziren build is refused when it is made, with both keys in the error. So the
  service and whatever proves for it (a spool prover, a GPU server) run the
  same Ziren. The approved key is still the one the deployed verifier pins.
- With the mock backend the shrink proof is a placeholder with no packet:
  as in the other modes, the values are pinned on the development verifier
  and no proof is sent.
- The log line `shrunk` carries the duration, the sizes of the two packets
  and the profile ID.

The settlement cannot be sent as one ordinary transaction: it fits the
gas a transaction may use, but it is larger than a node's transaction pool
takes. That is why it is sent as two. [The runs](e2e.md#the-shrink-mode-of-the-service) have the
measurements.

## Changing the proof configuration

`L1Settlement` keeps one proof configuration and replaces it at once: there
is no time in which the old and the new one are both accepted.
[Upgrades](upgrade.md) describes when it has to be replaced and the steps.
For the service it means:

- At start it logs its five values as `programs set up` and, with a real
  backend, stops if they differ from the settlement's configuration.
- Requests are keyed by the program keys and the rollup config hash, so work
  done under the old ones is not reused; unsettled Batches are proven again.
- A service that is running when the configuration is replaced makes no
  settlement: its aggregation's public values no longer equal
  `proofPublicValues`, so the proof is not sent.
- While the configuration is withdrawn (`withdrawProofConfig`), no range is
  accepted and no service starts.
- The verifier is a value of the configuration too. The service does not
  keep its address: it reads `rangeVerifier` when it sends a proof, so a
  verifier replaced with the same program keys is followed without a
  restart.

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
  the startup check against the genesis configuration, the configuration
  replaced through the proxy admin, withdrawn and set again, the bytes compared before
  a submission, a two-blob Batch published in two blob transactions, the
  index of it and its bitmap witness.
- `prover/tests/db.rs` runs against Postgres when `TEST_DATABASE_URL` is set.
- `prover/tests/spool.rs` (ignored) has `spool-prove` answer for a prover
  that dies.

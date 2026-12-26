# Metis prover service

The service watches Metis `L1Settlement`, proves Batches with the
[DA](guest/da.md), [signature](guest/signature.md), [range](guest/range.md)
and [aggregation](guest/aggregation.md) guests, and settles them with
`acceptRange`.

A Postgres `requests` table is the state machine. Every pass of the loop
derives from L1 what is still missing, so a restart needs no in-memory
state.

> **Not production-ready.**
>
> - It needs a Metis whose `L1Settlement` and node have the interface under
>   [What it needs from Metis](#what-it-needs-from-metis).
> - It has settled against this interface only on a devnet, in
>   [shrink mode](e2e.md#result). [Tests](#tests) lists what is covered.
> - L1 is scanned only up to the `safe` (or `finalized`) block. There is no
>   reorg rollback.
> - A node that recovered a height from DA cannot serve the signature proof
>   of that height's Batch, so that Batch is not settled.

## What it needs from Metis

- **The settlement.** `L1Settlement` with
  `acceptRange(proofConfigHash, SettlementClaim, bytes)` and an enabled
  proof configuration whose verifier is a
  [`MetisZirenVerifier`](../contracts/metis-verifier/) of the service's
  programs. [Settlement proof](settlement.md#acceptance) describes the
  claim, what the contract checks and how it builds the public values.
- **The node.** A Metis node with the replay RPC: `metis_getReplayInput`,
  `metis_getReplayWitness`, `metis_getReplayParent`, `metis_getReplayConfig`.
  - `metis_getReplayParent` gives the two openings of the parent's state
    that a range proof not starting at Genesis resumes from.
  - A height whose NORMAL candidate was rejected for its execution hash or
    its block size is replayed with that candidate's header. The node
    returns it as `candidateHeader`, but only for heights it installed since
    it started keeping them.
  - Signature proofs need the node's signed records (`record` of
    `metis_getReplayInput`). A node that recovered a height from DA has none
    (`record` is null). The signature request then fails with that reason
    and, after `MAX_ATTEMPTS` failures, is not asked again. Point
    `METIS_RPC` at a node that installed the heights with their signatures.
- **The Beacon node.** The standard Beacon API with the light-client
  endpoints: `light_client/bootstrap` for the history witness and
  `light_client/finality_update` for registering checkpoints. No debug
  endpoint and no historical state is read.

## Loop

Every `LOOP_INTERVAL` seconds, and as soon as a proof is made, after
refreshing its [lock](#one-service-per-settlement). While a transaction is on
its way the service looks at least every 4 seconds.

1. **Index L1** (`prover/src/l1.rs`): `BatchRegistered(batchID, manifest)`,
   `DAPublished(batchID, groupIndex)` and `HistoryRegistry`
   `CheckpointRegistered`, up to `L1_BLOCK_TAG`. A publication is the blob
   transaction that emitted `DAPublished`: its blobs are the Batch's from
   position `6 × groupIndex` on, and their versioned hashes are read
   from the transaction (`eth_getTransactionByHash`).
2. **Read the Accepted cursor** (`currentAnchor()`) and cancel requests it
   has settled.
3. **Plan the frontier.** Take registered Batches that:
   - are contiguous from the cursor (`startHeight`, `parentBlockId`);
   - have every blob position published: `publishedBitmap` is
     `(1 << N) - 1` for the `N = ceil(encodedLength / 130048)` blobs of the
     Manifest.

   Among Batches at the same height the one with the fewest blobs comes
   first. The frontier holds at most `MAX_SETTLEMENT_BATCHES` Batches. It
   stops before a Batch of another protocol version than the proof
   configuration's ([protocol versions](#protocol-versions)).

   The settlement checks only that a Batch is registered. Full publication
   is checked here and by the proof.
4. **Ask for proofs.** Per frontier Batch: one DA proof, one signature proof,
   and range proofs of at most `RANGE_PROOF_HEIGHTS` heights each.
5. **Ask for an aggregation** when one of these holds:
   - `MIN_SETTLEMENT_BATCHES` leading Batches have all their proofs;
   - `MAX_SETTLEMENT_DELAY` seconds have passed since the first Batch's
     proofs were complete;
   - the group ends at a Batch of another protocol version and cannot grow.

   The aggregation names the latest registered checkpoint, or
   `HISTORY_CHECKPOINT_ID` if set. If that checkpoint is older than the
   newest L1 source the range proofs used, the service registers a later
   one or waits for one ([history checkpoints](#history-checkpoints)).
6. **Prove** queued requests while fewer than `MAX_CONCURRENT_PROOFS` run,
   aggregations first. The input of one more request is built meanwhile, so
   that its proof starts when a slot is free. Each input is first checked natively (DA check,
   signature verification, range replay, aggregation), so a bad Batch never
   reaches the prover.
7. **Settle** the finished aggregation that starts at the cursor:
   - Build the public values the settlement will build, from the claim and
     the settlement's state (its anchor, its schedule commitment and the
     Batches' bitmaps). With a real backend, the proof must commit them,
     followed by the four words of the configuration's verifier.
   - Simulate `acceptRange(proofConfigHash, claim, proof)`, then send it.
   - In mock mode, first pin the pair `(values, keccak256(values))` on
     `DevelopmentProofFixtures`, which is the configuration's verifier
     there.

   Around the transaction:
   - A sent `acceptRange` without a receipt is waited for, for 10 minutes.
     Then it is replaced under the same nonce, at fees an eighth higher or
     the current estimate if that is more, so at most one is mined.
   - An aggregation that does not start at the cursor is cancelled.
   - A settlement that was mined and then left the chain in a
     reorganization is sent again once no node knows its transaction. While
     a node still does, the service waits.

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

Notes:

- Only the fourth row makes the service pass a Batch over.
- A node that cannot be reached, or that answers with an error that is not
  a revert, refuses nothing. The same proof is offered on the next pass.
  The same goes for a transaction that was mined and reverted: the next
  simulation decides.
- The 15 minutes start at the first refusal and end with a simulation that
  passes. They are kept in memory, so a restart starts them over.
- An aggregation is counted under its checkpoint, so a later checkpoint
  starts the count over.
- Requests are planned, counted and started under the four program keys,
  the configuration hash and the proof configuration. Upgrading a program
  therefore retires the old rows and their failure counts.
- An aggregation proof stored under another `AGGREGATION_PROOF_MODE` is
  cancelled when the service comes to send it, and asked for again.

### One service per settlement

One service runs per settlement contract and database. It holds a lock in
the database (`chain_locks`), owned by its process, and refreshes it every
ten seconds, however long a pass takes.

| Situation | What happens |
| --- | --- |
| A second service starts | It stops with "another prover holds the lock" |
| A service's lock was taken | It stops in its next pass |
| Stopped with SIGTERM or SIGINT | It releases the lock. The next one can start at once |
| Killed or crashed | The lock can be taken over after 30 seconds without a refresh. Start the next one that much later |

### Protocol versions

A service settles under one proof configuration (`PROOF_CONFIG_HASH`), and a
proof configuration has one protocol version. At start the service reads
the settlement's schedule up to that version, checks it against the
commitment the settlement holds for the version, and passes it to every
guest.

A Batch has one version: the settlement registers it only if its first and
last execution time have the same one. The frontier ends at the first Batch
of another version.

For the Batches from there on, run a second service with that version's
proof configuration, its own database and its own prover key. It settles
nothing while the cursor is below its first Batch, and continues from there
once the earlier service has settled its last Batch.

### History checkpoints

An aggregation is proven under one registered checkpoint that is not older
than the newest L1 source its range proofs used. When the latest registered
one is older, the service registers a new one (`REGISTER_CHECKPOINTS`, on by
default) the way Metis's `tools/genesis/register-checkpoint.mjs` does:

1. It reads `light_client/finality_update` of the Beacon node: an attested
   header, the finalized header and the branch between them.
2. It looks for the L1 block whose parent Beacon root (EIP-4788) is the
   attested header's root, scanning the Beacon roots contract by timestamp
   over the 8191 slots the contract keeps a root for. Until L1 holds that
   root, it waits.
3. If the checkpoint is not registered yet, it sends
   `registerFinalizedCheckpoint` from the prover's key. Registration is open
   to anyone, so the key needs no role for it, only gas.

Rules:

- The service does not wait for the range proofs to do this: once
  `MIN_SETTLEMENT_BATCHES` Batches are in the frontier it registers a
  checkpoint for the newest L1 source the Metis node names for them. The
  facts of the range proofs still decide which checkpoint is late enough.
- Nothing is sent while a settlement or its `prepare` is pending.
- A registered checkpoint is used once the index has it, under
  `L1_BLOCK_TAG`.
- If the registry registers checkpoints of another history version than the
  proof configuration takes, nothing is sent. The service logs it, and that
  configuration settles no more.
- With `REGISTER_CHECKPOINTS=false` the service waits for a checkpoint that
  someone else registers.

## Proofs of a settlement

| Proof | Per | Input | Commits |
| --- | --- | --- | --- |
| DA | Batch | The protocol schedule, `abi.encode(Manifest)`, the ordered blob versioned hashes, the blobs, a KZG commitment and proof per blob | The Batch, its heights, execution times and BlockIDs, its replay and obligations commitments, its blob count, the schedule commitment and protocol version |
| Signature | Batch | The protocol schedule, the 152-byte journal the Manifest gives, and per height the unsigned record, the keys, signatures and key-reveal sidecars of the node's signed record | The journal and the schedule commitment |
| Range | at most `RANGE_PROOF_HEIGHTS` heights of a Batch | The protocol schedule, the unsigned records and Witnesses, the start (Genesis, or the parent's headers and openings), and the Batch's replay accumulator and obligations commitment before the range | Both anchors, both commitments before and after, the History Facts digest, the configuration hash, the schedule commitment and protocol version |
| Aggregation | settlement | The settlement instance, the proof configuration hash, the public values of every sub-proof, the History Facts and the history witness. The sub-proofs are written in the order the guest verifies them: every DA proof, every signature proof, every range proof | The 28 words of the settlement's public values, then the three key commitments and the configuration hash |

The obligations commitment of a Batch starts at Metis's
`initial_auth_list_commitment(network, protocolVersion, startHeight, endHeight, parentBlockId)`.
A range that starts inside a Batch takes the commitment after the earlier
heights, folded from their records. The aggregation guest requires the
chain of a Batch's range proofs to end at the Manifest's
`authListCommitment`, which the DA proof and the signature journal also
commit.

## Data sources

| Data | From |
| --- | --- |
| Batches, publications and their blob hashes, checkpoints, Accepted cursor, the proof configuration and its verifier, the protocol schedule | L1 execution RPC (`L1_RPC`) |
| A checkpoint to register | Beacon API `/eth/v1/beacon/light_client/finality_update`, and the Beacon roots contract through `L1_RPC` |
| History witness | Beacon API and `L1_RPC`, see [Witness and cost](l1-anchor.md#witness-and-cost) |
| Blobs | Beacon API (`L1_BEACON_RPC`) `/eth/v1/beacon/blobs/{root}`; every blob's KZG commitment is recomputed and must hash to the wanted versioned hash |
| Signed and unsigned records, witnesses, execution headers, L1 History, published and pending L1 sources, parent openings, Genesis files | Metis node (`METIS_RPC`): `metis_getReplayInput`, `metis_getReplayWitness`, `metis_getReplayParent`, `metis_getReplayConfig` |

A range proof of heights `s..=e` resumes after `s - 1`:

- The result header, the execution header and the two state openings come
  from `metis_getReplayParent(s - 1)`.
- The Outbox checkpoint is the anchor on L1 when `s - 1` is the accepted
  height. Otherwise it is the post-state of a native replay from the
  accepted height.
- The History of a source still pending after `s - 1` (`pendingHistory`) is
  supplied again at `s`, when the record of `s` plans the same successor and
  has no History of its own.

Nothing from the node or the Beacon node is trusted. The programs check all
of it, natively here and again in the guests. For the history witness, the
aggregation check verifies every hash before a proof is asked for.

## Run

Before the first run:

- Clone with `--recurse-submodules`.
- Install the `zkm` Rust toolchain (Ziren's `cargo ziren install`) and
  clang, which `guest/build.sh` needs. The toolchain must be on rustc 1.100
  or later, because the range guest compiles Metis's `evm2` 1.0.0. Ziren's
  release `20260917` is rustc 1.94. Until a release is new enough, build a
  toolchain from rust 1.100 with Ziren's patches and select it with
  `ZKM_GUEST_TOOLCHAIN` (default `zkm`).
- Have a Postgres database. The service creates its tables.
- Have the settlement authorize the sender (`L1Settlement.setProver`).
- Have the settlement's upgrade owner approve a proof configuration whose
  verifier pins the four ELFs you built
  ([Changing the proof configuration](#changing-the-proof-configuration)),
  and give its hash as `PROOF_CONFIG_HASH`.

```sh
guest/build.sh da && guest/build.sh signature && guest/build.sh range && guest/build.sh aggregation
cp prover/.env.example .env   # fill in
cargo run --release -p metis-prover --bin prover
```

`PROVER_BACKEND` selects where proofs are made:

| Backend | Proofs |
| --- | --- |
| `mock` | None. Every guest is only executed, and the proofs are placeholders. On the same database, a service with another backend sees neither them nor their failures |
| `cpu`, `cuda` | Ziren SDK, in this process |
| `network` | A Ziren proving network. The service sets the programs up locally for their keys, sends each program with its input, and polls for the proof |
| `spool` | Another process, through a directory: the service writes each request under `SPOOL_DIR` and reads the proof back from there |

DA, signature and range proofs are compressed. `AGGREGATION_PROOF_MODE`
sets the kind of the aggregation proof: `groth16`, `plonk` or `shrink`
([shrink proofs](#shrink-proofs)).

Settings are environment variables (also read from `.env`) or flags
(`cargo run -p metis-prover --bin prover -- --help`):

| Setting | Default | |
| --- | --- | --- |
| `DATABASE_URL` | required | Postgres connection string |
| `L1_RPC` | required | L1 execution JSON-RPC |
| `L1_BEACON_RPC` | required | L1 Beacon REST API |
| `METIS_RPC` | required | Metis node JSON-RPC with the replay RPC |
| `SETTLEMENT_ADDRESS` | required | `L1Settlement` (the proxy) |
| `PROOF_CONFIG_HASH` | required | The proof configuration to settle under: a key of `L1Settlement.proofConfigs` |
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
| `RANGE_PROOF_HEIGHTS` | 10 | Most heights per range proof |
| `MIN_SETTLEMENT_BATCHES` | 1 | Settle once this many leading Batches are proven |
| `MAX_SETTLEMENT_BATCHES` | 64 | Most Batches per settlement, at most the settlement's `MAX_BATCHES` |
| `MAX_SETTLEMENT_DELAY` | 600 | Seconds after which fewer than the minimum are settled |
| `MAX_CONCURRENT_PROOFS` | 1 | Proofs made at once |
| `MAX_ATTEMPTS` | 6 | Counted failures before a request is not asked again |
| `LOOP_INTERVAL` | 30 | Most seconds between passes |
| `EXECUTION_GENESIS` | 0 | Execution height of Metis Genesis, part of the configuration hash |
| `HISTORY_CHECKPOINT_ID` | the latest registered | The history checkpoint to settle under |
| `REGISTER_CHECKPOINTS` | `true` | Register a finalized checkpoint when no registered one is late enough |

### Startup checks

In every mode the service reads the four ELFs, sets them up for their keys,
and logs as `programs set up` the range, DA and signature key commitments,
the aggregation key, the configuration hash and the proof configuration. It
stops if:

- the settlement has no proof configuration `PROOF_CONFIG_HASH`, or it is
  disabled;
- the settlement's upgrades do not give the schedule commitment it holds for
  the configuration's protocol version;
- the History registry registers checkpoints of another history version
  than the configuration takes;
- `MAX_SETTLEMENT_BATCHES` is more than the settlement's `MAX_BATCHES`;
- with a real backend, the configuration's verifier is not a
  `MetisZirenVerifier` of that hash, or any of its five values differs from
  the service's: a proof under other programs would be rejected.

Mock mode makes no proof and does not read the verifier's values.

### CUDA backend

Proves on a GPU through Ziren's GPU server (`zkm-gpu-server`). The service
sends it one request per proof and waits for the answer.

```sh
PROVER_BACKEND=cuda
CUDA_RUN_DOCKER=0                              # the server runs already
CUDA_ENDPOINT=http://127.0.0.1:50600/twirp/    # where it listens
```

- Without `CUDA_RUN_DOCKER=0` the SDK starts the server itself, in a Docker
  container. Without `CUDA_ENDPOINT` it expects the server on port 3000.
- The server must be of the same Ziren version as the service: its image
  is built for one.
- The server has no authentication. Publish it on the loopback, or behind
  a tunnel.
- The server makes the compressed proofs and, in shrink mode, shrinks the
  aggregation proof on the device. For Groth16 or PLONK it wraps the proof
  and the service finishes it on its own CPUs, with the circuit files under
  `~/.zkm/circuits`. The Ziren verifier on L1 must be the one of those
  files and of this Ziren version, or the proof is made and then refused.
- The server needs host memory as well as device memory: about 20 GB idle,
  and more with the size of the proof. With 80 GB it proved a Batch of 133
  blobs. The DA proof of a Batch of 256 blobs took 179 GB, and then failed
  for device memory on a 32 GB card ([run](e2e.md#a-full-batch)).
- `MAX_CONCURRENT_PROOFS` (default 1) is the number of requests the server
  is given at once. The service holds the input of one more in memory.

[`scripts/e2e/run.sh`](../scripts/e2e/run.sh) runs the service this way.

### Network backend

```sh
PROVER_BACKEND=network
ENDPOINT=https://...             # gRPC endpoint of the proving network
FLEET_TOKEN_FILE=/path/to/token  # user token, sent with every request
```

`NETWORK_PROOF_TIMEOUT_SECS` (unset: no limit) gives up on one proof, which
is then asked for again. It applies to the network, cpu, cuda and spool
backends. It does not bound the shrink of a network's compressed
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
  signature and range proofs go to the network inside the aggregation
  request, as its recursion inputs.

### Spool backend

For a machine whose GPUs are given only to scheduled jobs without network
access. The service runs where it can reach the nodes and the database, and
the job proves:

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
Groth16 or PLONK.

The proof is sent in two transactions. One would fit the gas limit, but at
204,126 bytes it is larger than the 131,072 bytes a node's transaction pool
takes.

### Steps

1. **Prove.** The result is a `CompactShrink<Keccak256Suite>` proof, the
   same whichever backend makes it:
   - cpu, cuda and spool backends use the SDK's shrink mode (a spooled
     request of kind `shrink`). With cuda, the GPU server shrinks.
   - a network makes a compressed proof, and the service shrinks it in its
     own process, on its CPUs.
2. **Verify** the shrink proof natively.
3. **Encode** it as the two packets of its wire profile, with derived
   sumchecks, and store them. Together they are the raw packet with one
   Merkle multiproof per queried oracle instead of a path per query.
4. **Send the first packet** (about 85 KB) to `prepare` of the shrink
   verifier, from the address that sends `acceptRange`. The verifier checks
   everything but the Merkle walks and keeps a hash for that address. The
   service skips this step when the verifier already holds that hash.
5. **Send `acceptRange`** with the four selector bytes of the shrink
   verifier followed by the second packet (about 121 KB), which names the
   sender of the first. Its size varies by a few KB with the query
   positions and stays under the pool's limit.

The selector is the start of the verifier's `VERIFIER_HASH()`, which depends
on the Ziren version and the build. The service reads it from the verifier
(the adapter's `verifier()`) each time it sends. `prepare` goes to the same
address.

### The verifier

The adapter of the proof configuration must name a shrink verifier built for
the service's Ziren version. The verifier pins the shrink key, the recursion
root and the proof's shape, which are the same for every program of a Ziren
version. It takes the program as `programVKey`, for which the adapter passes
its aggregation key. So one verifier is built per Ziren version, from one
shrink proof of any program.

With `SHRINK_EXPORT_DIR` set, the service leaves every shrink proof there as
`shrink.bin`, `application_vk.bin` and `public_values.bin`:

```sh
cargo run --release -p ziren-shrink-export --features machine --example export_fixture -- \
  replay $SHRINK_EXPORT_DIR $WORK/proof --derived
```

Then build and deploy from step 3 of
[the shrink verifier guide](shrink-verifier.md#3-build-the-verifier). The
verifier must be built to take a proof in two transactions, with zero runs
in the first packet (`split-merkle` and `split-zero-runs`, which
`scripts/build-native.py` sets). One built without them refuses `prepare`.

Order matters: deploy the verifier before the adapter that names it, and
have the configuration approved before the proof is made.

- Until a verifier is deployed where the service looks for one, the service
  sends nothing. The proof stays stored and is tried again on every pass.
- A verifier that reverts `prepare`, or a settlement that reverts
  `acceptRange`, is a refusal ([failures](#failures)). After 15 minutes of
  it the proof is given up and made again.

### Behaviour to know

- **Pending transactions.** A `prepare` that is not mined in ten minutes is
  replaced at higher fees, as `acceptRange` is. After a restart the service
  does not send one while a transaction of its address is pending, because
  `prepare` uses most of a block's gas. It waits for that transaction and
  replaces it after ten minutes.
- **Unexpected result.** If a mined `prepare` leaves another result with
  the verifier than the service expects, it is not sent again. The proof is
  failed, which counts against `MAX_ATTEMPTS`. Nothing else should use the
  sender's key with that verifier.
- **Same Ziren everywhere.** The native check uses the compact shrink key
  the service's own Ziren derives from setup, not the proof's. A proof from
  a prover of another Ziren build is refused when it is made, with both keys
  in the error. So the service and whatever proves for it (a spool prover, a
  GPU server) must run the same Ziren. The approved key is still the one the
  deployed verifier pins.
- **Spool.** A spool prover must know the `shrink` kind. An older one
  answers the request with an error.
- **Mock.** The shrink proof is a placeholder with no packet. As in the
  other modes, the values are pinned on the development verifier and no
  proof is sent.
- **Older stored proofs.** A proof stored before the two-packet format is
  cancelled and proven again. One stored before zero runs is still sent,
  because the verifier takes its first packet too.
- **Log.** The line `shrunk` carries the duration, the sizes of the two
  packets and the profile ID.

Measurements: [two transactions on a local node](../contracts/ziren-shrink-verifier/README.md#two-transactions),
[a Batch settled on a devnet](e2e.md#result). A GPU server with the device
compact shrink made an aggregation proof and shrank it in 14 s. An older
server shrinks on its own CPUs, which takes minutes.

## Changing the proof configuration

`L1Settlement` holds proof configurations by hash, and several can be
enabled at once. [Upgrades](upgrade.md) describes when a new one is needed
and the steps. For the service:

- It settles under `PROOF_CONFIG_HASH` only. A new configuration means a new
  value and a restart.
- At start it logs its values as `programs set up`. With a real backend it
  stops if they differ from the ones the configuration's verifier pins.
- Unsettled Batches are proven again. Requests are keyed by the program
  keys, the configuration hash and the proof configuration, so work done
  under another one is not reused.
- The configuration can be disabled under a running service
  (`disableProofConfig`). The service reads it when it sends a proof and
  sends nothing while it is disabled.
- A verifier cannot be replaced under a hash. The adapter is immutable and
  the settlement never reuses a hash.

## Database

Migrations in `prover/migrations/` run at startup:

- `01_init.sql`: the `requests` table, the L1 index and the lock.
- `02_claim_settlement.sql` adds the signature program's key to `requests`,
  replaces the `publications` table and clears the L1 index, which is then
  scanned again from `L1_START_BLOCK`.
- `03_batch_rejected.sql` adds `requests.batch_rejected`, which marks a
  failure that is the Batch's own.
- `04_lock_owner.sql` adds `chain_locks.owner`.
- `05_proof_config.sql` names the proof configuration in `requests`. Rows
  from before name none and are ignored.

A migration that ran is checked against its file at every start. If a file
changed since the database was made, make the database again.

## Tests

```sh
cargo test -p metis-prover   # CI runs the unit tests only: --lib
# With the database tests, and the L1 index part of the anvil test:
TEST_DATABASE_URL=postgres://... cargo test -p metis-prover
```

- `prover/tests/node.rs` serves a Metis history archive through a mock of
  the node's replay RPC and builds range and signature inputs from it.
  Ranges split at every height replay natively and chain to the whole
  Batch. A height without a signed record fails the signature input.
- `prover/tests/l1.rs` deploys Metis's compiled `L1Settlement` behind a
  transparent proxy, `HistoryRegistry` and `DevelopmentProofFixtures` on a
  local `anvil`. It needs `anvil`, `cast`, `forge` and the Metis checkout's
  `contracts/out` beside this repository, and says which is missing. It
  covers:
  - the startup reads;
  - a `MetisZirenVerifier` deployed, approved through the proxy admin and
    disabled;
  - a checkpoint registered against a stub of the Beacon roots contract;
  - a seven-blob Batch published in two groups;
  - the public values the service builds, accepted by a real `acceptRange`;
  - the index of all of it.
- `prover/tests/db.rs` runs against Postgres when `TEST_DATABASE_URL` is set.
- `prover/tests/spool.rs` (ignored) has `spool-prove` answer for a prover
  that dies.

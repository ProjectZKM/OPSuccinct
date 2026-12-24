# End-to-end run with real proofs

A record of settling Metis Batches on a local L1 devnet with real Ziren
proofs, made on a GPU and verified on chain by the Groth16 verifier or the
shrink verifier.

| Section | Date | What |
| --- | --- | --- |
| [Commands](#commands) | | How to start every part of a run, from the L1 to the settlement |
| [Under a proof configuration](#under-a-proof-configuration) | 2026-12-23, 2026-12-24 | The latest runs: shrink proofs against the current settlement |
| [The shrink mode of the service](#the-shrink-mode-of-the-service) | 2026-12-18 to 2026-12-23 | Earlier shrink runs and the packet measurements |
| [Result](#result) | 2026-12-10 | Three Groth16 settlements and the proof configuration cases, on an earlier settlement contract |
| [A full Batch](#a-full-batch) | 2026-12-10 | One Batch of 133 blobs |
| [Gas under Osaka](#gas-under-osaka) | 2026-12-09 | Groth16 gas on an Osaka node |

Where a case was run more than once, only the latest run is recorded. The
settlement contract changed between the runs:
[The settlement since](#the-settlement-since) maps the old names to the
current ones.

## Commands

[`scripts/e2e/run.sh`](../scripts/e2e/run.sh) settles one Batch (heights
1..=2) with a shrink proof on a local L1, as in
[the latest run](#under-a-proof-configuration):

```sh
export RUN=/path/outside/both/repositories   # everything the run writes
export METIS=/path/to/metis                  # the settlement branch
export VERIFIER_BUILD=/path/to/build          # or SHRINK_PROOF and SOLC, below

scripts/e2e/run.sh all
scripts/e2e/run.sh stop    # stops and removes what the run started
```

It is for a local devnet only. The keys are public test keys.

Requirements:

- Linux, Docker and an NVIDIA GPU for Ziren
- Go, Rust, Foundry, Node.js with pnpm, `jq` 1.7 or later (1.6 rewrites the
  large integers of Metis's files) and the AWS CLI
- Python 3.11 with [the verifier's requirements](shrink-verifier.md#1-set-up)
- solc 0.8.30
- The guest toolchain ([Run](prover.md#run)); name it in
  `ZKM_GUEST_TOOLCHAIN` when it is not `zkm`

### Stages

Stages can be run one at a time, for example `run.sh config prove settle`.
That is also how to continue after a failure, because each stage leaves what
the next one needs in `$RUN`. The exact commands are in the script.

| Stage | What it does |
| --- | --- |
| `build` | Builds the four guests, the prover service, `proof-config` and `export_fixture` |
| `l1` | Builds the Metis node, makes the L1 genesis and starts two geth and two Prysm nodes with one validator client: minimal preset, 2 s slots, Gloas from epoch 16. Ends when both have finalized a checkpoint |
| `contracts` | Deploys the Metis contracts, with a development verifier |
| `batch` | Makes heights 1..=5, starts the DA archive and publishes the Batch of 1..=2 |
| `node` | Starts an archive Metis node with the same history, which serves the prover |
| `gpu` | Starts `zkm-gpu-server` ([below](#the-gpu-server)) |
| `database` | Starts Postgres, unless `DATABASE_URL` names one |
| `verifier` | Deploys the shrink verifier of `VERIFIER_BUILD`. Without one, builds it from the saved shrink proof `SHRINK_PROOF`, of this Ziren version and of any program, with the solc 0.8.30 of `SOLC`: about 15 minutes |
| `config` | Prints the proof configuration with `proof-config`, deploys its `MetisZirenVerifier` over that shrink verifier, and approves it as the upgrade owner (`approveProofConfig`) |
| `prove` | Starts the service under that `PROOF_CONFIG_HASH` and waits for the shrink proof. The service registers the history checkpoint it needs |
| `settle` | Waits until the service has sent `prepare` and `acceptRange` and the settlement has accepted height 2 |

The shrink verifier is deployed before the first proof, because the adapter
pins it at deployment and the service starts only under an approved
configuration. It belongs to a Ziren version, not to a program, so a build
or a shrink proof from an earlier run can be reused. The other settings are
at the top of the script.

### The GPU server

`GPU` selects how the server is started. The server has no authentication,
so it listens only on the loopback of the GPU machine, on port 50600
(`GPU_PORT`).

| `GPU` | |
| --- | --- |
| `docker` (default) | A container on the card `GPU_DEVICE`. For a machine whose GPUs are yours to use |
| `fleet` | An application of zkm-fleet, which gives out the card. The first time it is added, to `FLEET_NAMESPACE`; after that it is only enabled. `stop` disables it and keeps its settings |
| `external` | It runs already, at `CUDA_ENDPOINT` |

With the fleet:

- `fleetctl` must reach the scheduler with an administrator's token. If
  that is only possible from another machine than the GPU's, run
  `GPU=fleet scripts/e2e/run.sh gpu` there and the rest with `GPU=external`.
- The fleet chooses the node, and the port is on that node's loopback. The
  service must run there or reach it through a tunnel.
- The fleet needs a health path that answers 200, but the server answers
  404 to everything except its RPC. So the container also runs
  [`gpu-front.pl`](../scripts/e2e/gpu-front.pl), which answers `/healthz`
  and passes every other connection to the server.

## The settlement since

The settlement contract has changed since the earlier runs. The record keeps
what was run, so read the names in it as of that day:

| In the record | Now |
| --- | --- |
| Named proof configurations, approved in turn, the previous one accepted in an overlap until it retires (`approveProofConfig`, `retireProofConfig`, `currentProofConfig`, `previousProofConfig`, `PROOF_CONFIG_NAME`) | Proof configurations by `proofConfigHash`, any number enabled at once. `approveProofConfig` adds one and `disableProofConfig` stops one for good. The service settles under its `PROOF_CONFIG_HASH` |
| `acceptRange(configName, claim, proof)` | `acceptRange(proofConfigHash, claim, proof)` |
| A claim that names the Batches by one commitment | A claim that lists the Batch IDs, at most 64, with their range of heights and execution times. The contract commits to the list |
| `rangeVerifier` as an immutable of the implementation, a Ziren verifier, so the real verifier needed a new implementation (step 4) | The verifier of a proof configuration is a `MetisZirenVerifier`, which calls the Ziren verifier |
| A proof configuration of five values in the settlement | The five values are immutables of that verifier, and the settlement holds its address, a protocol version and a history version |
| Public values that include the program keys | 28 words without them. The aggregation program commits the keys after those words, and the verifier appends its own |
| Blob coverage proven from the settlement's storage at the checkpoint's block (`eth_getProof`) | A commitment to the full bitmaps among the public values, which the settlement compares with the bitmaps it holds. No state proof, so no L1 node that keeps old state |
| Blobs published by offset; 126,976 bytes a blob; at most 133 blobs a Batch | Blobs published in groups of six; 130,048 bytes a blob; at most 256 blobs a Batch |
| Checkpoints registered by Metis's tools | Also by the service, when none is late enough |

[Settlement](settlement.md#proof-configuration) and [Upgrades](upgrade.md)
describe the current contract. Runs against it, all in shrink mode, are
under [Under a proof configuration](#under-a-proof-configuration). The run
before those, [Settled in two transactions](#settled-in-two-transactions),
used the previous interface: one unnamed proof configuration and
`acceptRange(claim, proof)`. For what no run covered, see
[Not covered](#not-covered).

## Result

Three settlements on one devnet, each through
`L1Settlement.acceptRange(configName, claim, proof)`. Three proof
configurations were approved in turn, all with the same five values and the
same implementation:

| | Settlement A | Settlement B | Settlement C |
| --- | --- | --- | --- |
| Batches | 1 (heights 1..=2) | 1 (height 3) | 2 (heights 4 and 5) |
| Proof configuration | 1, the current one | 2, the previous one, in its overlap | 3, the current one |
| Transaction status | Success | Success | Success |
| Gas used | 1,290,897 | 1,207,019 | 1,206,146 |
| Calldata | 804 bytes | 804 bytes | 804 bytes |
| `latestAcceptedHeight` after | 2 | 3 | 5 |

The calldata does not depend on the number of Batches: selector 4,
configuration name 32, claim 416, offset and length of the proof 64, Groth16
proof 260, padded to 288. The signed transaction (type 2) is 912 bytes.
Settlements B and C start their range proofs from the accepted height
(`metis_getReplayParent`).

That was the claim of the settlement at the time, which named the Batches by
one commitment. The claim now lists the Batch IDs, so the calldata grows by
32 bytes per Batch. No Groth16 settlement has been sent with the current
claim. The shrink runs have.

The gas is that of the devnet's fork, which is past Osaka
([Gas under Osaka](#gas-under-osaka)).

What was checked, in the order of the run:

| Case | Outcome |
| --- | --- |
| The node has no signed record of height 2 (`metis_getReplayInput` answered through a proxy that removes it), `MAX_ATTEMPTS=2` | The signature request fails twice with `the Metis node has no signed record of height 2 (it recovered the height without signatures), so the signatures of the Batch cannot be proven from this node`, then `request failed too often; not retrying`. Nothing is sent; `latestAcceptedHeight` stays 0 |
| Settlement A's call with one byte of the proof changed | Reverts with `InvalidRange` |
| Configuration 2 approved, configuration 1 to retire an hour later | Implementation and `settlementProfile()` unchanged |
| The service started under configuration 1 after that hour | Stops at start: `the settlement accepts no proof configuration named …: it was never approved, or has retired` |
| Configuration 3 approved, configuration 2 to retire two hours later; the service under configuration 2 | Warns `the proof configuration is being replaced: the settlement rejects proofs under it from this L1 timestamp`, and settles B |
| `retireProofConfig(configuration 2, now)`; the service started under it | Stops at start with the message above |
| Settlement C's call under configuration 2, under configuration 1, and under a name never approved | Each reverts with `InvalidRange` |
| The Accepted records of A, B and C given to Metis's `tools/da/accepted-evidence.mjs` (`accepted-demand`) with the route file of step 4 | `L1AcceptedFinalityVerifier.isAcceptedFinalized` goes from false to true for each |

The three calls of the last but one row, and the changed proof, are the
settlement's own calldata sent again as `eth_call` at the block before it,
from the prover's address, with the name or one proof byte replaced. The
unchanged calldata succeeds there.

Proving on one RTX 5090. Times are measured by the service, cycles are the
GPU server's. Its log does not name the request, so each cycle count was
matched to a proof by the order the service finished them, one at a time:

| Proof | Kind | Cycles | Time |
| --- | --- | --- | --- |
| DA, 1..=2 | compressed | 6,421,656 | 8 s |
| Signature, 1..=2 | compressed | 42,422,242 | 8 s |
| Range, 1..=2 | compressed | 74,154,941 | 10 s |
| Aggregation, A | Groth16 | 3,481,763 | 136 s |
| DA, 3, 4, 5 | compressed | 266,988,642, 6,029,359, 50,380,933 | 18 s, 6 s, 8 s |
| Signature, 3, 4, 5 | compressed | 35,794,866, 17,054,793, 48,724,533 | 6 s, 6 s, 8 s |
| Range, 3, 4, 5 | compressed | 522,427,783, 41,247,064, 150,127,616 | 30 s, 8 s, 16 s |
| Aggregation, B | Groth16 | 60,320,498 | 128 s |
| Aggregation, C | Groth16 | 63,786,652 | 80 s |

These Batches are small, one blob each. For a Batch filled to capacity see
[A full Batch](#a-full-batch).

The aggregations of B and C took about twenty times the cycles of A, with no
longer proving time. They were made when the L1 chain was about 4,700 blocks
long, against a few hundred for A. Whether that is the cause was not
investigated.

What differed from the plan:

- **The overlap ran out.** Settlement B was meant to be made under
  configuration 1 in its overlap. The service was stopped and started again
  within two minutes, the second one stopped with `another prover holds the
  lock for this settlement contract` (a stopped service leaves its lock for
  120 seconds), and the hour passed before this was noticed. Configuration 3
  was approved instead, which made configuration 2 the previous one.
- **Failures counted across a restart were not checked.** The restart meant
  to show it met the same lock.
- **The evidence tool needs the record's height.** Its demand file takes
  `height` next to `acceptedID`, `settlement`, `instance`, `network` and
  `blockNumber`.

## Setup

| Part | What ran |
| --- | --- |
| L1 | geth v1.17.11 and Prysm (`develop-minimal-6272efe`), two nodes each, minimal preset, 2 s slots, Gloas at slot 128 |
| Metis | Contracts and node of the settlement branch as it was that day; a standalone node serving the replay RPC, with the signed records |
| Prover service | `prover`, release build, `PROVER_BACKEND=spool`, `AGGREGATION_PROOF_MODE=groth16`, `L1_BLOCK_TAG=finalized` |
| Proofs | Ziren SDK v2.1.0 (`f3e69bb2`), `spool-prove --backend cuda --watch`, in a container of `ghcr.io/projectzkm/ziren-gpu:6e9bdda-6dfbec03` with one RTX 5090 and 10 CPUs |
| Verifier | `ZKMVerifierGroth16` of zkm-contracts v2.1.0, `VERIFIER_HASH` `0x54ee6d74…958f` |
| Database | Postgres 16 |

The service used the [spool backend](prover.md#run), so it ran on the host, where it reaches the nodes
and the database, and wrote each proof request to a directory shared with
the job ([Run](prover.md#run), `spool`).

## Steps

The steps of the run of 2026-12-10, with the contract of that day
([The settlement since](#the-settlement-since)).

1. **Devnet and first Batch.** Start the L1 devnet, deploy the Metis L1
   contracts in the development configuration, produce Metis heights 1..=5
   and publish the Batch of heights 1..=2.
2. **Metis node.** Replay the same history into a standalone node and serve
   `eth,net,web3,metis` over HTTP for the prover (`METIS_RPC`).
3. **Keys.** Start the service once with the name the configuration will
   get. It sets the four programs up, logs the five values, and stops
   because the settlement accepts no configuration of that name yet.
4. **Real verifier and first configuration.** The development deployment
   verifies with a fixture, and `rangeVerifier` is an immutable of the
   implementation. So, from the upgrade owner:
   - deploy `ZKMVerifierGroth16` (solc 0.8.20);
   - deploy a new `L1Settlement` implementation with the constructor
     arguments of the current one and the new verifier;
   - `ProxyAdmin.upgradeAndCall(proxy, implementation,
     approveProofConfig(name1, (aggregation key, range, DA and signature
     key commitments, rollup configuration hash), previousRetiresAt))`.

   After it `rangeVerifier()` is the new verifier, `currentProofConfig()` is
   `name1`, `previousProofConfig()` is the genesis one, and
   `settlementProfile()` and `settlementInstance()` are unchanged.

   Now none of this is needed: a proof configuration names its verifier,
   and `approveProofConfig` takes it without a new implementation
   ([Upgrades](upgrade.md)).
5. **Checkpoint.** Register a history checkpoint not older than the Batch's
   publications.
6. **GPU job.** In the job's container, start `zkm-gpu-server`, wait for its
   port, and run `spool-prove --backend cuda --watch <spool>` with
   `CUDA_RUN_DOCKER=0` and `CUDA_ENDPOINT=http://localhost:30000/twirp/`.
   The job mounts the spool directory and `~/.zkm/circuits`.
7. **Settlement A.** Start the service with `PROOF_CONFIG_NAME=name1` and
   `MIN_SETTLEMENT_BATCHES=1`. It proves DA, signature and range,
   aggregates, and sends `acceptRange`.
8. **Next configuration.** Stop the service and call
   `ProxyAdmin.upgradeAndCall(proxy, implementation,
   approveProofConfig(name2, the same five values, previousRetiresAt))` with
   the **same** implementation address. After it the implementation slot and
   `settlementProfile()` are unchanged, `currentProofConfig()` is `name2`,
   and `previousProofConfig()` is `name1` with that retirement time. The
   third configuration was approved the same way.
9. **Settlement B.** Publish the Batch of height 3 and start the service
   under the previous configuration. It warns that the configuration is
   being replaced, proves, and settles.
10. **Retirement and settlement C.**
    `upgradeAndCall(proxy, implementation, retireProofConfig(name, now))`
    for the previous configuration, publish the Batches of heights 4 and 5,
    and start the service under the current configuration with
    `MIN_SETTLEMENT_BATCHES=2`. It waits for a checkpoint not older than the
    last publication, aggregates the two and sends one `acceptRange`.
11. **Finality.** Register a checkpoint past each settlement and run
    `node tools/da/accepted-evidence.mjs <work> accepted-demand <acceptedID>`
    in the Metis tree for each Accepted record.

## A full Batch

An earlier devnet of the same day held one Batch filled to capacity: heights
1..=39, 133 blobs, published in full. The four programs were the same. The
settlement of that devnet took its program values from a separate contract
in front of the verifier and no configuration name, which changes the
`acceptRange` call but no proof. The service split the Batch into one DA
proof, one signature proof and four range proofs, the last three resuming
inside the Batch (`RANGE_PROOF_HEIGHTS=10`), and settled it:

| Proof | Kind | Cycles | Time |
| --- | --- | --- | --- |
| DA, heights 1..=39, 133 blobs | compressed | 568,964,207 | 108 s, the first proof after the GPU server started |
| Signature, 1..=39 | compressed | 1,370,926,321 | 70 s |
| Range, 1..=10 | compressed | 396,470,171 | 32 s |
| Range, 11..=20, resumed after 10 | compressed | 399,195,501 | 32 s |
| Range, 21..=30, resumed after 20 | compressed | 1,172,214,893 | 90 s |
| Range, 31..=39, resumed after 30 | compressed | 1,020,685,555 | 80 s |
| Aggregation of 1 Batch in 4 ranges | Groth16 | 11,044,318 | 138 s |

`acceptRange` succeeded with 1,284,461 gas and 772 bytes of calldata, without
the configuration name, and `latestAcceptedHeight` moved to 39. The cycle
counts were matched to the proofs as in [Result](#result); the times agree
with that order.

- **The signature proof is the largest.** It is one proof for the Batch and
  cannot be split across cards: the aggregation takes one signature proof per
  Batch.
- **The DA proof was expensive.** Most of its cycles were in decoding the
  records, not in the blob checks. That has since been reduced: the same
  Batch now runs 336 million cycles in the executor
  ([DA guest, Cost](guest/da.md#cost)).
- **Device memory.** The highest memory in use the GPU server logged was
  about 24 GB of the card's 32 GB. It logged `CUDA Error out of memory`
  twice, in one second, each followed by a 4608 MiB block served as two of
  2304 MiB; every proof completed.
- **Checkpoints.** The aggregation's input was unavailable three times: the
  devnet's geth no longer served `eth_getProof` at the checkpoint's block.
  A later checkpoint was registered each time, and the fourth was used.

## What the run needed

- **A bucket made by hand.** Metis's archive fixture creates the DA archive
  bucket with `curl --aws-sigv4`. curl 7.81 does not send the
  `x-amz-content-sha256` header the archive server requires, so the fixture
  timed out. The bucket was made with the AWS CLI and
  `METIS_DA_ARCHIVE_CONFIG` set, which is what the script does now.
- **Port of the GPU server.** In this image `zkm-gpu-server` listens on
  30000, not on the 3000 the SDK assumes without `CUDA_ENDPOINT`.
- **L1 state at the checkpoint.** The service reads the Batch's publications
  with `eth_getProof` at the checkpoint's execution block. The devnet's geth
  serves state for about the last 128 blocks, here about four minutes. A
  checkpoint older than that makes the aggregation's input unavailable; the
  service keeps asking and goes on when a later checkpoint is registered.
  The programs no longer read that state
  ([The settlement since](#the-settlement-since)).

## Not covered

By the run of 2026-12-10:

- The bridges after a configuration is approved; of
  `L1AcceptedFinalityVerifier` only the authentication of Accepted records.
- A proof under a configuration that is still in its overlap when the next
  one is approved. Metis's contract tests cover the configurations.
- The count of a request's failures kept across a restart of the service.

By any run:

- A full Batch settled through the current `acceptRange`.
- Several Batches of several ranges each in one settlement.
- A PLONK aggregation proof.
- A multisig or timelock as upgrade owner with the real verifier.
- reth as the L1 execution node.
- The proving network backend.
- A Groth16 or PLONK settlement against the settlement contract as it is
  now, and one of several Batches.
- A protocol upgrade: two services, one per version.
- A proof under a disabled configuration, with a real proof. Metis's
  contract tests and this repository's `settlement_on_anvil` cover it
  without one.

## Gas under Osaka

Measured on 2026-12-09, with three programs (no signature program) and
signed records in the Blobs, on the settlement of a full Batch made then.
It was not measured again.

The devnet's execution chain is past Osaka: its blocks carry a block access
list (`blockAccessListHash`). The gas figures of this record are that fork's
and are not what the same transactions cost under Osaka's schedule.

The full Batch's settlement was sent again on a local Osaka node (Anvil,
with the 16,777,216-gas transaction cap) holding the settlement's state of
the block before it: the same claim and Groth16 proof, with a
`ZKMVerifierGateway` as `rangeVerifier` routing to the same
`ZKMVerifierGroth16`. It used **507,750 gas**, against 1,288,193 on the
devnet. The contract built the same 960 bytes of public values as the proof
commits.

## The shrink mode of the service

A run of 2026-12-18 proved one Batch (heights 1..=2) on a devnet with the
service in `AGGREGATION_PROOF_MODE=shrink` and simulated its settlement;
the transaction was not sent. [A run of 2026-12-23](#settled-in-two-transactions)
sent it. Both are against the settlement before the current one: one proof
configuration that holds the verifier, `acceptRange(claim, proof)`, and a
claim that lists the Batch IDs.

- The L1 was geth, on a fork past Osaka.
- Ziren was `8744c02d` with the query indices of the verification handed
  out, and the GPU server was built from the GPU prover's `48bf9117`.
- The shrink verifier was not built for this run. It is one for the Ziren
  version, built beforehand from another aggregation proof, and it took this
  one. `setProgramKeys` put it into the proof configuration with the four
  program keys, and the implementation stayed.
- The service of this run submitted the depth-first packet: the raw packet
  with one Merkle multiproof for each queried oracle in place of a path for
  each query. It now sends the same proof in two packets.

| Proof | Kind | Time |
| --- | --- | --- |
| DA | compressed | 360 s on 48 CPU threads, before the GPU job was there |
| Signature | compressed | 8 s |
| Range, 1..=2 | compressed | 118 s, with the wait for the GPU job to start |
| Aggregation | compressed, then shrunk | 14 s |

The raw packet is 246,750 bytes (22,606 field elements and 4,884 hashes),
with derived sumchecks; the depth-first packet of the same proof is 204,126
bytes. The verifier's 37 contracts took 927,333,089 gas to deploy: that L1
prices contract creation after its last fork far above earlier ones.

| Call | Packet | Calldata | Gas used | Smallest gas limit that succeeds |
| --- | --- | --- | --- | --- |
| `verify` on the verifier alone | raw | 246,884 B | 15,815,576 | about 15,815,700 |
| `verify` on the verifier alone | depth-first | 204,260 B | 14,779,537 | about 14,903,000 |
| `acceptRange`, as the service sends it | depth-first | 204,740 B | 16,088,579 | about 16,292,700 |

The gas used is from `eth_simulateV1`; the smallest limit is searched with
`eth_call`.

`acceptRange` fits the 16,777,216 gas a transaction may use: the smallest
limit it succeeds with is 484,492 below the cap. With the raw packet it did
not: a run of 2026-12-17 needed a limit 159,123 above the cap. The limit
exceeds the gas used because every call on the way to the verification
keeps a 64th of the gas back.

**The settlement was not sent.** The signed transaction is 204,850 bytes,
and geth's transaction pool takes at most 131,072 bytes a transaction and
refuses this one before it runs (`oversized data`). The service has since
been changed to send a shrink proof in
[two transactions](prover.md#shrink-proofs), which
[the next run](#settled-in-two-transactions) sent.

The two transactions were measured with this proof on the verifier alone
(2026-12-21), on a local node past Osaka with the gas cap and a verifier
built to take them:

| Call | Packet | Calldata | Gas used |
| --- | --- | --- | --- |
| `verify`, one transaction | 204,126 B | 204,260 B | 14,773,012 |
| `prepare` | 90,654 B | 90,788 B | 12,364,158 |
| `verify` of the second packet | 121,342 B | 121,476 B | 4,857,450 |

- Both fit the pool. Together they use about 2,450,000 gas more than one
  transaction: the second runs for 793,145 gas and pays the calldata floor
  of EIP-7623.
- The second packet is refused before `prepare` and taken after it.
- The first packet has one size here. The service now shortens its long runs
  of zero fields, which makes this one 85,380 bytes and never adds more than
  2 to it. The second varies with the positions the
  queries fall on: over 200,000 random draws for this proof's shape it was
  117,406 to 124,062 bytes, and it cannot exceed 125,150.
- The second packet inside `acceptRange`, with the claim and the selector,
  was measured in [the next run](#settled-in-two-transactions).

These are the gas figures of the devnet's fork. On a local Osaka node the
same verifier's `verify` uses 15,323,050 gas with the raw packet of an
aggregation proof and 14,771,324 with the depth-first one; `acceptRange` was
not run there.

### Settled in two transactions

A run of 2026-12-23 proved one Batch (heights 1..=2) on a new devnet and
settled it: `latestAcceptedHeight` went from 0 to 2. The service sent both
transactions itself.

| Transaction | Packet | Calldata | Gas used |
| --- | --- | --- | --- |
| `prepare` on the shrink verifier | 85,380 B, mode 7 (zero runs) | 85,540 B | 12,437,677 |
| `acceptRange` on the settlement | 120,286 B, mode 6 | 120,900 B | 7,752,600 |

Both are under the 16,777,216 gas and the pool's 131,072 bytes. The gas is
that of the devnet's fork, past Osaka, and not what a mainnet transaction
costs.

- The service ran with `PROVER_BACKEND=cuda`, against `zkm-gpu-server` of
  `ghcr.io/projectzkm/ziren-gpu:28a4b3e-ee571871` with one RTX 5090 and 16
  CPUs. Ziren was `82f394b1`.
- The verifier was built from the shrink proof of another program, a small
  Fibonacci guest, made on the same GPU server. `setProgramKeys` put it into
  the proof configuration with the four program keys. Its 37 contracts took
  927,333,089 gas to deploy.

| Proof | Kind | Time |
| --- | --- | --- |
| DA | compressed | 5 s |
| Range, 1..=2 | compressed | 10 s |
| Signature | compressed | 5 s |
| Aggregation | shrink | 15 s, the second attempt |

- **The first aggregation attempt failed.** The GPU server's process for the
  shrink had ended with SIGTERM before the request reached it (`Broken
  pipe`). The service asked again and the server started a new one. Why it
  ended was not established; it was not out of memory.
- **A build plan is of one Ziren version.** `build-native.py --plan` refused
  the plan of the verifier for the earlier version, so the boundaries were
  computed again.

### Under a proof configuration

A run of 2026-12-23, after the one above, against Metis `main`'s settlement
with [`scripts/e2e/run.sh`](../scripts/e2e/run.sh): one Batch (heights
1..=2) on a new devnet, `latestAcceptedHeight` from 0 to 2.

- The shrink verifier was deployed first, from the build of the run above
  (the same Ziren, `82f394b1`).
- `proof-config` printed the configuration, `Deploy.s.sol` deployed its
  `MetisZirenVerifier` over that shrink verifier, and the upgrade owner
  approved it with `approveProofConfig` for protocol version 1 and History
  version 1.
- The service started under that `PROOF_CONFIG_HASH`, with
  `PROVER_BACKEND=cuda` against the same GPU server image on one RTX 5090.
- No checkpoint was registered by hand: the service registered the
  finalized one (slot 304) from the Beacon node's light-client finality
  update, 65 seconds after its start, and settled under it.

| Transaction | Packet | Gas used |
| --- | --- | --- |
| `prepare` on the shrink verifier | 85,380 B | 12,439,414 |
| `acceptRange` on the settlement, through the adapter | 122,590 B | 7,904,152 |

The second packet carries 1,024 bytes of public values where the run above
carried 992. `acceptRange` now builds the publication commitment and calls
the adapter, which calls the shrink verifier.

| Proof | Kind | Time |
| --- | --- | --- |
| DA | compressed | 25 s, the first request of the server |
| Range, 1..=2 | compressed | 11 s |
| Signature | compressed | 5 s |
| Aggregation | shrink | 14 s |

From the service's start to the accepted settlement: 2 minutes 35 seconds.

What the devnet of Metis `main` changed for the script:

- **Creations cost state gas after the devnet's Gloas fork** (epoch 16, 256
  seconds in). A 20 KB kernel of the shrink verifier took 31 million gas,
  above the 16,777,216 a transaction may ask for before the fork. The script
  lets `cast` estimate. `forge script` estimates with its own EVM, without
  state gas, so the adapter's deployment is given 20 times its estimate.
- **A creation that straddles the fork fails.** One estimated before the
  fork and mined after it runs out of gas. The script estimates and sends it
  again.
- **The DA archive configuration is one object**, not a list.

#### With the current programs

A run of 2026-12-24, same script and settlement: one Batch (heights 1..=2),
`latestAcceptedHeight` from 0 to 2. The guests were rebuilt on Ziren
`a9322c28` and Metis `3ca58cbf`, with the `ethereum_ssz` patch
([DA guest, Cost](guest/da.md#cost)).

- The shrink verifier build of the earlier runs was reused. Ziren's circuits
  did not change between `82f394b1` and `a9322c28`, so the verifier accepted
  the new proofs.
- The adapter was deployed and approved again, because the program keys
  changed.
- The service registered the checkpoint of slot 320 itself.

| Transaction | Packet | Gas used |
| --- | --- | --- |
| `prepare` on the shrink verifier | 85,380 B | 12,434,189 |
| `acceptRange` on the settlement, through the adapter | 121,406 B | 7,828,376 |

| Proof | Kind | Time |
| --- | --- | --- |
| DA | compressed | 21 s, the first request of the server |
| Range, 1..=2 | compressed | 10 s |
| Signature | compressed | 5 s |
| Aggregation | shrink | 14 s |

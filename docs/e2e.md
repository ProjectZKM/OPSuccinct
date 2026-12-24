# End-to-end run with real proofs

A record of settling Metis Batches on a local L1 devnet with real Ziren
proofs: made on a GPU, shrunk, and verified on chain by the shrink verifier.

- [Setup](#setup): what ran.
- [Commands](#commands): how to start every part of a run, from the L1 to
  the settlement.
- [Result](#result): what was settled and what it cost.
- [Not covered](#not-covered): what no run did.

## Setup

| Part | What ran |
| --- | --- |
| L1 | Two geth and two Prysm nodes with one validator client: minimal preset, 2 s slots, Gloas from epoch 16 |
| Metis | Contracts and node of the settlement branch. An archive node serves the replay RPC, with the signed records |
| Prover service | `prover`, release build, `PROVER_BACKEND=cuda`, `AGGREGATION_PROOF_MODE=shrink` |
| Proofs | `zkm-gpu-server` of `ghcr.io/projectzkm/ziren-gpu:28a4b3e-ee571871` on one RTX 5090 |
| Verifier | The [shrink verifier](shrink-verifier.md), behind the `MetisZirenVerifier` of the proof configuration |
| Database | Postgres 16 |

The service runs on the host, where it reaches the nodes, the database and
the GPU server.

## Commands

[`scripts/e2e/run.sh`](../scripts/e2e/run.sh) settles one Batch (heights
1..=2) with a shrink proof on a local L1, as in [Result](#result):

```sh
export RUN=/path/outside/both/repositories   # everything the run writes
export METIS=/path/to/metis                  # the settlement branch
export VERIFIER_BUILD=/path/to/build         # or SHRINK_PROOF and SOLC, below

scripts/e2e/run.sh all
scripts/e2e/run.sh stop    # stops and removes what the run started
```

It is for a local devnet only. The keys are public test keys.

`BATCH=full` settles one Batch filled to capacity instead: 256 blobs, or
133 with `BATCH_BLOBS=133`. Its records do not compress.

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
| `batch` | Makes heights 1..=5, starts the DA archive and publishes the Batch of 1..=2. With `BATCH=full`, makes and publishes the full Batch |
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

## Result

Runs of 2026-12-24.

### Two settlements on one devnet

`scripts/e2e/run.sh all` settled the first Batch. Two more Batches were then
published and settled together.

| | Settlement 1 | Settlement 2 |
| --- | --- | --- |
| Batches | 1 (heights 1..=2) | 2 (heights 3..=4 and 5) |
| Range proofs | 1 | 3, one a height (`RANGE_PROOF_HEIGHTS=1`) |
| `prepare`, gas used | 12,451,592 | 12,344,082 |
| `acceptRange`, gas used | 7,848,856 | 7,752,600 |
| First packet | 85,380 B | 85,380 B |
| Second packet | 121,726 B | 120,190 B |
| `latestAcceptedHeight` after | 2 | 5 |

Both transactions are under the 16,777,216 gas a transaction may use and
the 131,072 bytes a transaction pool takes. The gas is that of the devnet's
fork, which is past Osaka, and not what a mainnet transaction costs.

How settlement 1 went:

1. The shrink verifier was deployed from a build made earlier for this Ziren
   version.
2. `proof-config` printed the configuration. `Deploy.s.sol` deployed its
   `MetisZirenVerifier` over that shrink verifier, and the upgrade owner
   approved it with `approveProofConfig` for protocol version 1 and History
   version 1.
3. The service started under that `PROOF_CONFIG_HASH`. It registered the
   history checkpoint it needed (slot 176) from the Beacon node's
   light-client finality update.
4. The service proved the Batch and sent the two transactions.

For settlement 2 the service was started with `MIN_SETTLEMENT_BATCHES=2`.
Its range proofs start from the accepted height (`metis_getReplayParent`).

| Proof | Kind | Time |
| --- | --- | --- |
| DA, 1..=2 | compressed | 28 s, the first request of the server |
| Range, 1..=2 | compressed | 12 s |
| Signature, 1..=2 | compressed | 6 s |
| Aggregation, settlement 1 | shrink | 13 s |
| DA, 3..=4 and 5 | compressed | 8 s, 8 s |
| Range, 3, 4, 5 | compressed | 10 s, 6 s, 16 s |
| Signature, 3..=4 and 5 | compressed | 6 s, 5 s |
| Aggregation, settlement 2 | shrink | 13 s, the second attempt |

The first aggregation attempt of settlement 2 failed in the GPU server's
compact shrink (`Broken pipe`). The service asked again and it succeeded.
The cause was not established.

### Cases

| Case | Outcome |
| --- | --- |
| The node has no signed record of height 3 (`metis_getReplayInput` answered through a proxy that removes it), `MAX_ATTEMPTS=2` | The signature request fails twice with `the Metis node has no signed record of height 3 (it recovered the height without signatures), so the signatures of the Batch cannot be proven from this node`, then `request failed too often; not retrying`. Nothing is sent |
| Settlement 2's `acceptRange` call again, unchanged | Succeeds |
| The same call with one byte of the proof changed | Reverts with `InvalidRange` |
| The same call under a configuration hash never approved | Reverts with `InvalidRange` |
| The same call with the configuration's enabled flag cleared | Reverts with `InvalidRange` |
| `disableProofConfig`, then the service started under that configuration | Stops at start: `the proof configuration … of the settlement is disabled` |

The four calls are `eth_call`s at the block before settlement 2's
`acceptRange`, after its `prepare`, from the prover's address. The flag is
cleared with a state override of that call.

### A full Batch

`BATCH=full BATCH_BLOBS=133 scripts/e2e/run.sh all`, on a new devnet: one
Batch of heights 1..=39 in 133 blobs, `latestAcceptedHeight` from 0 to 39.
The service split it into four range proofs (`RANGE_PROOF_HEIGHTS=10`).

| Transaction | Packet | Gas used |
| --- | --- | --- |
| `prepare` on the shrink verifier | 85,380 B | 12,429,010 |
| `acceptRange` on the settlement, through the adapter | 121,534 B | 7,836,568 |

The gas and the packets are those of a small Batch: neither depends on the
size of the Batch.

| Proof | Kind | Time |
| --- | --- | --- |
| DA, 1..=39, 133 blobs | compressed | 64 s, the first request of the server |
| Signature, 1..=39 | compressed | 70 s |
| Range, 1..=10 | compressed | 36 s |
| Range, 11..=20 | compressed | 34 s |
| Range, 21..=30 | compressed | 80 s, the second attempt |
| Range, 31..=39 | compressed | 99 s, the second attempt |
| Aggregation of 1 Batch in 4 ranges | shrink | 14 s |

From the service's start to the accepted settlement: about 10 minutes.

- **The GPU server ran out of host memory once.** Its container was
  limited to 80 GB of host memory, and the kernel killed the server at that
  limit while the last two range proofs were asked for. It started again
  and the service asked again. Device memory was not the cause: the server
  logged `CUDA Error out of memory` and recovered each time.
- **A Batch of 256 blobs was not proven.** The same server was killed at
  the same 80 GB on every attempt of the DA proof. Two server processes
  were resident then, of 20 to 45 GB each. The machine had too little free
  memory to raise the limit, so whether more memory is enough was not
  tried.
- **One devnet lost its second L1 node.** In an earlier attempt that node's
  Prysm stopped at the Gloas fork block (`Failed to fetch data column
  sidecars`), and Metis's publisher stopped after 126 of the 133 blobs with
  `state not available`. The next devnet did not show it.

## What the devnet needs

- **Creations cost state gas after the devnet's Gloas fork** (epoch 16, 256
  seconds in). A 20 KB kernel of the shrink verifier takes 31 million gas,
  above the 16,777,216 a transaction may ask for before the fork. The script
  lets `cast` estimate. `forge script` estimates with its own EVM, without
  state gas, so the adapter's deployment is given 20 times its estimate.
- **A creation that straddles the fork fails.** One estimated before the
  fork and mined after it runs out of gas. The script estimates and sends it
  again.
- **The archive bucket is made with the AWS CLI.** Metis's archive fixture
  uses `curl --aws-sigv4`, and curl 7.81 does not send the
  `x-amz-content-sha256` header the archive server requires.
- **`jq` 1.7 or later.** 1.6 rewrites the large integers of Metis's files.

## Not covered

- A Batch of 256 blobs ([A full Batch](#a-full-batch)).
- Two proof configurations enabled at once. Metis's contract tests and this
  repository's `settlement_on_anvil` cover it without a real proof.
- A protocol upgrade: two services, one per version.
- A Groth16 or PLONK aggregation proof.
- The proving network backend.
- A multisig or timelock as upgrade owner.
- reth as the L1 execution node.

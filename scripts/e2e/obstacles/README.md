# Obstacles the service gets past

Three cases in which the prover service once stayed on a Batch, or held other
proofs up. `run.sh` builds each on a local L1 and checks, with real proofs,
that the service settles through it.

```sh
RUN=/path/to/run METIS=/path/to/metis VERIFIER_BUILD=/path/to/build \
  scripts/e2e/obstacles/run.sh all
scripts/e2e/obstacles/run.sh stop
```

It takes the settings of [`../run.sh`](../run.sh) and needs what that script
needs, with the small Batch. A run takes about forty minutes.

## The cases

| Step | Obstacle | What the service does |
| --- | --- | --- |
| `unsigned` | A Batch of heights 1..=2 that the network did not sign is registered before the signed Batch of the same heights | Proves its DA, refuses its signatures twice (`MAX_ATTEMPTS=2`), passes it over and proves the signed Batch |
| `checkpoint` | The first Batch is proven and needs a history checkpoint, and the Beacon node gives no finality update | Logs the failed registration every pass and proves the second Batch (heights 3..=4) meanwhile. With the update back it registers the checkpoint and settles both |
| `version` | A Batch with execution times of the next protocol version is registered before the network's Batch of height 5 | Leaves that Batch to a service of the next version and settles the network's Batch |

`setup` and `upgrade` prepare them:

- `setup` starts the devnet and publishes the unsigned Batch, then the
  network's Batches through heights 2 and 4. Nothing is settled yet.
- `upgrade` approves a proof configuration for the next protocol version,
  schedules that version an hour ahead, and publishes the Batch of that
  version and then the network's Batch of height 5.

The steps run in this order on one devnet, and one service runs through the
three cases. The order is fixed. The unsigned Batch must share its parent
with the signed one, which only the genesis gives. And the history of the
devnet is written at once, so only the first settlement needs a new
checkpoint.

## How each obstacle is built

**The unsigned Batch.** The devnet's history comes from Metis's
`TestMixedHistory`. With `METIS_MIXED_FEE_FIXTURE=1` the test adds a
transaction at height 1, so a second run from the same genesis gives another
chain. Its heights 1..=2 are built into a Batch with Metis's own tools and
published first. The records in its blobs are consistent, so the DA check
accepts the Batch. Only the node's signed records tell it apart.

A Batch whose Manifest alone was changed would not do: the DA check refuses
it, which always passed a Batch over.

**No finality update.** [`beacon-proxy.py`](beacon-proxy.py) stands between
the service and the Beacon node. While the file `beacon-failing` exists in
`RUN`, it answers the light-client finality update with 503 and passes every
other request on. The step removes the file once the second Batch is proven.

**The Batch of another version.** `publishDA` checks only that both execution
times of a Manifest fall in one version. The step sends a Manifest for
height 5 with times after the scheduled upgrade, with `cast` and a blob that
is not a Batch. The settlement's owner sends it, as a DA publisher of its
own.

## What the run checks

Each step fails unless the service's log and the settlement show the
following:

| Step | Check |
| --- | --- |
| `unsigned` | The log names the unsigned Batch as passed over, for a signature journal that differs from the Batch's. A signature proof follows, which only the signed Batch gets |
| `checkpoint` | A registration failed. The three proofs of the second Batch were made after that, while nothing was accepted and no checkpoint was registered. Then height 4 is accepted |
| `version` | The log names the Batch of the next version as left to another service. Then height 5 is accepted |

## Files

| File | What |
| --- | --- |
| `run.sh` | The steps. It sources `../run.sh` for the stages and helpers of the devnet |
| `beacon-proxy.py` | The proxy in front of the Beacon node |

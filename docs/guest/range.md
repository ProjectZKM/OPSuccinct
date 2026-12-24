# Metis range guest

Ziren proof that replaying the unsigned records of consecutive heights of one
Batch, from an accepted state, gives a post-state.
It runs the Metis state transition (`metis-execution-stf` `StateReplay`): the
consensus transition, the EVM execution of NORMAL blocks, and the L1 source
updates (an L1 source is the L1 anchor of
[L1 anchor authentication](../l1-anchor.md)). It checks no signature: it commits the signature obligations of the
heights it replayed, which the [signature guest](signature.md) proves signed.
It commits `RangePublicValues` for the [aggregation guest](aggregation.md).

> **Not production-ready.**
>
> - The workspace `Cargo.toml` and every `guest/*/Cargo.toml` patch the Metis crates to the multi-Batch
>   settlement branch (`feat/multi-batch-settlement-v2` of
>   `felicityin/metis`), which Metis `main` does not hold yet.
> - A range proof does not show that its L1 sources are finalized, nor that
>   its records are signed. It is sound only with the aggregation guest, which
>   authenticates the sources under a registered checkpoint (see
>   [L1 anchor authentication](../l1-anchor.md)) and requires a
>   signature proof of the same obligations.

| Part | Where |
| --- | --- |
| Input, replay and public values | [`crates/range`](../../crates/range/src/lib.rs) |
| Inputs from a Metis history archive | [`crates/range/src/archive.rs`](../../crates/range/src/archive.rs) (feature `archive`) |
| Guest entrypoint | [`src/main.rs`](../../guest/range/src/main.rs) |
| Execution in the Ziren executor | [`host`](../../host/bin/execute_range.rs) `execute-range` |

## Where a range starts

- **Genesis.** `StateParent::from_witness_genesis_with` checks the Genesis
  head against the network identity and takes the first L1 source from its
  evidence.
- **An accepted parent H > 0.** Metis `StateParent::from_approved` takes the
  parent state as approved by its caller. The guest has no such caller, so
  `approve_parent` first authenticates that state against the parent:
  - the head, from the parent's SSZ result header; its BlockID is committed in
    `parent`, which aggregation links to the Batch's `parentBlockId`;
  - the execution height and state root, from the execution header that the
    parent header names by hash;
  - the published L1 source, from the `L1_ANCHOR` leaf of the parent CL state
    (an SMT opening against the parent consensus root);
  - the storage root of `L1Origin` and whether that source is already
    projected, from the account and its latest record in the parent execution
    state (MPT openings against the parent execution root);
  - the Outbox checkpoint, taken as given and committed in `parent`, where
    aggregation checks it against the previous range proof's `post`.

  A pending L1 source (supplied but not yet published) is not carried over.
  The first height that needs it gets its History again.

## What it checks

Each record and witness is checked against the parent head
(`StateReplay::advance`): height, parent, network and protocol version, the
validator and the winning sequencer as the parent state binds them, the
auction, the selection and the result. What remains are the signatures. The
replay returns the roots of the obligations it derived from those roles: the
winning Bid by the sequencer's key, the block by the validator's key, and
the key-reveal proofs of possession.
The replay folds them with Metis `append_auth_height(auth, height, roots)`,
from the `authBefore` the guest is given.

The protocol version is pinned by the schedule the range is given: the
replay reads a record under the rules of the version the schedule gives at
the record's execution time, and rejects a record that names another. The
program commits the commitment to that schedule and its last version;
`L1Settlement` supplies the commitment it holds for the version of the
settlement, so a proof under another schedule does not settle
([protocol versions](../settlement.md#protocol-versions)).

The Outbox checkpoint of the post-state is committed as the replay gives it.
The program does not compare its domain with a configured one:
`acceptRange` requires a present Outbox to be of the settlement's own
domain.

The replay runs no L1 light client (Metis `Finality::External`). Of an L1
source's evidence it checks that the finalized Beacon header proves the
execution header's hash, and that the source's number, state root, time and
fees are that header's. It does not check that the source is finalized: it
commits every source it used as a History Fact, and the aggregation guest
authenticates them. The evidence is the finalized light-client header and the
execution header (`metis_range::bare_evidence`).

So the replay trusts its parent, its configuration, its schedule, the
finality of its L1 sources and that its obligations are signed, and it
commits each of them.

## Input

`write(&RangeInput)`: the configuration, the protocol schedule, the BatchID, the
accumulator and the obligations commitment before the first height, the start
(Genesis head and evidence, or the parent's header, execution header and
openings), and per height its unsigned record (SSZ `ReplayInputs`), witness, execution or
candidate header, requests, release code and optional History.

## Output

`abi.encode(RangePublicValues)`:

| Field | Value |
| --- | --- |
| `network` | Metis network instance ID of the configuration |
| `scheduleCommitment`, `protocolVersion` | The commitment to the schedule the range was given and its last version. Aggregation requires them of every proof of a settlement |
| `batch` | BatchID, as given. Aggregation checks it against the Batch's DA proof |
| `configHash` | Hash of the configuration (below), which the verifier of a proof configuration pins |
| `startHeight`, `endHeight` | Parent height + 1, last replayed height |
| `accumulatorBefore`, `accumulatorAfter` | The Batch replay accumulator before the first and after the last height, stepped per record as Metis `ReplayAccumulator::push_replay` |
| `authBefore`, `authAfter` | The commitment to the Batch's signature obligations before the first height, as given, and after the last. Aggregation requires the chain of a Batch to run from Metis `initial_auth_list_commitment` to the Batch's `authListCommitment` |
| `historyFactsDigest` | `history_facts_digest` of the L1 sources the replay used. Each is `slot ‖ Beacon block root ‖ execution block hash`, the slot big-endian, sorted. Aggregation authenticates them under a checkpoint registered on L1 |
| `gloasSlot` | First Gloas slot of L1 under the authority (`gloasEpoch` times the preset's slots per epoch), `type(uint64).max` if Gloas is not scheduled. Aggregation tells the forks apart with it |
| `parent`, `post` | `StateAnchor` of the parent and of the last height: consensus height, BlockID and state root; execution height, block hash and state root; Outbox checkpoint |

The configuration hash is

```text
keccak256(abi.encode(
    keccak256("METIS_ZIREN_CONFIG_V1"),
    chainId, executionGenesis, l1AuthorityHash))
```

`l1AuthorityHash` is `metis_range::authority_hash`: the hash of the authority
fields the replay reads, not of the JSON text
([Verifier adapter](../settlement.md#verifier-adapter)). The network
instance is committed as `network`, and the Outbox domain is the
settlement's to check.

## Build and run

```sh
guest/build.sh range
cargo run --release -p metis-host --bin execute-range -- \
    guest/range/target/mipsel-zkm-zkvm-elf/release/metis-range-program \
    crates/range/tests/data/source-history.tar.gz 0 5
```

`execute-range [elf] [archive] [parent] [last]` replays `parent + 1..=last`
of a Metis history archive and checks the committed bytes against
`metis_range::replay`. From Genesis when `parent` is 0, else resumed after
`parent`; the witness of `parent + 1` must then open the parent's L1 source.

Native tests: `cargo test -p metis-range`. They use Metis
`spec/testvectors/source-history.tar.gz` and `gloas-history.tar.gz`
(of the Metis revision `Cargo.lock` pins) and check:

- a range over the whole Batch ends at the archive head, Metis
  `ReplayAccumulator` gives the same replay and obligations commitments over
  the same records, and the signature program proves the archive's signatures
  for exactly that obligations commitment;
- a record naming another network fails, and so does a range given a
  schedule of another version;
- a range from Genesis to height 3 plus a range resumed at 3 chain into the
  whole range, and the aggregation accepts them with the Batch's DA values
  and signature journal, but not if the second does not continue the first's
  obligations;
- a resume fails without the pending source's History, with a wrong L1
  source, a wrong parent header or a wrong parent execution header;
- a resume after every height works with the openings a Metis node serves
  (`metis_getReplayParent`, in `tests/data/source-history-resume.json`);
- heights out of order fail;
- the facts of both replays are authenticated by aggregation along the
  archives' real L1 execution headers: under a Fulu checkpoint, and over an L1
  that activates Gloas under a Gloas checkpoint, which proves the parent of
  its bid's block.

## Cost

In the Ziren executor, on `source-history.tar.gz` (2026-12-23):

| Range | Record bytes | Cycles |
| --- | --- | --- |
| 1..=5 from Genesis | 1.99M | 0.36B |

With Metis's L1 light client these ranges cost 13.5B and 4.41B (measured
when the replay still verified the records' signatures): about 4.24B
per authentication, for the Genesis evidence and every height with a History.
The replay no longer runs it.

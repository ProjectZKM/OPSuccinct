# How a settlement proof authenticates L1 anchors

Every Metis block names one finalized Ethereum block as its L1 source, the
**L1 anchor**. The DA price a block charges and the L1 state root that L2
contracts read both come from it. A settlement proof must therefore show that
each anchor it used is real, finalized Ethereum history.

It does this in two parts, without running a light client:

| | Where | What it shows |
| --- | --- | --- |
| Fields | Range guest, inside the Metis replay | The anchor's number, state root, time and fees are those of its execution header, and its finalized Beacon header proves that header's hash |
| Finality | Aggregation guest | The anchor's execution block is an ancestor of the one a registered checkpoint proves, and its Beacon block an ancestor of the checkpoint block |

The trust root is the **history checkpoint** (below, just "the checkpoint"):
a finalized Beacon block that `HistoryRegistry` registered on L1 from
EIP-4788.

A range proof alone does not show that its anchors are finalized. It is
sound only inside a settlement proof, where the aggregation guest
authenticates every anchor the range proof committed.

- The fields part is Metis code, run with `Finality::External`
  ([Without the light client](#without-the-light-client)).
- The finality part is this repository's
  ([`crates/aggregation/src/history.rs`](../crates/aggregation/src/history.rs)),
  and most of this page describes it. It reads no Beacon state and follows
  the execution chain instead
  ([Why the execution chain](#why-the-execution-chain), [Limits](#limits)).

On this page "anchor" always means an L1 anchor, not the state anchor a
settlement accepts.

## An anchor

An L1 anchor (`metis_protocol::l1::Anchor`; Metis and the guest pages call
it an L1 source) holds:

| Field | Of |
| --- | --- |
| Beacon block root, slot, fork version | The finalized Beacon block |
| Execution block hash, number, state root, time | The execution block Metis pairs with it |
| Base fee, blob fee | Derived from that execution header |

Metis's L1 has Gloas (EIP-7732) active from its first block. A Beacon block
carries a builder's bid, not a payload, and Metis pairs it with the parent of
the bid's block: the last payload executed before it. Beacon blocks whose
payloads were withheld share one execution block.

Each Metis block either inherits the previous anchor or switches to a later
one. A switch names a candidate with evidence. The candidate becomes the
published anchor when a NORMAL block succeeds.

## From the replay to the contract

```text
range guest        replays heights; checks each new anchor against its execution header
                   -> Facts: one per anchor used
aggregation guest  merges the Facts of all range proofs
                   authenticates each under one checkpoint
                   -> historyCheckpointID
L1Settlement       requires HistoryRegistry.checkpointVersions(historyCheckpointID)
                   to be the history version of the proof configuration
```

### Facts

The range guest emits one **History Fact** per anchor its replay used: the
anchor published at the start of the range, and every candidate a height
supplied evidence for, whether or not it was published later. A range that only
inherits still emits its starting anchor, since it priced DA with it.

A fact is 72 bytes, `slot ‖ Beacon block root ‖ execution block hash`, the
slot big-endian. Sorted facts therefore order by slot. The range proof commits
the digest of its sorted list (`historyFactsDigest`). The aggregation guest
checks each list against its digest, merges the lists and removes duplicates.

Only the range and aggregation programs read the encoding and the digest.
The digest is not an L1 public value.

### Checkpoint

`HistoryRegistry.registerFinalizedCheckpoint` takes a Beacon root from the
EIP-4788 contract and an SSZ branch to the finalized checkpoint in that
block's state, and registers

```text
id = keccak256(abi.encode(keccak256("METIS_HISTORY_CHECKPOINT_V1"),
                          network, instance, epoch, slot, blockRoot, stateRoot, historyVersion))
```

Anyone can register, and a registration is permanent.

The guest does not know which IDs are registered. It recomputes the ID from
the witness and commits it, and `L1Settlement.acceptRange` rejects an
unregistered ID. So a proof is accepted only if every field of the preimage
is the registered one, including `blockRoot`, which the guest computes from
the Beacon header it used.

## What the aggregation guest checks

The witness (`HistoryWitness`) is untrusted. It holds:

- the registry's network, instance and history version, and the checkpoint's epoch;
- the checkpoint block's Beacon header;
- the checkpoint L1 block hash, with its SSZ branch to the header's
  `body_root`;
- RLP execution headers from the checkpoint L1 block down to the oldest fact's
  execution block;
- the Beacon headers from the checkpoint block's parent down to the oldest
  fact's Beacon block.

The **checkpoint L1 block** is the execution block the checkpoint block
proves: the parent of its bid's block.

The checks:

1. **Checkpoint ID.** Hash the Beacon header to `blockRoot` and compute the ID
   above.
2. **Checkpoint L1 block hash.** Its branch must end at `body_root` at
   generalized index 2856, the bid's `parent_block_hash`, and be exactly as
   deep as the index (11 siblings).
3. **Execution chain.** The first header must hash to the checkpoint L1 block
   hash, and each next one to the previous one's `parentHash`.
4. **Beacon chain.** The first Beacon header must hash to the checkpoint
   block's `parent_root`, and each next one to the previous one's
   `parent_root`.
5. **Each fact.** Its execution hash must be one of the execution chain's.
   Its Beacon root must be the checkpoint's `blockRoot` or the root of one of
   the Beacon headers, and its slot that block's. Facts are matched newest
   first while walking down both chains, so a later slot can never have an
   earlier execution block or Beacon block. Two facts may share an execution
   block, never a slot.
6. **Nothing left over.** No execution header and no Beacon header may be
   below the oldest fact's.

## What this proves

For every anchor:

- **Its execution block is finalized.** It is a block of the chain that ends
  at the checkpoint L1 block. That block is in a finalized Beacon block that
  L1 itself vouched for, so every ancestor of it is finalized.
- **Its Beacon block is finalized.** It is the checkpoint block or an ancestor
  of it, with the anchor's slot.
- **The two belong together.** This the range guest shows, not the
  aggregation guest (see [The pairing](#the-pairing)).

The execution block hash commits to the whole execution header. The replay
checks the anchor's number, state root, time and fees against that header, so
everything an anchor gives the L2 state is authenticated:

- the L1Origin projection written into the execution state holds the
  execution number, time, hash and state root, the L1 Genesis hash and the
  authentication version;
- the DA price comes from the base fee and blob fee.

The slot and Beacon root give the anchor its identity in the CL state
(`Anchor::value_root`) and order successive anchors. With both finalized, a
settled state cannot hold an anchor that a node's light client would reject
as not finalized.

### The pairing

An anchor's execution block is not the payload of its Beacon block but the
one the block builds on. No execution header names the Beacon block that
builds on it, so the aggregation guest cannot tie the two together from the
chains alone.

The range guest does: the anchor's Beacon header must prove the execution
hash in its body, as the parent of its bid's block. The header that hashes to
the authenticated Beacon root is unique, so the two guests check the same
block.

## Why the execution chain

A checkpoint is a finalized Beacon block. An older anchor can be authenticated
under it in two ways:

| | In the Beacon state | Along the execution chain (this repository) |
| --- | --- | --- |
| How | Open the anchor's block root in the checkpoint state's `block_roots`, or in `historical_summaries` for one older than about 27 hours, then open the execution hash in that block | Open one execution hash in the checkpoint block, then follow `parentHash` down to the anchor |
| Prover needs | Merkle proofs into the Beacon state of the checkpoint, and for an old anchor into the state or blocks of its period | Block headers only |
| Proof work | Two short branches per anchor | One execution header per L1 block and one Beacon header per slot, down to the oldest anchor |

The execution chain was chosen so that the prover never reads Beacon state:

- **Beacon state is hard to get.** Ordinary Beacon nodes prune old states,
  and the Beacon API has no standard endpoint for a branch into an arbitrary
  state. The prover would need a node that keeps or rebuilds historical
  states, download whole states and build the branches itself.
- **Headers are easy to get.** The witness is one light-client header for
  the checkpoint, execution headers by number and Beacon headers by root.
  Any node serving the light-client API has them, however long after its
  Batches a settlement is proven and whichever checkpoint is registered by
  then.

The price is proof work that grows with the distance from the checkpoint to
the oldest anchor ([Witness and cost](#witness-and-cost)).

Metis's specification describes the other method for checkpoints of history
version 1
([proof design](https://github.com/metisl2/metis/blob/main/docs/design/da-settlement/proof.md)).
These programs take the same checkpoints, registered the same way under the
same IDs, and only the authentication under them differs. A proof
configuration of these programs names history version 1 for the checkpoints
it takes, not for that method.

## Limits

- **The checkpoint must cover the anchors.** The checkpoint L1 block must be
  at or above every fact's execution block. While the newest fact's slot is
  above the latest registered checkpoint's, the prover service registers the
  Beacon node's latest finalized checkpoint, or waits for someone else's
  ([checkpoints](prover.md#history-checkpoints)).
- **Withheld payloads are tested on made-up data only.** The archive the
  tests replay has a payload in every slot that has a block.
- **The chains grow with the backlog.** Both the execution headers and the
  Beacon headers run from the checkpoint down to the oldest anchor of the
  settlement.

## Without the light client

A Metis node authenticates an anchor with a light client
(`metis_protocol::l1::authenticate`): sync-committee signatures from a trusted
checkpoint in the authority, a finality branch, and hash paths from the
previous anchor. In the Ziren executor that is about 4.24 billion cycles per
anchor, nearly all of a range proof.

The range guest does not run it. It calls the Metis replay with
`Finality::External`, which keeps two checks of an anchor's evidence:

- the finalized Beacon header's body proves the execution header's hash;
- the anchor's number, state root, time and fees are those of that execution
  header, and its time fits the slot.

The second check matters: nothing else binds the fees and the L1 state root
to the execution block the aggregation guest authenticates.

`Finality::External` drops the signatures, the trusted checkpoint and the
hash paths from the previous anchor. A new anchor must still have a later
slot and a higher execution number than the published one. The aggregation
guest shows the rest: that every anchor is finalized and that they lie on
one chain.

The evidence a range needs shrinks to the finalized light-client header and
the execution header (`metis_range::bare_evidence`). No bootstrap, committee
update or signature is read.

On Metis `source-history`, a range of five heights from Genesis costs 0.30
billion cycles this way ([range guest](guest/range.md#cost)).

`Finality` is not in Metis `main` yet (see the [range guest](guest/range.md)).

## Witness and cost

The prover service builds the witness
([`prover/src/history.rs`](../prover/src/history.rs)):

| Part | From |
| --- | --- |
| Registry network, instance, history version | `HistoryRegistry` on L1 |
| Checkpoint epoch and slot | The indexed `CheckpointRegistered` event |
| Checkpoint Beacon header, checkpoint L1 block hash and its branch | Beacon API `/eth/v1/beacon/headers/{slot}`, then `/eth/v1/beacon/light_client/bootstrap/{root}` |
| Execution headers | L1 RPC `eth_getBlockByHash`, `eth_getBlockByNumber` |
| Beacon header of every block from the checkpoint's parent down to the oldest fact's | Beacon API `/eth/v1/beacon/headers/{root}` |

The light-client header holds the checkpoint L1 block hash and the whole
branch.

No Beacon state and no archive Beacon node are needed. This path has run
against the Beacon nodes of local devnets ([runs](e2e.md)), not those of a
public network.

Cost in the Ziren executor:

| L1 blocks below the checkpoint | Cycles |
| --- | --- |
| 400 | about 9M |
| 7,500 (one day) | about 163M |

That is about 12,000 cycles per execution header of real size (about 620
bytes), plus about 9,600 per Beacon header.

## Tests

| Test | Data | Shows |
| --- | --- | --- |
| `facts_authenticate_under_a_checkpoint` (`crates/range`) | Metis `source-history`: anchors at slots 16, 40 and 48, 32 execution headers, 31 Beacon headers | The facts of a real replay authenticate. The checkpoint of slot 48 proves the parent in `bid.json`, and not the bid's block. A changed fact, either header chain or the branch does not authenticate, and an older checkpoint authenticates only the facts it covers |
| `history_is_authenticated`, `facts_are_on_both_chains` (`crates/aggregation`) | A made-up L1 | Every rejection case, facts bound to their slot and Beacon block, tampered Beacon ancestors |
| `withheld_payloads` (`crates/aggregation`) | A made-up L1 whose slots withhold payloads | Anchors that share an execution block, and checkpoints on withheld slots |
| `sources_bound_to_execution_headers` (`crates/range`) | Metis `source-history`, evidence stripped to the two headers | The replay rejects an anchor whose number, state root, time or fees differ from its execution header; another Beacon header over the same body is replayed and committed as another fact, which aggregation rejects |
| `checkpoint_id_vector` (`crates/aggregation`) | A checkpoint a Metis devnet registered | The ID derivation |

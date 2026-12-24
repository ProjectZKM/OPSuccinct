# Metis aggregation guest

One Ziren proof per settlement. For m >= 1 contiguous Batches it:

- verifies each Batch's DA proof and signature proof, and the range proofs
  that cover the Batches;
- checks that they join up;
- commits the `SettlementPublicValues` that Metis `L1Settlement.acceptRange`
  rebuilds from the claim and its own state;
- appends the keys of the three programs it verified and their configuration
  hash, which the verifier of the proof configuration pins.

The rules for joining the proofs are this repository's: one DA proof, one
signature proof and any number of range proofs per Batch. Metis's
specification describes another decomposition
([proof design](https://github.com/metisl2/metis/blob/main/docs/design/da-settlement/proof.md)).
The settlement contract sees neither, only the public values.

> **Not production-ready.**
>
> - It is built against a Metis branch that is not in Metis `main` yet (see
>   the [range guest](range.md)).
> - It has settled on a devnet with a shrink proof
>   ([the run](../e2e.md#under-a-proof-configuration)), not on a public
>   network.
> - A Gloas L1 that withholds payloads is tested on made-up data only
>   ([Limits](../l1-anchor.md#limits)).

| Part | Where |
| --- | --- |
| Checks, input and public values | [`crates/aggregation`](../../crates/aggregation/src/lib.rs) |
| L1 history authentication | [`crates/aggregation/src/history.rs`](../../crates/aggregation/src/history.rs) |
| History witness from node responses | [`crates/aggregation/src/witness.rs`](../../crates/aggregation/src/witness.rs) (feature `witness`) |
| Guest entrypoint | [`src/main.rs`](../../guest/aggregation/src/main.rs) |
| Execution in the Ziren executor | [`host`](../../host/bin/execute_aggregation.rs) `execute-aggregation` |

## What it checks

1. **Sub-proofs.** Every DA proof under `da_vkey`, then every signature proof
   under `signature_vkey`, then every range proof under `range_vkey`, each
   with the SHA-256 of its exact public values bytes. DA and range values
   must be the canonical ABI encoding. A signature journal is exactly 184
   bytes. There is one signature proof per Batch.
2. **One context.** Every DA proof, signature journal and range proof has
   the same network, protocol version and schedule commitment. The range
   proofs share one configuration hash.
3. **Consecutive Batches.** Each Batch starts at the previous end + 1, its
   execution times do not go back, and its `parentBlockId` is the previous
   `lastBlockId`.
4. **Signed Batches.** A Batch's signature journal has the DA proof's start
   and end heights, `parentBlockId`, `lastBlockId` and `authListCommitment`.
   The journal's signature proof version is not compared: the signature
   program accepts only the one it pins, and its key is committed.
5. **Each Batch fully covered.** Its range proofs carry its BatchID.
   - The first starts at `startHeight`, with the accumulator
     `initial_replay_commitment(network, start, end, parentBlockId)`, the
     obligations commitment `initial_auth_list_commitment(network, protocol
     version, start, end, parentBlockId)`, and a parent whose BlockID is
     `parentBlockId`.
   - Each next one starts one height after the previous one, at its
     accumulator and obligations commitment.
   - The last ends at `endHeight`, with the accumulator equal to
     `replayCommitment`, the obligations commitment equal to
     `authListCommitment`, and a post-state whose BlockID is `lastBlockId`.
   - No range proof is left over.
6. **Continuous state.** Each range proof's post-state equals the next one's
   parent state in every field, across Batch boundaries too.
7. **L1 history.** Each range proof's facts list is strictly ascending and
   matches its `historyFactsDigest`. All range proofs commit the same
   `gloasSlot`. The lists are merged into one sorted set, and every fact is
   authenticated under one finalized checkpoint ([L1 history](#l1-history)).
8. **Settled transition.** From the first range proof's parent to the last
   one's post-state:
   - the consensus height advances;
   - the execution height does not go back, and does not advance more than
     the consensus height;
   - an unchanged execution height keeps the execution state and the Outbox;
   - an absent Outbox is all zero;
   - a present Outbox stays present and of its domain, loses no message, and
     keeps its root while its count is unchanged.

   `acceptRange` requires the same of the claim.

Why step 5 ties the proofs together: the DA guest accumulates the records it
decoded from the blobs, and the range guest those it replayed. Both chains
start at the same value and end at `replayCommitment`, so the records are
the same unless keccak256 collides. In the same way, the obligations the
range guest derived from the parent roles are the ones the signature guest
verified signatures for.

The protocol version needs no check of its own. Each program reads its
records under the schedule it commits to, and the Batches of a settlement
must share one version and one schedule commitment, which `L1Settlement`
compares with the one it holds. Batches on both sides of an upgrade settle
separately ([protocol versions](../settlement.md#protocol-versions)).

## Publication

`L1Settlement` checks that every blob of every Batch is published. The guest
commits `rangePublicationCommitment`, a hash of:

- the range of the Batches: first and last height, first and last execution
  time;
- per Batch, the bitmap of all `blobCount` positions of its DA proof,
  `2^blobCount - 1`.

`acceptRange` computes the same commitment from the claim's range and the
bitmaps in `publishedBitmap`. So the proof verifies only if exactly the
positions of every Batch are published.

## L1 history

[L1 anchor authentication](../l1-anchor.md) covers this in full: what a fact
is, the witness, every check and what they prove. In short:

- A **fact** is `slot ‖ Beacon block root ‖ execution block hash` (72 bytes,
  the slot big-endian). It names an L1 source the replay used, also called
  an L1 anchor: a finalized Beacon block and the execution block Metis pairs
  with it. The range guest emits one per source.
- The **checkpoint** is a finalized Beacon block that `HistoryRegistry`
  registered. The guest recomputes its ID from the block's header and
  commits it as `historyCheckpointID`. `L1Settlement` accepts only a
  registered one.
- From that block the guest opens one execution block hash and follows
  execution headers down to the oldest fact. Every fact's execution block
  must be one of them, and its Beacon block must be the checkpoint block or
  an ancestor of it
  ([the checks](../l1-anchor.md#what-the-aggregation-guest-checks)).
- From Gloas on, the range guest, not this one, checks that a source's
  Beacon block builds on its execution block
  ([From Gloas on](../l1-anchor.md#from-gloas-on)).

No Beacon state is read
([Why the execution chain](../l1-anchor.md#why-the-execution-chain)). For the
cost see [Witness and cost](../l1-anchor.md#witness-and-cost).

## Input

`write(&AggregationInput)`:

- the three program key digests;
- the settlement instance and the proof configuration hash;
- the DA public values and the signature journals, in Batch order;
- the range public values, in height order;
- one facts list per range proof;
- the history witness (`HistoryWitness`).

Then one `write_proof` per sub-proof, in the order the guest verifies them:
every DA proof, every signature proof, every range proof.

The settlement instance and the proof configuration hash are committed as
given. `L1Settlement` supplies its own instance and the hash the caller
selects, so a proof for other values does not verify.

The range proofs come from the [range guest](range.md) and the signature
proofs from the [signature guest](signature.md).

## Output

1,024 bytes: `abi.encode` of Metis `SettlementPublicValues`
(`SettlementRange.sol`, 28 words), then four words about the programs.

| Field | Value |
| --- | --- |
| `network` | Shared by all sub-proofs |
| `instance`, `proofConfigHash` | As given |
| `scheduleCommitment` | Shared by all sub-proofs |
| `batchCommitment` | Commitment to the BatchIDs: `keccak256(keccak256(tag) ‖ n ‖ id_1 ‖ … ‖ id_n)`, with `n` as one word. For one Batch too, so it is not that Batch's ID |
| `replayCommitment` | Fold of the Batches' replay commitments: `d_1 = x_1`, `d_j = keccak256(abi.encode(keccak256(tag), d_{j-1}, x_j))`. For one Batch, its own value |
| `rangePublicationCommitment` | The range of the Batches and their full bitmaps ([Publication](#publication)) |
| `historyCheckpointID` | ID of the checkpoint the facts were authenticated under |
| `parent`, `post` | First range proof's parent, last one's post-state |

The tags are `METIS_BATCHES_V2` and `METIS_REPLAYS_V1`. The functions are
Metis's (`metis-da-blob` `settlement`), and the contract builds the same 28
words.

| Word | Value |
| --- | --- |
| `rangeVkeyCommitment`, `daVkeyCommitment`, `signatureVkeyCommitment` | The three key digests, eight words big-endian, in this order |
| `configHash` | Shared by the range proofs |

The contract does not know these four words. The verifier of the proof
configuration appends the ones it was deployed with before it verifies the
proof ([Verifier adapter](../settlement.md#verifier-adapter)).

## Build and run

```sh
guest/build.sh aggregation
cargo run --release -p metis-host --bin execute-aggregation -- \
    guest/aggregation/target/mipsel-zkm-zkvm-elf/release/metis-aggregation-program 2 4
```

`execute-aggregation [elf] [batches] [ranges per Batch] [L1 blocks] [first
Gloas slot] [blobs per Batch]` builds a consistent synthetic settlement of
30-height Batches, each with one DA proof and one signature proof, and
checks the committed bytes against `metis_aggregation::aggregate`. It does
not verify the sub-proofs: deferred proof verification is off.

Native tests: `cargo test -p metis-aggregation`.

## Cost

In the Ziren executor, without recursive verification, on the synthetic
settlement of `execute-aggregation` with its defaults (400 L1 blocks,
2026-12-24):

| Batches x range proofs per Batch | Sub-proofs | Cycles |
| --- | --- | --- |
| 2 x 4 | 12 | 7.06M |

Each sub-proof adds about 0.2M cycles, nearly all of it in
`verify_zkm_proof`, which folds the proof into the deferred proofs digest
with Poseidon2 in software. That is the cost of Ziren recursion itself.

A settlement holds at most 64 Batches: the prover's default
(`MAX_SETTLEMENT_BATCHES`) and the contract's limit (`MAX_BATCHES`).

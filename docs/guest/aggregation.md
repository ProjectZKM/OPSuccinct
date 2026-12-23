# Metis aggregation guest

One Ziren proof per settlement. It verifies the DA proofs and the signature
proofs of m >= 1 contiguous Batches and the range proofs covering them,
checks that they join up, and commits the `SettlementPublicValues` that Metis
`L1Settlement.acceptRange` rebuilds from the claim and its own state,
followed by the keys of the three programs it verified proofs of and their
configuration hash, which the verifier of the proof configuration pins.

The rules by which the proofs join are this repository's: one DA proof, one
signature proof and any number of range proofs per Batch, as described
below. Metis's specification describes another decomposition of a settlement
proof ([proof design](https://github.com/metisl2/metis/blob/main/docs/design/da-settlement/proof.md));
the settlement contract sees neither, only the public values.

> **Not production-ready.**
>
> - It is built against a Metis branch that Metis `main` does not hold yet
>   (see the [range guest](range.md)).
> - No `acceptRange` has been sent on a network with its proof against the
>   settlement's current interface. One was, with a shrink proof, against
>   the interface before it (see
>   [the run](../e2e.md#settled-in-two-transactions)).
> - A Gloas L1 that withholds payloads is tested on made-up data only (see
>   [Limits](../l1-anchor.md#limits)).

| Part | Where |
| --- | --- |
| Checks, input and public values | [`crates/aggregation`](../../crates/aggregation/src/lib.rs) |
| L1 history authentication | [`crates/aggregation/src/history.rs`](../../crates/aggregation/src/history.rs) |
| History witness from node responses | [`crates/aggregation/src/witness.rs`](../../crates/aggregation/src/witness.rs) (feature `witness`) |
| Guest entrypoint | [`src/main.rs`](../../guest/aggregation/src/main.rs) |
| Execution in the Ziren executor | [`host`](../../host/bin/execute_aggregation.rs) `execute-aggregation` |

## What it checks

1. **Sub-proofs.** In this order: every DA proof under `da_vkey`, every
   signature proof under `signature_vkey`, every range proof under
   `range_vkey`, each with the SHA-256 of its exact public values bytes. The
   DA and range values must be the canonical ABI encoding, a signature journal
   exactly 184 bytes. There is one signature proof per Batch.
2. **One context.** The same network, protocol version and schedule
   commitment in every DA proof, signature journal and range proof; one
   configuration hash across the range proofs.
3. **Consecutive Batches.** Each Batch starts at the previous end + 1, its
   execution times do not go back, and its `parentBlockId` is the previous
   `lastBlockId`.
4. **Signed Batches.** The signature journal of a Batch has the DA proof's
   start and end heights, `parentBlockId`, `lastBlockId` and
   `authListCommitment`. The journal's signature proof version is not
   compared: the signature program accepts only the one it pins, and its
   key is committed.
5. **Each Batch fully covered.** Its range proofs carry its BatchID. The
   first starts at `startHeight` with Metis's
   `initial_replay_commitment(network, start, end, parentBlockId)`, the
   obligations commitment `initial_auth_list_commitment(network, protocol
   version, start, end, parentBlockId)`, and a parent whose BlockID is
   `parentBlockId`. Each next one starts one height after the previous one, at
   its accumulator and obligations commitment. The last one ends at
   `endHeight` with the accumulator equal to `replayCommitment`, the
   obligations commitment equal to `authListCommitment`, and a post-state
   whose BlockID is `lastBlockId`. No range proof is left over.

   The DA guest accumulates the records it decoded from the blobs and the
   range guest those it replayed. Both chains start at the same value and
   end at `replayCommitment`, so the records are the same unless keccak256
   collides. Likewise the obligations the range guest derived from the
   parent roles are the ones the signature guest verified signatures for.
6. **Continuous state.** Each range proof's post-state equals the next one's
   parent state in every field, across Batch boundaries too.
7. **L1 history.** Each range proof's facts list is strictly ascending and
   matches its `historyFactsDigest`, and all range proofs commit the same
   `gloasSlot`. The lists are merged into one sorted set, and every fact of it
   is authenticated under one finalized checkpoint (below).
8. **Settled transition.** From the first range proof's parent to the last
   one's post-state the consensus height advances, the execution height does
   not go back nor advance more than the consensus height, an unchanged
   execution height keeps the execution state and the Outbox, an absent
   Outbox is all zero, and a present one stays present and of its domain,
   loses no message and keeps its root while its count is unchanged.
   `acceptRange` requires the same of the claim.

The protocol version needs no check of its own here. Each program reads its
records under the schedule it commits to, and the Batches of one settlement
must share one version and one schedule commitment, which `L1Settlement`
compares with the one it holds. Batches on both sides of an upgrade settle
separately ([protocol versions](../settlement.md#protocol-versions)).

## Publication

That every blob of every Batch is published is `L1Settlement`'s to check.
The guest commits `rangePublicationCommitment`: a hash of the range of the
Batches (first and last height, first and last execution time) and, per
Batch, the bitmap of all `blobCount` positions of its DA proof,
`2^blobCount - 1`. `acceptRange` computes the same commitment from the range
of the claim and the bitmaps `publishedBitmap` holds, so the proof verifies
only if every position of every Batch is published, and no other.

## L1 history

[L1 anchor authentication](../l1-anchor.md) owns this subject: what a fact
is, the witness, every check and what they prove. In short:

- A fact is `slot ‖ Beacon block root ‖ execution block hash` (72 bytes, the
  slot big-endian). It names an L1 source the replay used, also called an
  L1 anchor: a finalized Beacon block and the execution block Metis pairs
  with it. The range guest emits one per source.
- The checkpoint is a finalized Beacon block that `HistoryRegistry`
  registered. The guest recomputes its ID from the block's header and
  commits it as `historyCheckpointID`; `L1Settlement` accepts only a
  registered one.
- From that block the guest opens one execution block hash, follows
  execution headers down to the oldest fact, and requires every fact's
  execution block to be one of them and its Beacon block to be the
  checkpoint block or an ancestor of it
  ([the checks](../l1-anchor.md#what-the-aggregation-guest-checks)).
- From Gloas on, that a source's Beacon block builds on its execution block
  is checked by the range guest, not here
  ([From Gloas on](../l1-anchor.md#from-gloas-on)).

No Beacon state is read
([Why the execution chain](../l1-anchor.md#why-the-execution-chain)). The
cost is in [Witness and cost](../l1-anchor.md#witness-and-cost).

## Input

`write(&AggregationInput)`: the three program key digests, the settlement
instance and the proof configuration hash, the DA public values in Batch
order, the signature journals in Batch order, the range public values in
height order, one facts list per range proof and the history witness
(`HistoryWitness`). Then one `write_proof` per sub-proof, in the order the
guest verifies them: every DA proof, then every signature proof, then every
range proof.

The settlement instance and the proof configuration hash are committed as
given: `L1Settlement` supplies its own instance and the hash the caller
selects, so a proof for other values does not verify.

The range proofs come from the [range guest](range.md), whose public values
are `RangePublicValues`: network, schedule commitment, protocol version,
BatchID, configuration hash, start and end heights, accumulator before and
after, obligations commitment before and after, History Facts digest, first
Gloas slot, parent and post anchors. The signature proofs come from the
[signature guest](signature.md).

## Output

1,024 bytes: `abi.encode` of Metis `SettlementPublicValues`
(`SettlementRange.sol`), 28 words, then four words of the programs.

| Field | Value |
| --- | --- |
| `network` | Shared by all sub-proofs |
| `instance`, `proofConfigHash` | As given |
| `scheduleCommitment` | Shared by all sub-proofs |
| `batchCommitment` | Commitment to the BatchIDs of the Batches: `keccak256(keccak256(tag) ‖ n ‖ id_1 ‖ … ‖ id_n)`, the number `n` as one word; for one Batch too, so it is not that Batch's ID |
| `replayCommitment` | Fold over the Batches of their replay commitments: `d_1 = x_1`, `d_j = keccak256(abi.encode(keccak256(tag), d_{j-1}, x_j))`; for one Batch, its own value |
| `rangePublicationCommitment` | The range of the Batches and their full bitmaps ([Publication](#publication)) |
| `historyCheckpointID` | ID of the checkpoint the facts were authenticated under |
| `parent`, `post` | First range proof's parent, last one's post-state |

The tags are `METIS_BATCHES_V2` and `METIS_REPLAYS_V1`; the functions are
Metis's (`metis-da-blob` `settlement`). The contract builds the same 28
words.

| Word | Value |
| --- | --- |
| `rangeVkeyCommitment`, `daVkeyCommitment`, `signatureVkeyCommitment` | The three key digests, eight words big-endian, in this order |
| `configHash` | Shared by the range proofs |

The contract does not know these four. The verifier of the proof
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
checks the committed bytes against `metis_aggregation::aggregate`.
Sub-proofs are not verified: deferred proof verification is off. Native
tests: `cargo test -p metis-aggregation`.

## Cost

In the Ziren executor, without recursive verification, on the synthetic
settlement of `execute-aggregation` with its defaults (400 L1 blocks):

| Batches x range proofs per Batch | Sub-proofs | Cycles |
| --- | --- | --- |
| 2 x 4 | 12 | 7.17M |

Measured 2026-12-23. The program then no longer proves the publications in
the settlement's storage, which it did when the figures below were taken
(with 1000 other slots and accounts):

| Batches x range proofs per Batch | Sub-proofs | Cycles |
| --- | --- | --- |
| 1 x 1 | 3 | 5.36M |
| 10 x 4 | 60 | 16.7M |
| 16 x 4 | 96 | 23.9M |
| 16 x 11 | 208 | 46.9M |
| 64 x 4 | 384 | 81.3M |

64 is the prover's default for the most Batches per settlement
(`MAX_SETTLEMENT_BATCHES`) and the most the contract accepts
(`MAX_BATCHES`).

Each sub-proof adds about 0.2M cycles. The split below was measured before
signature proofs were added, at about 0.18M a sub-proof (10 x 4), and not
again since:

- 0.16M in `verify_zkm_proof`, which folds the proof into the deferred proofs
  digest with Poseidon2 in software. This is the cost of Ziren recursion
  itself.
- 15k reading it from the bincode input.
- About 12k for the SHA-256 of its public values, decoding and the checks.

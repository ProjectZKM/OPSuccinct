# Metis aggregation guest

One Ziren proof per settlement. It verifies the DA proofs and the signature
proofs of m >= 1 contiguous Batches and the range proofs covering them,
checks that they join up and that every blob of every Batch is published in
the settlement's storage, and commits the `SettlementProofValues` that Metis
`L1Settlement.acceptRange` rebuilds from the claim, its own state and the
named proof configuration.

> **Not production-ready.**
>
> - It is built against a Metis branch that Metis `main` does not hold yet
>   (see the [range guest](range.md)).
> - One `acceptRange` has been sent with its proof against the settlement's
>   current interface, on a devnet and with a shrink proof (see
>   [the run](../e2e.md#settled-in-two-transactions)).
> - A Gloas L1 that withholds payloads is tested on made-up data only (see
>   [Limits](../l1-anchor.md#limits)).

| Part | Where |
| --- | --- |
| Checks, input and public values | [`crates/aggregation`](../../crates/aggregation/src/lib.rs) |
| L1 history authentication | [`crates/aggregation/src/history.rs`](../../crates/aggregation/src/history.rs) |
| Batch publications | [`crates/aggregation/src/publication.rs`](../../crates/aggregation/src/publication.rs) |
| History witness from node responses | [`crates/aggregation/src/witness.rs`](../../crates/aggregation/src/witness.rs) (feature `witness`) |
| Guest entrypoint | [`src/main.rs`](../../guest/aggregation/src/main.rs) |
| Execution in the Ziren executor | [`host`](../../host/bin/execute_aggregation.rs) `execute-aggregation` |

## What it checks

1. **Sub-proofs.** In this order: every DA proof under `da_vkey`, every
   signature proof under `signature_vkey`, every range proof under
   `range_vkey`, each with the SHA-256 of its exact public values bytes. The
   DA and range values must be the canonical ABI encoding, a signature journal
   exactly 208 bytes. There is one signature proof per Batch.
2. **One context.** The same network and settlement instance in every DA and
   range proof; one settlement profile and one rollup config hash across the
   range proofs; one source protocol profile and BlockID domain across the
   Batches.
3. **Consecutive Batches.** Each Batch starts at the previous end + 1, and its
   `parentBlockId` is the previous `lastBlockId`.
4. **Signed Batches.** The signature journal of a Batch has the DA proof's
   network, source protocol profile, start and end heights, `parentBlockId`,
   `lastBlockId` and `authListCommitment`. The journal's signature profile is
   not compared: the signature program accepts only the one it pins, and its
   key is committed.
5. **Each Batch fully covered.** Its range proofs carry its BatchID. The
   first starts at `startHeight` with the accumulator A0 =
   `keccak256(keccak256("METIS_REPLAY_INIT_V1") ‖ network ‖ start ‖ end ‖ parentBlockId)`,
   the obligations commitment Metis `initial_auth_list_commitment(network,
   source profile, start, end, parentBlockId)`, and a parent whose BlockID is
   `parentBlockId`. Each next one starts one height after the previous one, at
   its accumulator and obligations commitment. The last one ends at
   `endHeight` with the accumulator equal to `replayCommitment`, the
   obligations commitment equal to `authListCommitment`, and a post-state
   whose BlockID is `lastBlockId`. No range proof is left over.

   The DA guest accumulates the records it decoded from the blobs and the
   range guest those it replayed. Both chains start at A0 and end at
   `replayCommitment`, so the records are the same unless keccak256 collides.
   Likewise the obligations the range guest derived from the parent roles are
   the ones the signature guest verified signatures for.
6. **Continuous state.** Each range proof's post-state equals the next one's
   parent state in every field, across Batch boundaries too.
7. **L1 history.** Each range proof's facts list is strictly ascending and
   matches its `historyFactsDigest`, and all range proofs commit the same
   `gloasSlot`. The lists are merged into one sorted set, and every fact of it
   is authenticated under one finalized checkpoint (below).
8. **Publications.** Every blob of every Batch is published (below).
9. **Settled transition.** From the first range proof's parent to the last
   one's post-state the consensus height advances, the execution height does
   not go back nor advance more than the consensus height, an unchanged
   execution height keeps the execution state and the Outbox, an absent
   Outbox is all zero, and a present one stays present and, within one
   domain, loses no message and keeps its root while its count is unchanged.
   `acceptRange` requires the same of the claim.

The source protocol profile needs no schedule here. The range guest computes
the profile of every height from the rollup configuration and rejects a
record under another, and the records are the DA proof's. The Batches of one
settlement must share one source protocol profile and one BlockID domain;
Batches on both sides of a profile upgrade settle separately.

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

## Publications

`L1Settlement.acceptRange` takes no Manifest. That every blob of every Batch
is published is checked here, in the settlement's storage as of the
checkpoint L1 block:

1. The checkpoint's execution header is the first of the history witness,
   authenticated in step 7. Its `stateRoot` is the L1 state root.
2. The settlement's account is proven under that root (`keccak256(address)`),
   which gives its storage root. The address is committed as `settlement`;
   the contract supplies its own.
3. Per Batch, `publishedBitmap[BatchID]`, slot `keccak256(BatchID ‖ 10)`,
   must hold `(1 << blobCount) - 1`, with the BatchID and `blobCount` of the
   DA proof: one storage proof per Batch.

`publishDA` sets the bit of every blob position it checked against the
Manifest's `blobHashesRoot` and never clears one, so what holds in the
checkpoint block's state holds when the proof is submitted. Slot 10 is that
of `L1Settlement` (`PUBLISHED_BITMAP_SLOT`). If an upgrade moves the mapping,
this program needs the new slot, which changes its key.

The checkpoint must not be older than the last publication: before Gloas its
block's own state is proven, from Gloas on the state of the block below it.

Tested on synthetic tries and on `eth_getProof` responses of anvil.

## Input

`write(&AggregationInput)`: the three program key digests, the DA public
values in Batch order, the signature journals in Batch order, the range
public values in height order, one facts list per range proof, the history
witness (`HistoryWitness`), the settlement's address and the publication
witness (`PublicationWitness`): the account and its proof, and per Batch the
storage proof of its bitmap. Then one `write_proof` per sub-proof, in the
order the guest verifies them: every DA proof, then every signature proof,
then every range proof.

The range proofs come from the [range guest](range.md), whose public values
are `RangePublicValues`: network, instance, profile, BatchID, rollup config
hash, start and end heights, accumulator before and after, obligations
commitment before and after, History Facts digest, first Gloas slot, parent
and post anchors. The signature proofs come from the
[signature guest](signature.md).

## Output

`abi.encode` of Metis `SettlementProofValues` (`SettlementRange.sol`), 992 bytes. This repository calls the struct `SettlementPublicValues`, which in Metis names another struct of 8 fields:

| Field | Value |
| --- | --- |
| `network`, `instance` | Shared by the DA and range proofs |
| `settlement` | Address whose storage publishes the Batches |
| `profile` | Settlement profile, shared by the range proofs, which commit it as given; the contract supplies its own |
| `batch` | Commitment to the BatchIDs of the Batches: `keccak256(keccak256(tag) ‖ n ‖ id_1 ‖ … ‖ id_n)`, the number `n` as one word; for one Batch too, so it is not that Batch's ID |
| `replay` | Fold over the Batches of their replay commitments: `d_1 = x_1`, `d_j = keccak256(abi.encode(keccak256(tag), d_{j-1}, x_j))`; for one Batch, its own value |
| `historyCheckpointID` | ID of the checkpoint the facts were authenticated under |
| `rollupConfigHash` | Shared by the range proofs |
| `rangeVkeyCommitment`, `daVkeyCommitment`, `signatureVkeyCommitment` | The three key digests, eight words big-endian, in this order |
| `parent`, `post` | First range proof's parent, last one's post-state |

The tags are `METIS_BATCHES_V2` and `METIS_REPLAYS_V1`. The contract
commits to the claim's list of BatchIDs in the same way for `batch`, takes
`replay` from the claim and builds the same bytes.

## Build and run

```sh
guest/build.sh aggregation
cargo run --release -p metis-host --bin execute-aggregation -- \
    guest/aggregation/target/mipsel-zkm-zkvm-elf/release/metis-aggregation-program 2 4
```

`execute-aggregation [elf] [batches] [ranges per Batch] [L1 blocks] [first
Gloas slot] [blobs per Batch] [other slots] [other accounts]` builds a
consistent synthetic settlement of 30-height Batches, each with one DA
proof, one signature proof and a full `publishedBitmap`, and checks the
committed bytes
against `metis_aggregation::aggregate`. Sub-proofs are not verified: deferred
proof verification is off. Native tests: `cargo test -p metis-aggregation`.

## Cost

In the Ziren executor, without recursive verification, on the synthetic
settlement of `execute-aggregation` with its defaults (400 L1 blocks, 6 blobs
a Batch, 1000 other slots and accounts):

| Batches x range proofs per Batch | Sub-proofs | Cycles |
| --- | --- | --- |
| 1 x 1 | 3 | 5.36M |
| 2 x 4 | 12 | 7.16M |
| 10 x 4 | 60 | 16.7M |
| 16 x 4 | 96 | 23.9M |
| 16 x 11 | 208 | 46.9M |
| 64 x 4 | 384 | 81.3M |

64 is the prover's default for the most Batches per settlement
(`MAX_SETTLEMENT_BATCHES`) and the most the contract accepts
(`MAX_SETTLED_BATCHES`), over at most 1,024 consensus heights
(`MAX_SETTLED_HEIGHTS`).

Each sub-proof adds about 0.2M cycles. The split below was measured before
signature proofs were added, at about 0.18M a sub-proof (10 x 4), and not
again since:

- 0.16M in `verify_zkm_proof`, which folds the proof into the deferred proofs
  digest with Poseidon2 in software. This is the cost of Ziren recursion
  itself.
- 15k reading it from the bincode input.
- About 12k for the SHA-256 of its public values, decoding and the checks.

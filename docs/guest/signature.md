# Metis signature guest

One Ziren proof per Metis Batch. The records a Batch publishes on L1 are
unsigned. This program proves that the signatures those records need exist,
and commits the Batch's 152-byte journal and its schedule commitment for the
[aggregation guest](aggregation.md).

A height needs:

- the winning Bid, signed by the sequencer's key;
- the block, signed by the validator's key;
- one proof of possession per key reveal of its candidate.

| Part | Where |
| --- | --- |
| Input, checks and journal | [`crates/signature`](../../crates/signature/src/lib.rs), on Metis `metis-protocol` `SignatureBatchVerifier` |
| Guest entrypoint | [`src/main.rs`](../../guest/signature/src/main.rs) |
| Execution in the Ziren executor | [`host`](../../host/bin/execute_signature.rs) `execute-signature` |

## What it checks

Per height, in order:

- The record has the journal's network and protocol version. It is at the
  next height and is the child of the previous BlockID. The first one is the
  child of `parentBlockID`.
- Its body is the one its header commits to.
- The Bid is signed by the given sequencer key and the block by the given
  validator key. Each key has the KeyID its obligation names, and the
  algorithms are the ones the protocol version allows.
- Every key-reveal sidecar opens the reveal the candidate commits to, with
  the outcome the record claims.

At the end:

- the last BlockID is `lastBlockID`;
- the fold of the obligations (Metis `initial_auth_list_commitment`,
  `append_auth_height`) is `authListCommitment`.

The protocol version is the last one of the schedule in the input. Every
record's execution time must fall under that version.

The program does not know who the validator and the sequencer of a height
are. The range guest derives the same obligations from the roles in the
parent state. Aggregation requires the range guest's fold, the DA proof's and
this journal's to be equal.

## Pinned configuration

`SIGNATURE_PROOF_VERSION` in `crates/signature` is compiled into the program.
It is Metis's signature proof version 1, and a journal with another version
is rejected. The program key therefore commits to it, and the settlement
proof commits that key as `signatureVkeyCommitment`.

## Input

`write(&SignatureInput)`:

- the protocol schedule;
- the journal to prove;
- per height: the unsigned record (SSZ `ReplayInputs`), the sequencer's and
  the validator's SSZ `SigningKey`, the two signatures (Bid, then block) and
  the SSZ `KeyRevealSidecar`s in candidate order.

`HeightInput::from_signed_record` builds a height from the signed record a
node archives.

## Output

184 bytes, committed raw: the journal (Metis `SignaturePublicValues`, 152
bytes), then the schedule commitment.

| Journal field | Encoding |
| --- | --- |
| `networkInstanceID` | 32 bytes |
| Protocol version, signature proof version | 4 bytes each, big-endian |
| `startHeight`, `endHeight` | 8 bytes each, big-endian |
| `parentBlockID`, `lastBlockID`, `authListCommitment` | 32 bytes each |

## Build and run

```sh
guest/build.sh signature
cargo run --release -p metis-host --bin execute-signature -- \
    guest/signature/target/mipsel-zkm-zkvm-elf/release/metis-signature-program \
    [archive first last]
```

`execute-signature` runs the ELF in the Ziren executor and checks the
committed bytes against `metis_signature::verify`.

- Without an archive it runs Metis's six-height history under Metis's
  journal for it.
- With a Metis history archive it runs the heights `first..=last` of the
  signed records as one Batch.

The six-height history (1.99M record bytes) costs 141.0M cycles.

Native tests: `cargo test -p metis-signature`. They cover Metis's six-height
history (the journal is Metis's vector), two heights with sixteen key
reveals, and a height with an invalid proof of possession.

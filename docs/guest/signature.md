# Metis signature guest

One Ziren proof per Metis Batch. The records a Batch carries on L1 are
unsigned; this program proves that every signature obligation of the Batch's
heights is met, and commits the Batch's 152-byte journal and the commitment
to its protocol schedule for the [aggregation guest](aggregation.md).

A height has two signed obligations, the winning Bid by its sequencer's key
and the block by the validator's key, and one proof of possession per key
reveal of its candidate.

| Part | Where |
| --- | --- |
| Input, checks and journal | [`crates/signature`](../../crates/signature/src/lib.rs), on Metis `metis-protocol` `SignatureBatchVerifier` |
| Guest entrypoint | [`src/main.rs`](../../guest/signature/src/main.rs) |
| Execution in the Ziren executor | [`host`](../../host/bin/execute_signature.rs) `execute-signature` |

## What it checks

Per height, in order:

- the record is of the journal's network and protocol version, at the
  next height, the child of the previous BlockID starting at `parentBlockID`;
- its body is the one its header commits to;
- the winning Bid is signed by the given sequencer key and the block by the
  given validator key. A key must have the KeyID its obligation names, and
  the algorithms are those the protocol version allows;
- every key-reveal sidecar opens the reveal the candidate commits to, with
  the outcome the record claims.

The protocol version is the last one of the schedule the program is given,
and the records' execution times must have that version under it.

At the end the last BlockID is `lastBlockID`, and the fold of the obligations
(Metis `initial_auth_list_commitment`, `append_auth_height`) is
`authListCommitment`.

The program does not know who the validator and the sequencer of a height
are. The range guest derives the same obligations from the roles the parent
state binds, and aggregation requires its fold, the DA proof's and this
journal's to be equal.

## Pinned configuration

`SIGNATURE_PROOF_VERSION` of `crates/signature` is compiled into the
program: Metis's signature proof version 1. A journal naming another is
rejected. The program key commits to it, and the settlement proof commits
that key as `signatureVkeyCommitment`.

## Input

`write(&SignatureInput)`: the protocol schedule, the journal to prove, and per height the unsigned
record (SSZ `ReplayInputs`), the sequencer's and the validator's SSZ
`SigningKey`, the two signatures (Bid, then block) and the
SSZ `KeyRevealSidecar`s in candidate order.
`HeightInput::from_signed_record` builds a height from the signed record a
node archives.

## Output

184 bytes, committed raw: the journal (Metis `SignaturePublicValues`, 152
bytes), then the commitment to the schedule. The journal is
`networkInstanceID`, the protocol version and the signature proof version as
4 big-endian bytes each, `startHeight` and `endHeight` as 8 big-endian bytes
each, `parentBlockID`, `lastBlockID`, `authListCommitment`.

## Build and run

```sh
guest/build.sh signature
cargo run --release -p metis-host --bin execute-signature -- \
    guest/signature/target/mipsel-zkm-zkvm-elf/release/metis-signature-program \
    [archive first last]
```

`execute-signature` runs the ELF in the Ziren executor and checks the
committed bytes against `metis_signature::verify`. Without an archive it
runs Metis's six-height history under Metis's journal for it; with a Metis
history archive, the heights `first..=last` of its signed records as a Batch
of their own. The six-height history (1.99M record bytes) costs 155M cycles.

Native tests: `cargo test -p metis-signature`, on Metis's six-height history,
whose journal is Metis's vector, on two heights with sixteen key reveals, and
on a height with an invalid key-reveal proof of possession.

# Metis DA guest

One Ziren proof per Metis Batch, however the Batch is split into range
proofs. It proves two things:

- the Batch's blobs are the ones the Manifest's `blobHashesRoot` commits to;
- the blobs decode to exactly the unsigned records the Manifest commits to,
  with the signature obligations the Manifest commits to.

| Part | Where |
| --- | --- |
| Checks and public values | [`crates/da`](../../crates/da/src/lib.rs), on Metis `metis-da-blob` `BatchManifest::bind_stream_with` |
| Guest entrypoint | [`src/main.rs`](../../guest/da/src/main.rs) |
| Execution in the Ziren executor | [`host`](../../host/bin/execute_da.rs) `execute-da` |

## What it checks

**Schedule and Manifest**

- The protocol schedule opens: its upgrades are in order, and its commitment
  and last version are committed
  ([protocol versions](../settlement.md#protocol-versions)).
- The Manifest decodes from its canonical ABI encoding (eight words). The
  BatchID is Metis `batchId` over them. The codec is version 1.

**Blobs**

- The versioned hashes in the input have the Manifest's `blobHashesRoot`
  (Metis `blob_hash_root`, over groups of six). There are exactly
  `ceil(encodedLength / 130048)` of them, one per blob, each with version
  byte `0x01`.
- Every field element has its two high bits clear, as Metis's packing of 127
  bytes into four elements leaves them. Only the last blob may be partly
  used, and its padding is zero.
- Per blob, a challenge `z` is hashed from the BatchID, the blob's index, its
  versioned hash and `keccak256(blob)`. `y` is the blob polynomial at `z`.
- Per blob, the KZG commitment is the one the versioned hash commits to
  (`0x01 ‖ sha256(commitment)[1..]`), and the KZG proof opens it to `y` at
  `z`. Points must be on the curve and in the subgroup. All openings of the
  Batch go through one batched pairing check (the equation and challenge of
  `kzg-rs` `verify_kzg_proof_batch`, Ethereum trusted setup). `z` depends on
  the whole blob, so a proof for other data fails.

**Records**

The stream in the blobs is the one the Manifest commits to. This is Metis's
own check, `BatchManifest::bind_stream_with`, under the rules of the
schedule's last version:

- the segments decode exactly (NONE or Zstd), within the limits of a segment
  and of a Batch;
- the public keys are the ones the records' key reveals name, and no others;
- each record is a canonical SSZ `ReplayInputs` whose body is the one its
  header commits to;
- the records are at heights `startHeight..=endHeight` in order, of the
  Manifest's network and protocol version, each the child of the previous
  BlockID, starting at `parentBlockId`;
- execution times run from `startExecutionTime` to `endExecutionTime`;
- the last BlockID is `lastBlockId`, the accumulator equals
  `replayCommitment`, and the fold of the signature obligations equals
  `authListCommitment`.

Metis's `bind_replay` checks a blob against its versioned hash with `c-kzg`,
which does not build for the zkVM. The blob checks above replace it: the
program opens each blob with the patched `kzg-rs` and hands Metis the
unpacked stream.

`L1Settlement.acceptRange` does not open blobs. `publishDA` sets a bit of
`publishedBitmap[BatchID]` for every blob it checked against
`blobHashesRoot`. The aggregation guest commits to all `blobCount` bits, and
the settlement compares them with the bitmap it holds.

## Input

Read in this order (`ZKMStdin`):

| # | Call | Value |
| --- | --- | --- |
| 1 | `write(&ScheduleWitness)` | The protocol schedule: the initial version and the upgrades up to the Batch's version |
| 2 | `write_vec` | `abi.encode(BatchManifest)` |
| 3 | `write_vec` | The versioned hash of every blob, 32 bytes each, in Batch order |
| 4 | `write_vec` | All blobs, 131072 bytes each, in the same order |
| 5 | `write_vec` | Per blob, its 48-byte KZG commitment and the 48-byte proof at its `z` |

## Output

`abi.encode(DaPublicValues)`, 14 words:

| Field | Value |
| --- | --- |
| `network` | The Manifest's network instance ID |
| `scheduleCommitment` | The schedule commitment, as `L1Settlement` holds it for the version |
| `protocolVersion` | The schedule's last version, which every record names |
| `daCodecVersion` | 1 |
| `batch` | BatchID |
| `startHeight`, `endHeight`, `startExecutionTime`, `endExecutionTime`, `parentBlockId`, `lastBlockId` | The Manifest's |
| `replay` | `replayCommitment` |
| `authListCommitment` | The Manifest's, equal to the fold of the records' obligations |
| `blobCount` | Number of blobs, `ceil(encodedLength / 130048)` |

The [aggregation guest](aggregation.md) checks them against the signature
proof, the range proofs and the adjacent Batches, and commits to the
publication of all `blobCount` blobs.

## Build and run

Needs the `zkm` Rust toolchain and clang (for `blst`, a C dependency of
`metis-protocol`).

```sh
guest/build.sh da
cargo run --release -p metis-host --bin execute-da -- \
    guest/da/target/mipsel-zkm-zkvm-elf/release/metis-da-program [archive]
```

`execute-da` checks the committed bytes against `metis_da::verify`.

- Without an archive it runs the Metis `spec/testvectors/da/segment` vector
  (one blob).
- With Metis `spec/testvectors/settlement-capacity/history.tar.gz` it runs
  the larger Batch of that archive (39 heights, 133 blobs) under the
  versioned hashes its publisher recorded.

KZG commitments and proofs come from `c-kzg`.

Native tests: `cargo test -p metis-da`. They also reject a changed commitment
or proof, another schedule, and a Batch of another protocol version.

## Patches and forks

- **`ethereum_hashing`** ([`guest/patches/ethereum_hashing`](../../guest/patches/ethereum_hashing)).
  Upstream needs `ring` on every CPU but x86_64, and `ring` does not build
  for the zkVM. The patch has the same API and always uses `sha2`.
- **`ethereum_ssz`** ([`guest/patches/ethereum_ssz`](../../guest/patches/ethereum_ssz)).
  Version 0.10.4 with one change: a list of bytes is encoded in one copy
  instead of one push per byte. The encodings are identical. All four guests
  use it.
- **`evm2`** ([`guest/patches/evm2`](../../guest/patches/evm2)), in the range
  guest. Version 1.0.0 with one change: `count_zero_bytes` counts the zero
  bytes of calldata a word at a time. Upstream relies on vector instructions,
  which the zkVM has none of.
- **`keccak-hash`** ([`guest/patches/keccak-hash`](../../guest/patches/keccak-hash)),
  in the range guest. The part `eth_trie` uses, on `alloy_primitives::keccak256`
  instead of `tiny-keccak`, which hashes in software.
- **`kzg-rs` (0.2.7) and `bls12_381` (0.8.0)**, Ziren's forks. `crates/da`
  uses them for the trusted setup, the challenge powers, the pairing check
  and the curve types on the BLS12-381 precompiles. They name `zkm-lib` of
  Ziren's default branch. The guest's manifest redirects it to the revision
  this workspace pins, so a program links one copy
  (`scripts/check-dependencies.py`).
- **Ziren precompile patches.** `sha2` (0.10.9 and 0.11.3) and `k256`
  (0.13.4) apply. `bn` and `p256` are not in the dependency graph. The
  `alloy-primitives` 1.4.1 patch cannot apply, because `metis-protocol`
  needs `alloy-eips` 2 and so `alloy-primitives` 1.6 or later (1.7.3 is
  locked). Keccak goes through the `native-keccak` hook instead.

## Cost

In the Ziren executor (2026-12-24):

| Batch | Blobs | Cycles |
| --- | --- | --- |
| Metis `spec/testvectors/da/segment` | 1 | 5.77M |
| Metis `settlement-capacity`, its larger Batch (17.2 MB of records) | 133 | 336.3M |

On the larger Batch, about 84M cycles are the blob and KZG checks. The rest
is Metis's `bind_stream_with`: decoding the records, checking that each is
canonical SSZ, and deriving their signature obligations.

The blob and KZG parts, measured on a 133-blob Batch of pseudo-random bytes:

| Part | Cycles |
| --- | --- |
| Blob evaluation (100 per field element) | 54.4M |
| Element checks and payload (47 per field element) | 25.6M |
| `keccak256(blob)` | 14.4M |
| Decoding and subgroup check of 266 points | 7.2M |
| KZG: both linear combinations | 5.9M |
| KZG: two pairings | 4.1M |
| KZG: challenge powers | 2.5M |

What keeps the cost down:

- **Blob evaluation** ([`crates/da/src/fr.rs`](../../crates/da/src/fr.rs)).
  A blob element costs four `uint256_mulmod` calls and one addition on the
  BLS12-381 base field precompile. The terms `v_i/(z/ω_i - 1)` are summed as
  one fraction, so there is one inversion per blob. Roots of unity are
  computed once per Batch, and zero elements are skipped. `tests/field.rs`
  checks the results against ark-ff.
- **Keccak.** `alloy_primitives::keccak256` runs on the keccak sponge
  precompile (`native-keccak` feature). The hook is in
  [`guest/common/keccak`](../../guest/common/keccak), with the one of Metis's
  `keccak256_parts` (`native-keccak-parts`), which hashes a large input behind a
  short prefix without joining them first. Metis's `ReplayAccumulator` hashes
  each record that way.
- **KZG batch check** ([`crates/da/src/kzg.rs`](../../crates/da/src/kzg.rs)).
  `Σ r^i·y_i` multiplies the generator once. Both sides of the pairing
  equation are accumulated in one pass over the scalar bits on affine
  points, with one G1 precompile call per addition or doubling. The subgroup
  checks multiply by the group order on the same precompiles.
  `tests/kzg.rs` checks the decisions and the decoding against `kzg-rs` and
  `bls12_381`.
- **Records are read once.** Metis derives a record's key-reveal inputs once
  and folds the bytes it already checked.
- **Byte lists and comparisons.** The `ethereum_ssz` patch above encodes
  byte lists in one copy, and Ziren's guest `memcmp` compares unaligned
  ranges a word at a time.

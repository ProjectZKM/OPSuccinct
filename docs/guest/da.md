# Metis DA guest

One Ziren proof per Metis Batch, independent of how the Batch is split into
range proofs. It proves that the Batch's blobs are the blobs its Manifest's
`blobHashesRoot` commits to, and that they decode to exactly the unsigned
records the Manifest commits to, with the signature obligations the Manifest
commits to.

| Part | Where |
| --- | --- |
| Checks and public values | [`crates/da`](../../crates/da/src/lib.rs), on Metis `metis-da-blob` `BatchManifest::bind_stream_with` |
| Guest entrypoint | [`src/main.rs`](../../guest/da/src/main.rs) |
| Execution in the Ziren executor | [`host`](../../host/bin/execute_da.rs) `execute-da` |

## What it checks

- The protocol schedule of the input opens: its upgrades are in order, and
  its commitment and last version are committed
  ([protocol versions](../settlement.md#protocol-versions)).
- The Manifest decodes from its canonical ABI encoding, eight words; BatchID
  is Metis `batchId` over them; the codec is version 1.
- The ordered versioned hashes of the input have the Manifest's
  `blobHashesRoot` (Metis `blob_hash_root`, over groups of six), and there
  are exactly `ceil(encodedLength / 130048)` of them, one per blob (version
  byte `0x01`).
- Every field element has its two high bits clear, as Metis's packing of
  127 bytes into four elements leaves them; only the last blob is partly
  used, and its padding is zero.
- Per blob: a challenge `z` hashed from the BatchID, the blob's index, its
  versioned hash and `keccak256(blob)`, and `y`, the blob polynomial at `z`
  (barycentric, bit-reversed roots of unity).
- Per blob: the KZG commitment is the one its versioned hash commits to
  (`0x01 ‖ sha256(commitment)[1..]`; the point must be on the curve and in the
  subgroup), and the KZG proof opens it to `y` at `z`. All openings of the
  Batch are checked with one batched pairing check (the equation and
  challenge of `kzg-rs` `verify_kzg_proof_batch`, Ethereum trusted setup).
  Since `z` depends on the whole blob, a proof for other data fails.
- The stream the blobs carry is the one the Manifest commits to. This is
  Metis's own check, `BatchManifest::bind_stream_with`, under the rules of
  the schedule's last version: the segments decode exactly (NONE or Zstd),
  within the limits of a segment and of a Batch; the public keys are the
  ones the records' key reveals name, and no other; each record is a
  canonical SSZ `ReplayInputs` whose body is the one its header commits to,
  at heights `startHeight..=endHeight` in order, of the Manifest's network
  and of that protocol version, the child of the previous BlockID starting
  at `parentBlockId`, with execution times from `startExecutionTime` to
  `endExecutionTime`; the last BlockID is `lastBlockId`, the accumulator
  equals `replayCommitment`, and the fold of the records' signature
  obligations equals `authListCommitment`.

The blob authentication is this repository's: Metis's `bind_replay` checks a
blob against its versioned hash with `c-kzg`, which does not build for the
zkVM, so the program opens each blob with the patched `kzg-rs` and gives
Metis the unpacked stream.

`L1Settlement.acceptRange` does not open blobs. The BatchID commits to
`blobHashesRoot`, `publishDA` sets a bit of `publishedBitmap[BatchID]` for
every blob it checked against that root, and the aggregation guest commits
to all `blobCount` bits, which the settlement compares with the bitmap it
holds.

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
| `scheduleCommitment` | The commitment to the schedule, as `L1Settlement` holds it for the version |
| `protocolVersion` | The schedule's last version, which every record names |
| `daCodecVersion` | 1 |
| `batch` | BatchID |
| `startHeight`, `endHeight`, `startExecutionTime`, `endExecutionTime`, `parentBlockId`, `lastBlockId` | The Manifest's |
| `replay` | `replayCommitment` |
| `authListCommitment` | The Manifest's, equal to the fold of the records' obligations |
| `blobCount` | Number of blobs, `ceil(encodedLength / 130048)` |

The aggregation guest ([`guest/aggregation`](aggregation.md)) checks them
against the signature proof, the range proofs and the adjacent Batches, and
commits to the publication of all `blobCount` blobs.

## Build and run

Needs the `zkm` Rust toolchain and clang (for `blst`, a C dependency of
`metis-protocol`):

```sh
guest/build.sh da
cargo run --release -p metis-host --bin execute-da -- \
    guest/da/target/mipsel-zkm-zkvm-elf/release/metis-da-program [archive]
```

`execute-da` checks the committed bytes against `metis_da::verify`. Without an
archive it runs the Metis `spec/testvectors/da/segment` vector (one blob).
With Metis `spec/testvectors/settlement-capacity/history.tar.gz` it runs the
larger Batch of that archive (39 heights, 133 blobs) under the versioned
hashes its publisher recorded. KZG commitments and proofs come from `c-kzg`.
Native tests: `cargo test -p metis-da`; they also reject a changed commitment
or proof, another schedule, and a Batch of another protocol version.

Patches and forks in this workspace:

- `ethereum_hashing` ([`../patches/ethereum_hashing`](../../guest/patches/ethereum_hashing)):
  upstream needs `ring` on every CPU but x86_64, and `ring` does not build for
  the zkVM. The patch has the same API and always uses `sha2`.
- `crates/da` depends on Ziren's forks of `kzg-rs` (0.2.7) and `bls12_381`
  (0.8.0) for the trusted setup, the challenge powers, the pairing check and
  the curve types on the BLS12-381 precompiles. They name `zkm-lib` of
  Ziren's default branch; the guest's manifest sends it, like the `zkm-lib`
  of the precompile patches, to the revision this workspace pins, so a
  program links one copy (`scripts/check-dependencies.py`).
- Ziren precompile patches. `sha2` (0.10.9 and 0.11.3) and `k256` (0.13.4) apply. `bn`
  and `p256` are not in the dependency graph. The `alloy-primitives` 1.4.1
  patch cannot apply: `metis-protocol` needs `alloy-eips` 2, which needs
  `alloy-primitives` 1.6 or later (1.7.3 is locked); keccak goes through the
  `native-keccak` hook instead.

## Cost

In the Ziren executor (2026-12-23):

| Batch | Blobs | Cycles | Blob checks | KZG batch check | Decode and replay |
| --- | --- | --- | --- | --- | --- |
| Metis `spec/testvectors/da/segment` | 1 | 6.9M | | | |
| Metis `settlement-capacity`, its larger Batch | 133 | 1,687.6M | 81.5M | 12.0M | 1,594.0M |

Blob checks are the challenge, the 4096-point evaluation, `keccak256(blob)`,
the payload, the versioned hash and point decoding.

Decode and replay is Metis's `bind_stream_with`, on 17.2 MB of records:

| Part | Cycles |
| --- | --- |
| Signature obligations of the records (`auth_roots`) | 466.9M |
| Keys the records' key reveals name (`normal_reveal_keys`) | 462.4M |
| Canonical-SSZ check of a record (`as_ssz_bytes() == bytes`) | 365.7M |
| Encoding a record again for its hash | 224.6M |
| Record hashes | 32.5M |
| Record SSZ decoding | 18.2M |
| Segment decoding | 18.1M |
| Body commitments | 3.5M |

The first two each decode a record's candidate, encode it again and compare
it; SSZ encodes a byte list a byte at a time, and the comparison is bytewise
on this target. Before the program used Metis's check it had its own replay,
which encoded no record again; on a Batch of the same size that part cost
64M, measured before records carried signature obligations. Nothing has been
done yet to bring Metis's path down in the zkVM.

The figures below are of the blob and KZG parts, which are this
repository's, on that earlier Batch and its `dense` form (the same Batch
carrying pseudo-random bytes):

| Part | Cycles |
| --- | --- |
| Blob evaluation (100 per field element) | 54.4M |
| Element checks and payload (47 per field element) | 25.6M |
| `keccak256(blob)` | 14.4M |
| Decoding and subgroup check of 266 points | 7.2M |
| KZG: two pairings | 4.1M |
| KZG: challenge powers (`kzg-rs` `compute_r_powers`) | 2.5M |
| KZG: both linear combinations | 5.9M |

With the previous evaluation (batch inversion, five `uint256_mulmod` calls
per element, software addition) and `kzg-rs` `verify_kzg_proof_batch`, these
parts cost about 1.2B cycles on that Batch.

What makes the difference:

- Blob evaluation is reimplemented in [`crates/da`](../../crates/da/src/fr.rs).
  A blob element costs four `uint256_mulmod` calls and one addition, which is a
  call of the BLS12-381 base field addition precompile (the sum of two scalars
  does not reach that modulus). The terms `v_i/(z/ω_i - 1)` are summed as one
  fraction, so there is one inversion per blob and no batch inversion. Blob
  elements, whose two high bits are zero, are used without reduction; roots of unity
  are computed once per Batch; zero elements are skipped. The 512-bit challenge
  is reduced with three multiplications. `tests/field.rs` checks the
  results against ark-ff.
- `alloy_primitives::keccak256` runs on the keccak sponge precompile
  (`native-keccak` feature, `native_keccak256` in `src/main.rs`). The challenge
  transcript is hashed with two such calls rather than the streaming hasher,
  which stays in software (about 0.3M cycles per blob).
- The KZG batch check is reimplemented in
  [`crates/da`](../../crates/da/src/kzg.rs) with the challenge powers and the
  pairing equation of `kzg-rs`. `Σ r^i·y_i` multiplies the generator once, and
  both sides of the equation are accumulated in one pass over the scalar bits
  on affine points, one G1 precompile call per addition or doubling, where
  `kzg-rs` runs three bucketed multi-scalar multiplications in projective
  coordinates over field precompile calls (307M cycles on the recorded Batch).
  Commitments and proofs are checked to be in the subgroup by multiplying by
  the group order on the same precompiles (15.5M before, in the 7.2M now).
  `tests/kzg.rs` checks the decisions and the decoding against `kzg-rs` and
  `bls12_381`.
- Metis's `ReplayAccumulator` hashes each record with one `keccak256` call,
  which the guest runs on the precompile.

Precompile calls on the `dense` Batch: 2.23M `uint256_mulmod`, 0.57M base
field operations and 97 thousand G1 additions and doublings, where the
previous implementation made 2.78M, 5.11M and 36 thousand.

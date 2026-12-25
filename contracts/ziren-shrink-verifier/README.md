# Ziren shrink Solidity verifier

This component verifies `CompactShrink<Keccak256Suite>` proofs directly on an
EVM chain. Ziren owns the Rust shrinker; ziren-metis owns the Solidity backend, codec,
trusted machine exporter and Python/Yul generator.

| Part | Role |
| --- | --- |
| `src/` | Solidity verifier, WHIR, transcript, arithmetic and transport libraries |
| `compile-machine.py` | Compile independently approved machine metadata to verifier IR |
| `native/compile.py` | Generate immutable Yul kernels and the complete Solidity entry |
| `parameters/` | WHIR model inputs; not runtime Ziren configuration |

The complete generated entry exposes
`verify(bytes32 programVKey, bytes proofPacket, bytes32 expectedOutputDigest)`.
It checks the approved profile, canonical fields, application/output binding,
AIR/GKR reductions and complete WHIR proof. The application is the caller's
`programVKey`; the shrink key and the recursion root are compiled in. The shrink AIR constrains only the Poseidon2 digest of its
public values, so the verifier recomputes the root digest (application key,
committed-value digest, exit code and recursion root) that the compact shrink
commits. `KeccakWireReader` only checks transport decoding; it is not
a proof verifier. See [design](#design) for the trust boundary.

Deploy all approved immutable modules before approving the entry address.
Deployment can span transactions. A proof is verified in one transaction
from its complete packet, or in two: a public node's transaction pool takes
at most 131,072 bytes a transaction, which no packet of a whole proof fits.
See [two transactions](#two-transactions).

Measured on 2026-12-09 for a complete shrink proof (256,030-byte raw packet) on a
local Osaka Anvil node that enforces the 16,777,216-gas transaction cap:

| Cost | Gas |
| --- | --- |
| Verification transaction | 16,018,083 |
| of which calldata (256 KB packet) | 3,938,140 |
| Deployment, all modules | 147,627,122 |

The transaction leaves 759,133 gas below the cap. These figures have not been
repeated on a public-network fork.

With the lossless field zero-run and full-hash dictionary transport
(`measure.py --zero-runs`, same build and proof), the packet shrinks to 219,286
bytes and the verification transaction is cheaper; deployment is unchanged:

| Cost | Gas |
| --- | --- |
| Verification transaction | 15,817,400 |
| of which calldata (219 KB packet) | 3,433,032 |
| Deployment, all modules | 147,627,122 |

Depth-first packets (mode 4, `measure.py --dfs-merkle`) replace the per-query
Merkle paths with one multiproof per WHIR tree, so a sibling shared by several
queries is sent once. Measured with a build that accepts every mode, on a proof
from Ziren 2.2.0 whose raw packet also has 256,030 bytes:

| Packet | Bytes | Verification transaction | of which calldata |
| --- | --- | --- | --- |
| Raw | 256,030 | 16,006,550 | 3,938,020 |
| Zero runs and hash dictionary | 221,926 | 15,826,818 | 3,474,892 |
| Depth-first | 213,374 | 15,461,091 | 3,257,396 |

Deployment of all modules is 148,333,183 gas. Accepting mode 4 adds 706,073 of
it (a 20,373-byte WHIR tail instead of 17,364) and 2,113 gas to the
verification of a raw packet.

### Two transactions

`prepare(bytes32 programVKey, bytes firstPacket, bytes32 expectedOutputDigest)`
takes the first packet (mode 5): the depth-first packet without the orders
and siblings. It verifies everything but the Merkle walks and keeps, for its
sender, one word in place of what that sender prepared before:
`keccak256(abi.encode(programVKey, expectedOutputDigest, claims))`. The claims
are what the walks have to check: of every round the query indices, and of
every tree its root and the hashes of the queried leaves, hashed together.

`verify` and `verifyProof` then take the second packet (mode 6): the header,
the sender of the first, the claims, the orders and the siblings. The tail
walks the multiproofs against the claims, and the entry compares their hash,
with the program key and the output digest of this call, with the word kept
for the named sender.

The first packet may have its zero fields as runs (mode 7, built with
`--split-zero-runs`, which `scripts/build-native.py` sets). This is what the
prover service sends. A run is a big-endian 16-bit command: its low 15 bits
count fields; with its high bit set the fields follow, without it they are
zero, as in mode 3. The hashes follow as they are. `prepare` expands the fields, checks
that they are canonical and that nothing is left over, and goes on as for the
mode-5 packet: both leave the same word. The second packet is the same.

- The proof is unchanged. Every check of the one-transaction verification is
  made, by the same code, in one transaction or the other.
- What is kept is of a proof that passed everything but the walks, and it is
  bound to the statement. Anyone may call `prepare`; naming another sender
  in the second packet gains nothing, and a kept word that is used again
  gives the same answer. Replay protection stays with the caller's statement.
- Nothing is cleared and nothing expires: one word for each address that
  ever prepared. A sender's word cannot be replaced by another's, so a
  settlement cannot be held up between its two transactions.
- `verifyProof` stays a view, so the verifier of a proof configuration and a
  gateway call it as before.

Measured on 2026-12-22 on a local Osaka node with the transaction cap, for
the aggregation proof of a settlement (246,750-byte raw packet) and a build
that accepts every mode:

| Transaction | Packet | Calldata | Gas |
| --- | --- | --- | --- |
| `verify`, depth-first packet | 204,126 B | 204,260 B | 14,773,012 |
| `prepare`, first packet | 90,654 B | 90,788 B | 12,364,158 |
| `verify`, second packet | 121,342 B | 121,476 B | 4,857,450 |

With the zero runs in the first packet, measured on 2026-12-23 on the same
proof with a build that also accepts mode 7:

| `prepare` | Packet | Calldata | Gas |
| --- | --- | --- | --- |
| Mode 5 | 90,654 B | 90,788 B | 12,364,494 |
| Mode 7, runs of 16 and more (the default) | 85,380 B | 85,540 B | 12,345,575 |
| Mode 7, runs of 8 and more | 84,932 B | 85,092 B | 12,351,163 |
| Mode 7, runs of 2 and more | 82,508 B | 82,660 B | 12,461,351 |

A tenth of the fields are zero. Zero bytes are the cheap ones of calldata, so
the runs save size more than gas, and expanding a short run costs more than it
saves. Accepting mode 7 adds 1,181 bytes to the entry (12,061) and about
249,000 gas to the deployment of all modules (141,407,940).

The two transactions use 2,448,596 gas more than the one. The second is
charged at the calldata floor of EIP-7623, 40 gas for each nonzero byte: its
walks and the comparison run in about 800,000 gas, so about 2,000,000 gas of
execution would cost nothing more there. Deployment of all modules is
141,159,240 gas; accepting the two modes adds 2,004 bytes to the tail
(22,377) and 1,427 to the entry's creation code. `acceptRange` adds about
600 bytes of calldata to the second packet, which leaves about 9,000 bytes
below the pool's limit: a WHIR schedule with more queries or taller trees
has to be checked against it.

The measurements above call the entry's `verify`, which then took no program key.
The verifier of a Metis proof configuration
([`MetisZirenVerifier`](../metis-verifier/)) calls `verifyProof` of the Ziren
verifier it was deployed with, and the same entry answers it: it implements
`IZKMVerifierWithHash` of
[zkm-contracts](https://github.com/ProjectZKM/zkm-contracts)
([`NativeTerminalVerifier.sol`](src/NativeTerminalVerifier.sol)). So that
verifier names the entry itself. Elsewhere the entry can stand behind a
`ZKMVerifierGateway`, next to the released Groth16 and PLONK verifiers. Every call that forwards
a 247 KB proof pays about 170,000 gas to copy it: the settlement's call of
that verifier is one such call, and that verifier's call of the entry
another. The figures below are of calls of the entry itself.

| `verifyProof` | Behaviour |
| --- | --- |
| `proofBytes` | 4-byte selector (first 4 bytes of `VERIFIER_HASH()`), then the shrink wire packet: of a whole proof, or the second packet of one whose first its sender gave `prepare` |
| `VERIFIER_HASH()` | `keccak256(abi.encode(keccak256("ZIREN_COMPACT_SHRINK_KECCAK256_V2"), verifierProgramHash))`: it commits to the verification program, which holds the shrink key and the recursion root, and to no application |
| Output digest | `sha256(publicValues)`, unmasked |
| `programVKey` | The key of the program the proof is of (Ziren `vk.bytes32()`): its eight field elements must be the application key among the proof's public values, which the kernels bind to the proof. A proof of another program reverts with `WrongProgramVKey` |
| Failure | Reverts (`WrongVerifierSelector`, `WrongProgramVKey`, `InvalidProof`, or the error of the failed check) |

With the aggregation proof of a settlement (246,750-byte raw packet, 992 bytes
of public values) on a local Osaka node with the transaction cap:

| Call | Calldata | Gas used | Smallest gas limit that succeeds |
| --- | --- | --- | --- |
| `verify` | 246,852 B | 15,311,997 | |
| `verifyProof` | 247,940 B | 15,324,521 | about 15,446,500 |
| `verifyProof` through a `ZKMVerifierGateway` | 247,940 B | 15,494,537 | about 15,800,200 |

A verifier is built for a Ziren version and a hash, and serves every program
of that version: the shrink key and the recursion root do not depend on the
program, and the application key is an argument. A gateway holds one route per
selector and never replaces one. Verifiers of two Ziren versions, or two builds
for one version, have two selectors, so they stand
behind one gateway side by side, and a verifier is replaced by freezing its
route and adding the next.

Measured on 2026-12-17 on a local Osaka node with the transaction cap, with one
proof (246,750-byte raw packet) and a fresh build each way:

| Build | `verify` transaction | Deployment, all modules |
| --- | --- | --- |
| Application key compiled in | 15,312,888 | 140,460,790 |
| Application key as an argument | 15,313,397 | 140,426,867 |

Two guests gave the same `machine.json` and `program.bin`. The entry built from
the first guest's proof accepted the second guest's proof under the second key,
and reverted with `WrongProgramVKey` for either proof under the other key.

Groth16 and PLONK proofs use the
released Ziren verifiers in zkm-contracts; this repository no longer
carries its own Groth16 verifier.

For a fixed approved profile, proof geometry does not grow with the guest
workload. Exact gas still depends on the build and encoded packet; the Ethereum
fixture above is not a complete Metis settlement measurement. Rerun for each approved
build and representative proof. See [verification cost](../../docs/settlement.md#verification-cost) for
the figures measured on a settlement.

Follow [the shrink verifier guide](../../docs/shrink-verifier.md) to produce a shrink proof with
Ziren, export it with ziren-metis, compile the Solidity verifier and run verification
on a local EVM. Compiler plans, proof packets and deployment records stay external.

## Design

### Approved computation

Ziren's compact shrinker proves verification of the native compressed recursion
proof. The child verifier still computes Poseidon2; the output proof's commitments
and transcript use the selected suite. This backend supports Keccak256.

The trusted `ShrinkVerifierData` binds suite domains, transcript absorb boundary,
parameters, child profile and canonical key geometry. Application key, recursion
root, complete successful execution and every public-output digest byte must
remain bound through native export and on-chain verification. The shrink AIR's
public-values chip constrains only the eight Poseidon2 digest elements; every
other public value is bound to the proof solely by recomputing that digest. The
compact shrink is terminal, so its wrap program commits the root digest, as the
Groth16/PLONK wrap does: Poseidon2 over the application key, committed-value
digest, exit code and recursion root (49 elements, 7 permutations instead of
28 for the full reduce digest). The circuit still checks the child's full
digest and completeness, including the execution-shard flag. The verifier
recomputes the root digest, as Ziren's `verify_shrink_with` does; the recursion
circuit has no byte-hash gadget, so the suite hash cannot replace it. A submitted proof
cannot choose its key, verifier program or approved module addresses.

### Export, encoding and compilation

`ziren_shrink_export::machine::export` verifies an approved reference and emits
`machine.json`, `marker.json` and `marker_shift.json`. The compiler specializes
fixed metadata and AIR while retaining proof values as runtime inputs. Unsupported
AIR or suites reject. Marker values identify inputs; they are not proof witnesses.
The metadata lists the root-digest input positions (`digest_inputs`); the
Poseidon2 program operation carries that explicit field list rather than a
contiguous range. It also holds the shrink machine's row variables
(`log_row_count`), which the shrink key fixes; the compiler reads them there.

The separate `wire::Profile` codec pins shape and canonical field/hash traversal.
Its Raw/Shared/Dag modes preserve the full proof. The generated entry also supports
lossless hash dictionaries, zero-field runs and depth-first Merkle multiproofs
before full verification. Those transport mode namespaces are different.

A depth-first packet keeps the raw header, every field and the hash slots
outside the Merkle paths. Then come, per round, the sorted order of its queries
(two bytes each: the query number and the level where its path meets the next
one's) and the siblings in the order the walk reads them. The entry copies this
stream into the path region of the unchanged context, with its word count in
the first path slot, and keeps mode byte 4, which selects the depth-first walk
in the tail. The tail checks the order against the indices it samples: strictly
increasing indices, each level the highest bit in which neighbouring indices
differ, the last reaching the root, every query exactly once, a repeated index
only with an equal leaf, and zero padding. It then hashes each tree up from its
leaves and requires every stream word to be read exactly once.
`ziren_shrink_export::depth_first`
writes it from the query indices the Rust verifier sampled, and
`export_fixture` leaves it as `depth-first.bin`; the two writers give the same
bytes. The prover service submits the same proof in the two packets of
[two transactions](#two-transactions), which `export_fixture` leaves as
`first.bin` and `second.bin` and `native/dfs_transport.py --split
--zero-runs` writes too. In the tail a mode-5 context takes the place of the walks by copying
the claims, and `verifyQueries` expands the claims of a second packet to the
same words before it walks. `native/dfs_transport.py` writes the packet for the measurements: it runs the approved program in the
reference model, replays the tail's transcript to get the query indices and
recomputes every root before writing. Full 256-bit hashes and proof equations
are retained. The protocol domain `ziren-keccak-wire-profile-v1` is unchanged by
the directory rename; approved profiles still depend on the key descriptor.

### On-chain execution

The entry validates packet/profile/canonicality, binds the expected output,
recomputes the root public-values digest and compares it with the committed one,
executes every authenticated kernel, propagates the live transcript and verifies
the complete WHIR tail: commitments, Merkle paths, grinding, sumchecks, OOD
relations and final polynomial identities. Transport or arithmetic helpers do
not independently establish proof validity.

The reference interpreter refuses to enter the WHIR tail until op 17 has
bound all 32 output-digest bytes, and the native compiler asserts the same of
the approved program at build time; the program hash is not the only guard.

Ziren's host verifier evaluates the jagged weight in closed form, one
branching program per column, and only replays the jagged-eval sumcheck.
Current Ziren leaves chip heights unpadded, which makes every column interval
unaligned, so the compiler instead verifies that sumcheck as Ziren's recursion
verifier does. It checks every round, then checks one branching program and
the equality terms of each column's prefix sums at the final point. The
claimed sum then becomes the bound weight. Prefix-sum products share their
common bits through the compiler's operation cache. Padded, power-of-two
layouts keep the cheaper closed form with a transcript-only replay.

The LogUp-GKR output check `Σ n_i/d_i = 0` is evaluated as a fraction tree. The
combined numerator must vanish and the combined denominator must be invertible,
which rejects any zero denominator as the native verifier does, with one
inversion instead of one per fraction. The chip-height masks use the height
bits as constants, because the program separately asserts that the opened
degree bits equal them.

With `derived_sumchecks`, the wire omits each sumcheck polynomial's linear
coefficient and final evaluation. The verifier reconstructs the linear
coefficient from `p(0) + p(1) = claim`, which replaces that equality check,
and carries the final evaluation forward as the reduced claim. The jagged PCS
evaluation claims (`y_per_chip`) are omitted too: each equals a zerocheck
opening already on the wire, or zero for a padding column. The decoder
restores them and the encoder rejects a proof where they differ, so the
on-chain verifier checks exactly the native proof that decoding produces.

Transport is not canonical on chain. The native entry accepts raw,
dictionary-encoded and depth-first packets under one profile and never reads some schema
slots, while the Rust decoder accepts exactly one packet per proof.
Verification is over decoded values; key replay protection on the statement,
never on a packet hash.

Fresh builds generate the WHIR tail as straight-line Yul (`--aot-whir-tail`).
It is a port of the patched `StackedWhir.verify` path with every shape fixed by
the authenticated program tail: rounds, query counts, leaf geometry, path
heights and packet offsets are constants, while proof values are read from the
context calldata. It keeps the Solidity tail's ABI, checks, error stages and
calls into the pinned query and closing module. `native/differential.py`
compares a candidate build against the Solidity tail on the honest proof and
on random mutations of every proof section. A small set of proof fields
(per-chip cumulative sums and the original-commitment digests) is read by
neither the on-chain verifier nor Ziren's native verifier.

Kernel, WHIR, math and constructor-created helper code is pinned. Calls use
`STATICCALL`; frame bounds restrict register updates and prevent replacing proof
bytes or the expected statement. Partial installation does not authorize proof
acceptance. Metis `L1Settlement` builds the public values from its authenticated
state and accepted predecessor. The verifier of the proof configuration appends
its four words, and the digest is `sha256` of those bytes.

### Compiler tuning

Register promotion, bounded linear deferral and identity-product branches are
build choices recorded in the external build plan. Optional tuning applies to
one symbolic program. Lazy linear lanes remain bounded below `2*p`, and strict
uses/exported results reduce canonically. Identity-branch intervals cannot select
a lazy-linear kernel. The compiler checks range order, bounds and prerequisites.

Kernels and the generated tail hold a quintic extension element with coefficient
`i` at bit `51*i` of one word and multiply two of them with two `MULMOD`s modulo
`2^255 + 2^102 - 1`, which folds `X^5 = 1 - X^2` into the integer product.
Registers cross kernel boundaries in the packed 32-bit form, and the proof
cache holds one 32-byte word per operand. The first factor may have coefficients
up to `2^32`; the second must be below `1.25*p`.

A frozen external `native.json` records kernel boundaries, options and tuning.
Reconstruction must match the approved sources/bytecode. Approving a new build
requires its full profile, module hashes, output statement and transaction/code
limits; copying interval numbers does not approve another computation.

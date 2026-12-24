# ziren-metis

ziren-metis contains the proposed [Metis](https://github.com/metisl2/metis) validity
bridge and the Solidity verifier for [Ziren](https://github.com/ProjectZKM/Ziren)
compact shrink proofs. Ziren supplies the proof system through a pinned
Cargo dependency; ziren-metis supplies the exporter, on-chain verifier and bridge design.

| Read | Purpose |
| --- | --- |
| [Settlement proof](docs/settlement.md) | How Metis settles on L1 as implemented: publication, `acceptRange` and its public values, the four programs, the verifier and measured costs |
| [Metis verifier adapter](contracts/metis-verifier/) | The verifier of one proof configuration of `L1Settlement`: it pins the Ziren verifier, the four programs and the network configuration |
| [Solidity verifier](contracts/ziren-shrink-verifier/) | Shrink proof verification, encoding, deployment and its `IZKMVerifier` entry |
| [Metis DA guest](docs/guest/da.md) | Ziren guest proving a Batch's blobs are the ones its versioned hashes commit to (KZG) and decode to its Manifest's records |
| [Metis signature guest](docs/guest/signature.md) | Ziren guest proving that every signature obligation of a Batch's heights is met: the winning Bid, the block and the key-reveal proofs of possession |
| [Metis range guest](docs/guest/range.md) | Ziren guest replaying consecutive heights of one Batch with the Metis STF, from Genesis or an accepted parent |
| [Metis aggregation guest](docs/guest/aggregation.md) | Ziren guest joining the DA, signature and range proofs of contiguous Batches into one settlement proof and authenticating the L1 history they used under a registered checkpoint |
| [Metis prover service](docs/prover.md) | Indexes L1Settlement, proves Batches with the four guests and settles them with `acceptRange` (Postgres state machine) |
| [Upgrades](docs/upgrade.md) | Moving a running settlement to new guests, a new Ziren version, a changed network configuration or a new protocol version, and the tools it uses |
| [L1 anchor authentication](docs/l1-anchor.md) | How a settlement proof authenticates the L1 anchors of its replay without a light client: the registered checkpoint, the execution chain, and what changes from Gloas on |
| [End-to-end runs](docs/e2e.md) | Settlements on a local L1 devnet with real proofs, and what they measured |
| [Shrink verifier](docs/shrink-verifier.md) | Generate a Ziren proof, export, build and verify on a local EVM |

The Solidity backend verifies `CompactShrink<Keccak256Suite>` proofs of
Ziren at the revision Cargo pins, whose challenges are in the quintic extension
(wire format v2). It does not verify proofs of earlier revisions,
whose challenges are in the quartic extension.
Metis `L1Settlement` calls the verifier of a proof configuration, here a
`MetisZirenVerifier`. That one calls `verifyProof(aggregationVkey, publicValues, proof)`
on the `IZKMVerifier` of [zkm-contracts](https://github.com/ProjectZKM/zkm-contracts) it was
deployed with: a released Groth16 or PLONK verifier, or the entry of the Solidity backend.
The submodule `contracts/lib/zkm-contracts` gives the contracts here that interface, and
the tests of the Solidity backend its gateway.
Clone with `--recurse-submodules`, or run `git submodule update --init --recursive`.
Settlement itself (DA publication, history checkpoints, the proof's public values,
the proof configurations, the Accepted cursor) is Metis `L1Settlement`; that the
publications cover each Batch is part of the proof; this repository
supplies the guests and the prover that make the proof, the verifier of a proof
configuration, which holds the program keys, and the shrink verifier.
The Metis guests remain proposals. Cargo defines the
Ziren revision; all generated proofs, verifier builds and measurements stay
outside the repository.

Derived code retains [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) licensing.

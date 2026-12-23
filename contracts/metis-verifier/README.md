# Metis verifier adapter

`MetisZirenVerifier` is the verifier of one proof configuration of Metis
`L1Settlement`: the contract `acceptRange` asks whether a proof is of the
public values it built. It holds what the settlement does not know, as
immutables:

| Immutable | Value |
| --- | --- |
| `verifier`, `verifierHash` | The Ziren verifier (`IZKMVerifierWithHash` of zkm-contracts, not a gateway) and its `VERIFIER_HASH` at deployment |
| `aggregationVkey` | Key of the aggregation program |
| `rangeVkeyCommitment`, `daVkeyCommitment`, `signatureVkeyCommitment` | Key commitments of the three programs the aggregation program verifies proofs of |
| `configHash` | Hash of the network configuration the range program replays under |
| `protocolVersion`, `historyVersion` | The versions the configuration is approved for |
| `programCommitment`, `proofConfigHash` | Metis's commitment to the program, and the key of `L1Settlement.proofConfigs` those values make |

`verify(publicValues, proof)` answers false unless the values are the 28
words of `SettlementPublicValues` with its own `proofConfigHash`. It then
appends the three key commitments and the configuration hash, which the
aggregation program commits after the settlement's words, and calls
`verifyProof(aggregationVkey, thoseBytes, proof)` on the Ziren verifier. A
proof the Ziren verifier refuses reverts, which the settlement takes as a
refusal.

Nothing can be changed after deployment. Another program, Ziren verifier or
network configuration is another deployment with another `proofConfigHash`,
which the settlement's upgrade owner approves
([Upgrades](../../docs/upgrade.md)). [Settlement proof](../../docs/settlement.md#verifier-adapter)
describes the hashes.

| File | |
| --- | --- |
| [`src/MetisZirenVerifier.sol`](src/MetisZirenVerifier.sol) | The adapter |
| [`src/MetisConfig.sol`](src/MetisConfig.sol) | The configuration hash, the L1 authority hash, Metis's program commitment and `productionProofConfigHash` |
| [`script/Deploy.s.sol`](script/Deploy.s.sol) | Deploys an adapter from the document `proof-config` prints |
| [`test/MetisZirenVerifier.t.sol`](test/MetisZirenVerifier.t.sol) | Vectors shared with the prover (`prover/src/proof_config.rs`), and the adapter against a stand-in Ziren verifier |

```sh
forge test --root contracts/metis-verifier
```

The same adapter is deployed against Metis's compiled `L1Settlement`,
approved and disabled in `prover/tests/l1.rs`.

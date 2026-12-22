# Metis settlement proof

Metis settles on Ethereum through its `L1Settlement` contract: Batches of Metis history are published in blobs, and a range of them is accepted once a Ziren proof shows that the published data is the history the network signed and that replaying it gives the claimed state. This page describes that path as it is implemented, and what this repository contributes to it.

| Part | Where |
| --- | --- |
| `L1Settlement`, `HistoryRegistry`, the Metis node, the Batch format, the bridge | The [Metis repository](https://github.com/metisl2/metis) |
| The four programs a settlement proof is made of | [`guest/`](../guest/), with their checks in [`crates/`](../crates/) |
| The service that indexes L1, makes the proofs and submits them | [`prover/`](prover.md) |
| An on-chain verifier of Ziren compact shrink proofs | [`contracts/ziren-shrink-verifier/`](../contracts/ziren-shrink-verifier/) |

Deposits and withdrawals are not described here: the bridge is Metis's, and its documentation covers it ([assets](https://github.com/metisl2/metis/blob/main/docs/design/contracts/assets.md), [messages](https://github.com/metisl2/metis/blob/main/docs/design/contracts/messages.md)). A settlement proof touches the bridge in one place, the Outbox checkpoint of the anchors it commits ([Public values](#public-values)).

Metis pages this one refers to:

| Topic | Metis |
| --- | --- |
| Settlement contract, verifiers, proof configurations | [`L1Settlement.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/L1Settlement.sol), [`SettlementRange.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/SettlementRange.sol), [design](https://github.com/metisl2/metis/blob/main/docs/design/contracts/settlement.md) |
| Manifest, blob binding, publication | [`BatchManifest.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/BatchManifest.sol), [design](https://github.com/metisl2/metis/blob/main/docs/design/da-settlement/publication.md) |
| What the proof must show, Ethereum history | [design](https://github.com/metisl2/metis/blob/main/docs/design/da-settlement/proof.md), [`HistoryRegistry.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/HistoryRegistry.sol) |
| Acceptance, finality and recovery | [design](https://github.com/metisl2/metis/blob/main/docs/design/da-settlement/finality.md) |
| Deploying the contracts, running publication and settlement | [L1 deployment](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md), [DA and settlement guide](https://github.com/metisl2/metis/blob/main/docs/guides/da-settlement.md) |

## Overview

```mermaid
sequenceDiagram
    autonumber
    participant D as DA publisher
    participant S as L1Settlement
    participant H as HistoryRegistry
    participant P as Prover service
    participant N as Metis node
    participant V as Ziren verifier

    D->>S: publishDA(manifest, offset, proof of the blob hashes), blobs in the transaction
    Note over S: authenticate the blobs against blobHashesRoot,<br/>set their positions in publishedBitmap[batchID]
    H-->>H: a finalized Beacon block is registered as a checkpoint
    P->>S: index BatchRegistered, DAPublished, the Accepted cursor
    P->>N: records, witnesses, parent openings (replay RPC)
    P->>P: per Batch: DA proof, signature proof, range proofs
    P->>P: one aggregation proof for the settlement
    P->>S: acceptRange(claim, proof)
    S->>V: verifyProof(aggregationVkey, publicValues, proof)
    Note over S: store the post anchor, emit RangeAccepted
```

| Location | State |
| --- | --- |
| Ethereum blobs | The encoded records of each Batch: the data availability |
| `L1Settlement` | Per BatchID the bitmap of published blob positions; the accepted anchor; the proof configuration |
| `HistoryRegistry` | Registered checkpoints: finalized Beacon blocks, taken from EIP-4788 |
| Prover database | The L1 index and one row per proof request; nothing that cannot be rebuilt from L1 |

## Publication

A Batch is described by its Manifest ([`BatchManifest.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/BatchManifest.sol)), and its BatchID is the hash of the Manifest:

| Manifest field | Meaning |
| --- | --- |
| `networkInstanceId`, `daCodecVersion` | The network and the codec of the stream |
| `startHeight`, `endHeight`, `parentBlockId`, `lastBlockId` | The consensus heights carried, and the BlockIDs before and at the end of them |
| `replayCommitment` | Rolling commitment to the ordered unsigned records |
| `authListCommitment` | Commitment to the ordered signature obligations of those heights |
| `encodedLength` | Length of the encoded stream; the Batch has `ceil(encodedLength / 126976)` blobs |
| `blobHashesRoot` | Position-bound Merkle root of the blobs' versioned hashes |

`publishDA` is called in the transaction that carries the blobs, by an authorized publisher. The contract reads `BLOBHASH` of every blob of the transaction, checks them against `blobHashesRoot` at positions `offset..offset + count` with the supplied Merkle proof, and sets those positions in `publishedBitmap[batchID]`. The first publication of a Batch emits `BatchRegistered(batchID, manifest)`; each one emits `DAPublished(batchID, offset, count)`. A Batch of more blobs than one transaction can carry is published in several.

The contract checks the form of a Manifest (network, codec version, heights, length, source profile schedule) and that the blobs are the ones it names. It does not read the blobs. A Batch whose blobs do not decode, or decode to other records, can therefore be registered and published; it can never be settled, because no proof of it can be made. Several Batches can be registered at one height on one parent, and the first one settled decides.

A Batch holds at most 16 MiB, which is 133 blobs.

## Acceptance

```solidity
struct SettlementClaim {
    bytes32[] batches;            // IDs of the settled Batches, in height order
    bytes32 replay;               // replay commitment after the last of them
    bytes32 historyCheckpointID;  // registered checkpoint the proof read L1 under
    StateAnchor post;             // the state after the last height
}

function acceptRange(SettlementClaim calldata claim, bytes calldata proof) external;
```

`acceptRange` ([`L1Settlement.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/L1Settlement.sol)) is called by an authorized prover. It:

1. Requires `claim.post` to follow its current anchor: the consensus height advances, by at most `MAX_SETTLED_HEIGHTS` (1,024), the execution height does not go back nor advance more than the consensus height, an unchanged execution height keeps the execution state and the Outbox, and the Outbox is of the configured domain and loses nothing.
2. Requires `claim.historyCheckpointID` to be registered in `HistoryRegistry`.
3. Requires its proof configuration to be set.
4. Requires 1 to `MAX_SETTLED_BATCHES` (64) listed BatchIDs, each registered (`publishedBitmap[id] != 0`). That every position of a Batch is published is checked by the proof, not here.
5. Commits to the IDs (`batchCommitment`): `keccak256(BATCHES_TAG ‖ n ‖ id_0 ‖ … ‖ id_{n-1})`, with the number `n` of the IDs as one word. For one Batch too: the commitment is not its ID.
6. Builds the public values from its own state and the claim ([below](#public-values)).
7. Calls `verifyProof(aggregationVkey, publicValues, proof)` on the verifier of its proof configuration.
8. Stores `claim.post` as the accepted anchor and emits `RangeAccepted`, which carries the commitment and the list `batches`.

Any of these that fails, a rejected proof included, reverts with `InvalidRange`.

The commitment of step 5 fixes the list by itself: it binds the number of the IDs and each of them, so two lists have the same commitment only if they are the same list. The list in `RangeAccepted` is therefore the one the proof was made for, and a node reads the settled Batches from the event instead of searching for them. Step 4 keeps the list to IDs a node can resolve.

That every listed Batch is published in full is not checked by the transaction. The aggregation program proves it, from `publishedBitmap` in the settlement's storage at the checkpoint's L1 block.

### Public values

The proof commits the ABI encoding of 13 fields. The prover supplies four of them, in the claim; the contract takes the rest from its own state, so a proof made for another deployment, another parent or other programs commits other bytes and is rejected.

| Field | From |
| --- | --- |
| `network`, `instance`, `settlement`, `profile` | The contract: its network, settlement instance, address and settlement profile |
| `batch` | The commitment to `claim.batches` |
| `replay`, `historyCheckpointID`, `post` | The claim |
| `parent` | The contract's current anchor |
| `rollupConfigHash`, `rangeVkeyCommitment`, `daVkeyCommitment`, `signatureVkeyCommitment` | The contract's proof configuration |

A state anchor (`StateAnchor`), on this page just an anchor, is the consensus height, BlockID and state root, the execution height, block hash and state root, and the Outbox checkpoint at that height.

### Proof configuration

A proof configuration is six values: the verifier `acceptRange` calls, the key of the aggregation program, the key commitments of the range, DA and signature programs it verifies, and the rollup configuration hash. The contract stores one. The verifier is in it and not in the implementation, so a new verifier does not need a new implementation.

- Only the contract's upgrade authority sets it, through the proxy admin, or withdraws it (`withdrawProofConfig`).
- `setProgramKeys` sets the verifier and the four program keys and keeps the rollup configuration hash. It is the call for a rebuilt program or a new Ziren version, and is rejected while the configuration is withdrawn.
- `setProofConfig` sets all six values. It is the only call that changes the rollup configuration hash, for a changed network configuration, and the one that sets a configuration after a withdrawal.
- A new one replaces it at once. There is no time in which two are accepted, so proofs made under the replaced one are rejected.
- [Upgrades](upgrade.md) gives the steps of both.

The rollup configuration hash is `keccak256` over the ABI encoding of a domain tag and 12 values, in this order:

1. the network instance;
2. the chain ID;
3. the execution profile;
4. the two Hub upgrade heights;
5. the execution height of Genesis;
6. whether there is an Outbox, and its initial domain;
7. whether a successor domain is scheduled, its activation height and the domain;
8. the hash of the L1 authority.

Absent values are zero. The range program takes the configuration as input and commits this hash ([`crates/range`](../crates/range/src/lib.rs)).

The hash of the L1 authority is `keccak256` over the ABI encoding of its own domain tag and the fields of `authority.json` that the replay reads, 52 words in this order:

1. the Beacon preset (0 mainnet, 1 minimal);
2. the execution chain ID;
3. the hash of the execution Genesis block;
4. the Beacon Genesis time and validators root;
5. the seconds of a slot;
6. the Fulu and Gloas activation epochs;
7. the root of the light client's checkpoint header;
8. the Fulu fork version, and whether there is a Gloas fork version and that version;
9. whether Osaka has an activation time and that time, and the same for Amsterdam;
10. for each of Cancun, Prague and BPO1 to BPO5: whether it has an activation time and that time, and whether it has a blob schedule and the schedule's maximum and base fee update fraction.

The prover parses `authority.json` into these fields and the range program takes them as input, so it cannot read a field the hash does not cover. Other fields of the file, the order of its keys and its spacing do not change the hash.

## Programs

| Program | Per | Shows |
| --- | --- | --- |
| [DA](guest/da.md) | Batch | The blobs are the ones `blobHashesRoot` commits to, each bound to its versioned hash by a KZG opening, and they decode to exactly the records and signature obligations the Manifest commits to |
| [Signature](guest/signature.md) | Batch | The heights the Manifest names were signed by the network: every signature of the signed records verifies, and the obligations fold to `authListCommitment` |
| [Range](guest/range.md) | Some consecutive heights of one Batch | Replaying the records with the Metis state transition, from Genesis or the parent's state, gives the post anchor; the L1 sources the replay read are committed as History Facts |
| [Aggregation](guest/aggregation.md) | Settlement | The proofs above verify under the committed keys and join: the Batches are contiguous from the parent anchor, the range proofs of each Batch chain to its commitments, every Batch is published in full, and every History Fact is finalized L1 history under the named checkpoint |

DA, signature and range proofs are compressed Ziren proofs; the aggregation proof verifies them recursively and is the one L1 checks. [How a settlement proof authenticates L1 anchors](l1-anchor.md) describes the last check of the aggregation program.

The DA and range programs read the same records by commitment, not by content: the DA proof commits the replay commitment of the records its blobs decode to, and the range proofs of the Batch must chain to it. Published data and proven execution therefore cannot differ.

### Blob authentication

Production rollups bind blob contents in one of three ways (research date 2026-10-28):

| Family | Projects | L1 cost per proof |
| --- | --- | --- |
| Circuit evaluates the blob at a hash-derived point; L1 calls the point-evaluation precompile per blob | Scroll v1 to v6, zkSync Era, Linea, Starknet | 50,000 gas per blob |
| Guest or circuit verifies the KZG opening itself | Scroll v7, Taiko, ZKsync OS | None |
| Batched equivalence, one precompile call per proof | Aztec | 50,000 gas |

The DA program is of the second family. Per blob it:

1. derives a point from the whole blob and its position;
2. evaluates the blob polynomial there;
3. checks that the KZG proof opens the commitment of the versioned hash to that value.

All openings of a Batch are checked with one batched pairing check. Per-blob precompile calls would grow with a Batch of up to 133 blobs, and with the number of Batches of a settlement. Ziren provides BLS12-381 G1 and field syscalls but no pairing chip; patched [`kzg-rs`](https://github.com/ziren-patches/kzg-rs) and [`bls12_381`](https://github.com/ziren-patches/bls12_381) build the pairing from those.

## Verifier

`L1Settlement` calls an `IZKMVerifier` of [zkm-contracts](https://github.com/ProjectZKM/zkm-contracts), normally a `ZKMVerifierGateway` that routes a proof by its selector.

| Terminal | Verifier | Trusted setup |
| --- | --- | --- |
| Groth16, PLONK | The released Ziren verifiers of zkm-contracts | Groth16: circuit-specific. PLONK: universal |
| Compact shrink | [`contracts/ziren-shrink-verifier/`](../contracts/ziren-shrink-verifier/), whose entry answers `verifyProof` itself | None |

The prover service makes Groth16, PLONK or compact shrink aggregation proofs (`AGGREGATION_PROOF_MODE`). For a shrink proof it sends the first packet to `prepare` of the shrink verifier, then submits to `acceptRange` the verifier's selector followed by the second packet; see [the prover service's page](prover.md#shrink-proofs).

### Verification cost

Settlements on a local devnet (2026-12-11), with Batches of one or two heights and no Outbox. `acceptRange` then also took the name of a proof configuration; the call is 32 bytes shorter now:

| Settlement | Verifier | Gas | Calldata |
| --- | --- | --- | --- |
| 1 Batch | Groth16 (`ZKMVerifierGroth16`, called directly) | 1,296,983 | 900 bytes |
| 3 Batches, one `acceptRange` | Groth16 | 1,219,760 | 964 bytes |
| 1 Batch | Development fixture, no proof verified | 1,090,547 | 644 bytes |
| 3 Batches, one `acceptRange` | Development fixture | 1,013,325 | 708 bytes |

The gas is that of the whole transaction. Each further Batch adds 32 bytes of calldata and one storage read; the proof does not grow. A devnet that runs Gloas is past Osaka on its execution chain, and its gas is not Osaka's: a Groth16 settlement that took 1,288,193 gas on such a devnet took 507,750 on an Osaka node ([measurement](e2e.md#gas-under-osaka)).

The compact shrink verifier used **15,817,400 gas** for a small test program, including the 3,433,032 calldata gas of its 219 KB packet, on a local Osaka node enforcing the 16,777,216-gas transaction cap. That is the verifier called directly. As the settlement's `rangeVerifier`, with no gateway, a settlement fits the cap on a devnet past Osaka when the proof is sent as a depth-first packet: its `acceptRange` used 16,088,579 gas and needs a gas limit of about 16,292,700. It is 204,740 bytes, though, more than a node's transaction pool takes, and was not sent ([measurement](e2e.md#the-shrink-mode-of-the-service)). The verifier therefore also takes the proof in two transactions, each within the pool's limit: called directly, `prepare` used 12,364,158 gas with 90,788 bytes of calldata and the verification of the second packet 4,857,450 with 121,476. No settlement has been sent that way yet. [Its README](../contracts/ziren-shrink-verifier/README.md) breaks the figure down.

Not measured: publication (`publishDA`) at representative Batch sizes, proving time and cost of full Batches, and a settlement on a network with an Outbox.

## Settling several Batches

Publication continues with every Batch; acceptance need not follow each one. One `acceptRange` settles up to 64 contiguous Batches over up to 1,024 consensus heights, at the proving cost of all of them and the L1 cost of one verification. The service settles once `MIN_SETTLEMENT_BATCHES` leading Batches have their proofs, or `MAX_SETTLEMENT_DELAY` seconds after the proofs of the first were complete, and takes at most `MAX_SETTLEMENT_BATCHES`.

The contract limits a settlement to 64 Batches (`MAX_SETTLED_BATCHES`) over 1,024 consensus heights (`MAX_SETTLED_HEIGHTS`). Proving capacity bounds it further in practice: every Batch needs its own DA, signature and range proofs.

# Metis settlement proof

Metis settles on Ethereum through its `L1Settlement` contract: Batches of Metis history are published in blobs, and a range of them is accepted once a Ziren proof shows that the published data is the history the network signed and that replaying it gives the claimed state. This page describes that path as it is implemented, and what this repository contributes to it.

| Part | Where |
| --- | --- |
| `L1Settlement`, `HistoryRegistry`, the Metis node, the Batch format, the bridge | The [Metis repository](https://github.com/metisl2/metis) |
| The four programs a settlement proof is made of | [`guest/`](../guest/), with their checks in [`crates/`](../crates/) |
| The service that indexes L1, makes the proofs and submits them | [`prover/`](prover.md) |
| The verifier `L1Settlement` calls for a proof configuration | [`contracts/metis-verifier/`](../contracts/metis-verifier/) |
| An on-chain verifier of Ziren compact shrink proofs | [`contracts/ziren-shrink-verifier/`](../contracts/ziren-shrink-verifier/) |

Deposits and withdrawals are not described here: the bridge is Metis's, and its documentation covers it ([assets](https://github.com/metisl2/metis/blob/main/docs/design/contracts/assets.md), [messages](https://github.com/metisl2/metis/blob/main/docs/design/contracts/messages.md)). A settlement proof touches the bridge in one place, the Outbox checkpoint of the anchors it commits ([Public values](#public-values)).

Metis pages this one refers to:

| Topic | Metis |
| --- | --- |
| Settlement contract, verifiers, proof configurations | [`L1Settlement.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/L1Settlement.sol), [`SettlementRange.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/SettlementRange.sol), [`SettlementConfig.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/SettlementConfig.sol), [design](https://github.com/metisl2/metis/blob/main/docs/design/contracts/settlement.md) |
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
    participant A as Verifier adapter
    participant V as Ziren verifier

    D->>S: publishDA(manifest, groupIndex, proof of the group), blobs in the transaction
    Note over S: authenticate the blobs against blobHashesRoot,<br/>set their positions in publishedBitmap[batchID]
    P->>S: index BatchRegistered, DAPublished, read the Accepted cursor
    P->>N: records, witnesses, parent openings (replay RPC)
    P->>P: per Batch: DA proof, signature proof, range proofs
    P->>H: registerFinalizedCheckpoint, if no registered checkpoint is late enough
    P->>P: one aggregation proof for the settlement
    P->>S: acceptRange(proofConfigHash, claim, proof)
    S->>A: verify(publicValues, proof)
    A->>V: verifyProof(aggregationVkey, publicValues ‖ four program words, proof)
    Note over S: store the Accepted record, emit RangeAccepted
```

| Location | State |
| --- | --- |
| Ethereum blobs | The encoded records of each Batch: the data availability |
| `L1Settlement` | Per BatchID the bitmap of published blob positions; the Accepted records; the proof configurations; the protocol schedule |
| `HistoryRegistry` | Registered checkpoints: finalized Beacon blocks, authenticated against EIP-4788 |
| Verifier adapter | The Ziren verifier, the four programs and the network configuration of one proof configuration, immutable |
| Prover database | The L1 index and one row per proof request; nothing that cannot be rebuilt from L1 |

## Publication

A Batch is described by its Manifest ([`BatchManifest.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/BatchManifest.sol)), eight words, and its BatchID is a hash over them:

| Manifest field | Meaning |
| --- | --- |
| `networkInstanceId` | The network |
| `codecAndLength` | The codec version of the stream and its encoded length; the Batch has `ceil(encodedLength / 130048)` blobs |
| `range` | The consensus heights carried and the execution times of the first and the last of them, four 64-bit values |
| `parentBlockId`, `lastBlockId` | The BlockIDs before and at the end of the heights |
| `replayCommitment` | Rolling commitment to the ordered unsigned records |
| `authListCommitment` | Commitment to the ordered signature obligations of those heights |
| `blobHashesRoot` | Position-bound Merkle root of the blobs' versioned hashes, over groups of six |

`publishDA(manifest, groupIndex, proof)` is called in the transaction that carries the blobs, by an authorized publisher. A Batch is published group by group: group `groupIndex` is the blobs at positions `6 × groupIndex` onwards, six of them or what is left in the last group, and the transaction carries exactly those. The contract reads their `BLOBHASH`es, checks the group against `blobHashesRoot` with the supplied Merkle proof, and sets the positions in `publishedBitmap[batchID]`. The first publication of a Batch emits `BatchRegistered(batchID, manifest)`; each one emits `DAPublished(batchID, groupIndex)`. `publishDACompact` continues a registered Batch without repeating its Manifest.

At registration the contract checks the form of a Manifest: its network and codec version, its heights and times, its length, and that the protocol schedule gives its first and last execution time the same protocol version. It checks that the blobs are the ones the Manifest names. It does not read the blobs. A Batch whose blobs do not decode, or decode to other records, can therefore be registered and published; it can never be settled, because no proof of it can be made. Several Batches can be registered at one height on one parent, and the first one settled decides.

A Batch holds at most 256 blobs, 33,292,288 bytes of stream.

## Acceptance

```solidity
struct SettlementClaim {
    bytes32[] batches;            // IDs of the settled Batches, in height order
    bytes32 range;                // first and last height, first and last execution time
    bytes32 replayCommitment;     // the Batches' replay commitments, folded
    bytes32 historyCheckpointID;  // registered checkpoint the proof read L1 under
    StateAnchor post;             // the state after the last height
}

function acceptRange(bytes32 proofConfigHash, SettlementClaim calldata claim, bytes calldata proof) external;
```

`acceptRange` ([`L1Settlement.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/L1Settlement.sol)) is called by an authorized prover. It:

1. Requires 1 to `MAX_BATCHES` (64) BatchIDs, and `claim.range` to start at the height after the last accepted one, to hold at least one height per Batch, and not to go back in execution time.
2. Reads the protocol version of the range from its schedule, and requires the first and the last execution time to have the same one.
3. Requires `proofConfigHash` to name an enabled proof configuration of that protocol version and of the history version `claim.historyCheckpointID` was registered under in `HistoryRegistry`. An unregistered checkpoint has none.
4. Requires `claim.post` to follow its current anchor: it is at the last height of the range, the execution height does not go back nor advance more than the consensus height, an unchanged execution height keeps the execution state and the Outbox, and the Outbox is of the configured domain and loses nothing.
5. Reads `publishedBitmap` of every listed Batch and requires it not to be zero. That every position of a Batch is published is checked by the proof, which commits to the bitmaps read here.
6. Builds the public values from its own state and the claim ([below](#public-values)).
7. Calls `verify(publicValues, proof)` on the verifier of the proof configuration, as a static call.
8. Stores the Accepted record under the last height and emits `RangeAccepted`, which carries the commitment to the Batches and the list `batches`.

Any of these that fails, a rejected proof included, reverts with `InvalidRange`.

The contract sets no limit on the heights of one settlement. The service does (`MAX_SETTLEMENT_HEIGHTS`), which bounds the range proofs one aggregation verifies and the L1 history its checkpoint has to reach back over.

### Public values

The settlement builds the ABI encoding of ten fields, 28 words. The prover supplies the claim; the contract takes the rest from its own state, so a proof made for another deployment, another parent or another proof configuration is of other bytes and is rejected.

| Field | From |
| --- | --- |
| `network`, `instance` | The contract: its network and settlement instance |
| `proofConfigHash` | The argument, which step 3 has found enabled |
| `scheduleCommitment` | The contract: the commitment to its protocol schedule up to the version of the range |
| `batchCommitment` | The commitment to `claim.batches`: `keccak256(tag ‖ n ‖ id_0 ‖ … ‖ id_{n-1})`, with the number `n` of the IDs as one word. For one Batch too: the commitment is not its ID |
| `replayCommitment`, `historyCheckpointID`, `post` | The claim |
| `rangePublicationCommitment` | `claim.range` and the bitmaps the contract read for the Batches |
| `parent` | The contract's current anchor |

A state anchor (`StateAnchor`), on this page just an anchor, is the consensus height, BlockID and state root, the execution height, block hash and state root, and the Outbox checkpoint at that height: ten words.

The commitment to the Batches fixes the list by itself: it binds the number of the IDs and each of them, so two lists have the same commitment only if they are the same list. The list in `RangeAccepted` is therefore the one the proof was made for, and a node reads the settled Batches from the event instead of searching for them.

The aggregation program computes `rangePublicationCommitment` with the full bitmap of every Batch: all of the positions the Batch's DA proof counted, and no other. The settlement computes it with the bitmaps it holds. The two are equal only when every listed Batch is published in full.

### Proof configuration

`L1Settlement` holds proof configurations by their hash, `proofConfigs(proofConfigHash)`: a verifier, a protocol version, a history version, and whether it is enabled. Several can be enabled at once, for instance two protocol versions around an upgrade.

- Only the contract's upgrade owner, the owner of its proxy admin, approves one (`approveProofConfig`) or disables one (`disableProofConfig`). The settlement's owner cannot.
- A hash is used once. A disabled configuration stays disabled, and no other can take its hash.
- The hash is not chosen. The settlement recomputes it (`productionProofConfigHash` of [`SettlementConfig.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/SettlementConfig.sol)) from the protocol version, the DA codec version, the history version, the layout of the public values and a commitment to the program, and a production settlement also requires the verifier to answer the same hash from its `proofConfigHash()`.
- [Upgrades](upgrade.md) gives the steps.

The program commitment is over four values (`SettlementProgram`):

| Value | For a Ziren proof |
| --- | --- |
| `aggregationProgramID` | The key of the aggregation program |
| `childProgramsCommitment` | A hash of the key commitments of the range, DA and signature programs and of the configuration hash |
| `verificationKeyCommitment` | `VERIFIER_HASH` of the Ziren verifier |
| `backendJournalSchema` | A tag for what the aggregation program commits: the settlement's public values, then the four words below |

### Verifier adapter

The settlement does not know Ziren, its program keys or the network configuration the range program replays under. [`MetisZirenVerifier`](../contracts/metis-verifier/src/MetisZirenVerifier.sol) holds them for one proof configuration, as immutables: the Ziren verifier, the aggregation key, the three key commitments, the configuration hash, the two versions, and the `proofConfigHash` those make.

The aggregation program commits the settlement's 28 words followed by four of its own: the key commitments of the range, DA and signature programs whose proofs it verified, and the configuration hash of its range proofs. `verify(publicValues, proof)` of the adapter:

1. answers false unless the public values are 28 words whose `proofConfigHash` is its own;
2. appends its own four words;
3. calls `verifyProof(aggregationVkey, thoseBytes, proof)` on the Ziren verifier.

A proof therefore passes only if it is of the settlement's values and of the adapter's programs and configuration. Nothing of an adapter can be changed: another program, another Ziren verifier or another network configuration is another adapter with another hash.

The configuration hash is `keccak256` over the ABI encoding of a domain tag and three values: the execution chain ID, the execution height of Genesis, and the hash of the L1 authority. The network instance is not in it, because it is a public value; nor is the Outbox domain, which the settlement checks in the anchors; nor the protocol schedule, which a proof commits to by itself. The range program takes the configuration as input and commits this hash ([`crates/range`](../crates/range/src/lib.rs)), and [`MetisConfig.sol`](../contracts/metis-verifier/src/MetisConfig.sol) computes the same.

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

### Protocol versions

The settlement holds the network's protocol schedule: the initial version and the upgrades appended since, each with the execution time it starts at. A Batch is of one version, and so is a settlement. Every program takes the schedule up to its version as input, reads the records under that version's rules, and commits the commitment to that schedule, which the settlement compares with its own.

A proof configuration names one protocol version, and a service runs under one proof configuration. At an upgrade the Batches of the next version are settled by a service of that version's configuration ([Upgrades](upgrade.md)).

### History checkpoints

A range proof reads Ethereum through L1 sources, and the aggregation program authenticates them under one finalized Beacon block, a checkpoint registered in `HistoryRegistry` ([L1 anchor authentication](l1-anchor.md)). The registry takes a checkpoint from anyone who shows it finalized under a Beacon root L1 itself holds (EIP-4788), and records the history version it was registered under.

The settlement's history version says how a proof authenticates history under a checkpoint. These programs take checkpoints of version 1, as registered, and authenticate history under them along the execution chain: from the checkpoint's block back over parent hashes. Metis's specification gives another method for version 1, membership under the checkpoint's Beacon state root; [L1 anchor authentication](l1-anchor.md#why-the-execution-chain) compares the two.

## Programs

| Program | Per | Shows |
| --- | --- | --- |
| [DA](guest/da.md) | Batch | The blobs are the ones `blobHashesRoot` commits to, each bound to its versioned hash by a KZG opening, and they decode to exactly the records and signature obligations the Manifest commits to |
| [Signature](guest/signature.md) | Batch | The heights the Manifest names were signed by the network: every signature of the signed records verifies, and the obligations fold to `authListCommitment` |
| [Range](guest/range.md) | Some consecutive heights of one Batch | Replaying the records with the Metis state transition, from Genesis or the parent's state, gives the post anchor; the L1 sources the replay read are committed as History Facts |
| [Aggregation](guest/aggregation.md) | Settlement | The proofs above verify under the committed keys and join: the Batches are contiguous from the parent anchor and of one protocol version, the range proofs of each Batch chain to its commitments, the publication commitment is of every blob of every Batch, and every History Fact is finalized L1 history under the named checkpoint |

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

All openings of a Batch are checked with one batched pairing check. Per-blob precompile calls would grow with a Batch of up to 256 blobs, and with the number of Batches of a settlement. Ziren provides BLS12-381 G1 and field syscalls but no pairing chip; patched [`kzg-rs`](https://github.com/ziren-patches/kzg-rs) and [`bls12_381`](https://github.com/ziren-patches/bls12_381) build the pairing from those.

## Verifier

The adapter of a proof configuration calls an `IZKMVerifier` of [zkm-contracts](https://github.com/ProjectZKM/zkm-contracts): a Ziren verifier itself, whose `VERIFIER_HASH` the adapter pins. A `ZKMVerifierGateway` has none and cannot be named.

| Terminal | Verifier | Trusted setup |
| --- | --- | --- |
| Groth16, PLONK | The released Ziren verifiers of zkm-contracts | Groth16: circuit-specific. PLONK: universal |
| Compact shrink | [`contracts/ziren-shrink-verifier/`](../contracts/ziren-shrink-verifier/), whose entry answers `verifyProof` itself | None |

The prover service makes Groth16, PLONK or compact shrink aggregation proofs (`AGGREGATION_PROOF_MODE`). For a shrink proof it sends the first packet to `prepare` of the shrink verifier, then submits to `acceptRange` the verifier's selector followed by the second packet; see [the prover service's page](prover.md#shrink-proofs). The settlement's call of the adapter is a static call, which the second packet's verification is: it reads what `prepare` stored.

### Verification cost

Settlements on a local devnet (2026-12-11), with Batches of one or two heights and no Outbox. They were made against an earlier settlement contract, whose `acceptRange` called the Ziren verifier itself and whose claim was one word shorter; they have not been measured again with the verifier adapter:

| Settlement | Verifier | Gas | Calldata |
| --- | --- | --- | --- |
| 1 Batch | Groth16 (`ZKMVerifierGroth16`, called directly) | 1,296,983 | 900 bytes |
| 3 Batches, one `acceptRange` | Groth16 | 1,219,760 | 964 bytes |
| 1 Batch | Development fixture, no proof verified | 1,090,547 | 644 bytes |
| 3 Batches, one `acceptRange` | Development fixture | 1,013,325 | 708 bytes |

The gas is that of the whole transaction. Each further Batch adds 32 bytes of calldata and one storage read; the proof does not grow. A devnet that runs Gloas is past Osaka on its execution chain, and its gas is not Osaka's: a Groth16 settlement that took 1,288,193 gas on such a devnet took 507,750 on an Osaka node ([measurement](e2e.md#gas-under-osaka)).

The compact shrink verifier used **15,817,400 gas** for a small test program, including the 3,433,032 calldata gas of its 219 KB packet, on a local Osaka node enforcing the 16,777,216-gas transaction cap. That is the verifier called directly. As that settlement's verifier, with no gateway, a settlement fits the cap on a devnet past Osaka when the proof is sent as a depth-first packet: its `acceptRange` used 16,088,579 gas and needs a gas limit of about 16,292,700. It is 204,740 bytes, though, more than a node's transaction pool takes, and was not sent ([measurement](e2e.md#the-shrink-mode-of-the-service)). The verifier therefore also takes the proof in two transactions, each within the pool's limit: called directly, `prepare` used 12,364,158 gas with 90,788 bytes of calldata and the verification of the second packet 4,857,450 with 121,476. The service has settled that way on a devnet, through the adapter: `prepare` used 12,439,414 gas and `acceptRange` 7,904,152 ([run](e2e.md#under-a-proof-configuration)). [Its README](../contracts/ziren-shrink-verifier/README.md) breaks the figure down.

Not measured: publication (`publishDA`) at representative Batch sizes, proving time and cost of full Batches, and a settlement on a network with an Outbox.

## Settling several Batches

Publication continues with every Batch; acceptance need not follow each one. One `acceptRange` settles up to 64 contiguous Batches of one protocol version, at the proving cost of all of them and the L1 cost of one verification. The service settles once `MIN_SETTLEMENT_BATCHES` leading Batches have their proofs, or `MAX_SETTLEMENT_DELAY` seconds after the proofs of the first were complete, and takes at most `MAX_SETTLEMENT_BATCHES` Batches over at most `MAX_SETTLEMENT_HEIGHTS` consensus heights.

The contract limits a settlement to 64 Batches (`MAX_BATCHES`). Proving capacity bounds it further in practice: every Batch needs its own DA, signature and range proofs.

# Metis settlement proof

Metis settles on Ethereum through its `L1Settlement` contract:

1. Batches of Metis history are published in blobs.
2. A range of Batches is accepted once a Ziren proof shows that the published data is the history the network signed, and that replaying it gives the claimed state.

This page describes that path and what this repository contributes to it.

| Part | Where |
| --- | --- |
| `L1Settlement`, `HistoryRegistry`, the Metis node, the Batch format, the bridge | The [Metis repository](https://github.com/metisl2/metis) |
| The four programs a settlement proof is made of | [`guest/`](../guest/), with their checks in [`crates/`](../crates/) |
| The service that indexes L1, makes the proofs and submits them | [`prover/`](prover.md) |
| The verifier `L1Settlement` calls for a proof configuration | [`contracts/metis-verifier/`](../contracts/metis-verifier/) |
| An on-chain verifier of Ziren compact shrink proofs | [`contracts/ziren-shrink-verifier/`](../contracts/ziren-shrink-verifier/) |

Deposits and withdrawals are not covered here. The bridge is Metis's ([assets](https://github.com/metisl2/metis/blob/main/docs/design/contracts/assets.md), [messages](https://github.com/metisl2/metis/blob/main/docs/design/contracts/messages.md)). A settlement proof touches it in one place: the Outbox checkpoint of the anchors it commits ([Public values](#public-values)).

Related Metis pages:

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

A Batch is described by its Manifest ([`BatchManifest.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/BatchManifest.sol)), eight words. Its BatchID is a hash over them.

| Manifest field | Meaning |
| --- | --- |
| `networkInstanceId` | The network |
| `codecAndLength` | The codec version of the stream and its encoded length; the Batch has `ceil(encodedLength / 130048)` blobs |
| `range` | The consensus heights carried and the execution times of the first and the last of them, four 64-bit values |
| `parentBlockId`, `lastBlockId` | The BlockIDs before and at the end of the heights |
| `replayCommitment` | Rolling commitment to the ordered unsigned records |
| `authListCommitment` | Commitment to the ordered signature obligations of those heights |
| `blobHashesRoot` | Position-bound Merkle root of the blobs' versioned hashes, over groups of six |

An authorized publisher calls `publishDA(manifest, groupIndex, proof)` in the transaction that carries the blobs. A Batch is published group by group:

- Group `groupIndex` is the blobs at positions `6 × groupIndex` onwards: six of them, or what is left in the last group. The transaction carries exactly those.
- The contract reads their `BLOBHASH`es, checks the group against `blobHashesRoot` with the Merkle proof, and sets the positions in `publishedBitmap[batchID]`.
- The first publication of a Batch emits `BatchRegistered(batchID, manifest)`. Every publication emits `DAPublished(batchID, groupIndex)`.
- `publishDACompact` continues a registered Batch without repeating its Manifest.

At registration the contract checks the form of the Manifest: network, codec version, heights, times, length, and that the protocol schedule gives its first and last execution time the same protocol version. It also checks that the blobs are the ones the Manifest names.

The contract does not read the blobs. A Batch whose blobs do not decode, or decode to other records, can be registered and published, but it can never be settled, because no proof of it exists. Several Batches can be registered at one height on one parent. The first one settled wins.

A Batch holds at most 256 blobs, which is 33,292,288 bytes of stream.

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

An authorized prover calls `acceptRange` ([`L1Settlement.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/L1Settlement.sol)). The contract:

1. Requires 1 to `MAX_BATCHES` (64) BatchIDs. `claim.range` must start at the height after the last accepted one, hold at least one height per Batch, and not go back in execution time.
2. Reads the protocol version of the range from its schedule. The first and the last execution time must have the same version.
3. Requires `proofConfigHash` to name an enabled proof configuration with that protocol version and with the history version `claim.historyCheckpointID` was registered under in `HistoryRegistry`. An unregistered checkpoint has no history version, so it fails.
4. Requires `claim.post` to follow its current anchor:
   - it is at the last height of the range;
   - the execution height does not go back, and does not advance more than the consensus height;
   - an unchanged execution height keeps the execution state and the Outbox;
   - the Outbox is of the configured domain and loses nothing.
5. Reads `publishedBitmap` of every listed Batch and requires it to be non-zero. The proof commits to the bitmaps read here, and that is what shows every position is published.
6. Builds the public values from its own state and the claim ([below](#public-values)).
7. Calls `verify(publicValues, proof)` on the proof configuration's verifier, as a static call.
8. Stores the Accepted record under the last height and emits `RangeAccepted`, with the Batch commitment and the list `batches`.

Any failure, including a rejected proof, reverts with `InvalidRange`.

Neither the contract nor the service limits the heights of one settlement. They are bounded only through the Batches: at most 64, each as large as its blobs hold.

### Public values

The settlement builds the ABI encoding of ten fields, 28 words. The prover supplies the claim, and the contract takes the rest from its own state. A proof made for another deployment, another parent or another proof configuration therefore commits other bytes and is rejected.

| Field | From |
| --- | --- |
| `network`, `instance` | The contract: its network and settlement instance |
| `proofConfigHash` | The argument, checked in step 3 |
| `scheduleCommitment` | The contract: the commitment to its protocol schedule up to the range's version |
| `batchCommitment` | The commitment to `claim.batches`: `keccak256(tag ‖ n ‖ id_0 ‖ … ‖ id_{n-1})`, with the number of IDs `n` as one word. For one Batch too, so the commitment is not its ID |
| `replayCommitment`, `historyCheckpointID`, `post` | The claim |
| `rangePublicationCommitment` | `claim.range` and the bitmaps the contract read for the Batches |
| `parent` | The contract's current anchor |

A state anchor (`StateAnchor`, here just "anchor") is ten words: the consensus height, BlockID and state root; the execution height, block hash and state root; and the Outbox checkpoint at that height.

The Batch commitment binds the number of IDs and each ID, so two lists have the same commitment only if they are the same list. The list in `RangeAccepted` is therefore the one the proof was made for, and a node can read the settled Batches from the event.

The aggregation program computes `rangePublicationCommitment` with the full bitmap of every Batch: exactly the positions the Batch's DA proof counted. The settlement computes it with the bitmaps it holds. The two are equal only when every listed Batch is published in full.

### Proof configuration

`L1Settlement` holds proof configurations by hash, `proofConfigs(proofConfigHash)`. Each has a verifier, a protocol version, a history version and an enabled flag. Several can be enabled at once, for example two protocol versions around an upgrade.

- Only the contract's upgrade owner (the owner of its proxy admin) can approve one (`approveProofConfig`) or disable one (`disableProofConfig`). The settlement's owner cannot.
- A hash is used once. A disabled configuration stays disabled, and its hash cannot be reused.
- The hash is not chosen. The settlement recomputes it (`productionProofConfigHash` in [`SettlementConfig.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/SettlementConfig.sol)) from the protocol version, the DA codec version, the history version, the layout of the public values and a commitment to the program. A production settlement also requires the verifier's `proofConfigHash()` to return the same hash.
- For the steps, see [Upgrades](upgrade.md).

The program commitment covers four values (`SettlementProgram`):

| Value | For a Ziren proof |
| --- | --- |
| `aggregationProgramID` | The key of the aggregation program |
| `childProgramsCommitment` | A hash of the key commitments of the range, DA and signature programs and of the configuration hash |
| `verificationKeyCommitment` | `VERIFIER_HASH` of the Ziren verifier |
| `backendJournalSchema` | A tag for what the aggregation program commits: the settlement's public values, then the four words below |

### Verifier adapter

The settlement knows nothing about Ziren, its program keys or the network configuration the range program replays under. [`MetisZirenVerifier`](../contracts/metis-verifier/src/MetisZirenVerifier.sol) holds them for one proof configuration, as immutables: the Ziren verifier, the aggregation key, the three key commitments, the configuration hash, the two versions, and the resulting `proofConfigHash`.

The aggregation program commits the settlement's 28 words, then four of its own: the key commitments of the range, DA and signature programs it verified, and the configuration hash of its range proofs. The adapter's `verify(publicValues, proof)`:

1. returns false unless the public values are 28 words with its own `proofConfigHash`;
2. appends its own four words;
3. calls `verifyProof(aggregationVkey, thoseBytes, proof)` on the Ziren verifier.

So a proof passes only if it commits the settlement's values and the adapter's programs and configuration. An adapter cannot be changed. Another program, Ziren verifier or network configuration means another adapter with another hash.

The **configuration hash** is `keccak256` over the ABI encoding of a domain tag and three values: the execution chain ID, the execution height of Genesis, and the hash of the L1 authority. Three things are deliberately left out:

- the network instance, which is a public value;
- the Outbox domain, which the settlement checks in the anchors;
- the protocol schedule, which a proof commits to separately.

The range program takes the configuration as input and commits this hash ([`crates/range`](../crates/range/src/lib.rs)). [`MetisConfig.sol`](../contracts/metis-verifier/src/MetisConfig.sol) computes the same value.

The **hash of the L1 authority** is `keccak256` over the ABI encoding of its own domain tag and the fields of `authority.json` that the replay reads. That is 52 words, in this order:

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

The prover parses `authority.json` into these fields, and the range program takes them as input, so it cannot read a field the hash does not cover. Other fields of the file, its key order and its spacing do not change the hash.

### Protocol versions

The settlement holds the network's protocol schedule: the initial version and the upgrades appended since, each with the execution time it starts at. A Batch has one version, and so does a settlement. Every program takes the schedule up to its version as input, reads the records under that version's rules, and commits the schedule commitment. The settlement compares it with its own.

A proof configuration names one protocol version, and a service runs under one proof configuration. After an upgrade, a service with the next version's configuration settles the Batches of that version ([Upgrades](upgrade.md)).

### History checkpoints

A range proof reads Ethereum through L1 sources. The aggregation program authenticates them under one finalized Beacon block: a checkpoint registered in `HistoryRegistry` ([L1 anchor authentication](l1-anchor.md)). Anyone can register a checkpoint by showing it is finalized under a Beacon root that L1 itself holds (EIP-4788). The registry records the history version it was registered under.

The history version says how a proof authenticates history under a checkpoint. These programs use checkpoints of version 1 and authenticate history along the execution chain: from the checkpoint's block back over parent hashes. Metis's specification describes another method for version 1, membership under the checkpoint's Beacon state root. [L1 anchor authentication](l1-anchor.md#why-the-execution-chain) compares the two.

## Programs

| Program | Per | Shows |
| --- | --- | --- |
| [DA](guest/da.md) | Batch | The blobs are the ones `blobHashesRoot` commits to, each bound to its versioned hash by a KZG opening, and they decode to exactly the records and signature obligations the Manifest commits to |
| [Signature](guest/signature.md) | Batch | The heights the Manifest names were signed by the network: every signature of the signed records verifies, and the obligations fold to `authListCommitment` |
| [Range](guest/range.md) | Some consecutive heights of one Batch | Replaying the records with the Metis state transition, from Genesis or the parent's state, gives the post anchor; the L1 sources the replay read are committed as History Facts |
| [Aggregation](guest/aggregation.md) | Settlement | The proofs above verify under the committed keys and join: the Batches are contiguous from the parent anchor and of one protocol version, the range proofs of each Batch chain to its commitments, the publication commitment is of every blob of every Batch, and every History Fact is finalized L1 history under the named checkpoint |

DA, signature and range proofs are compressed Ziren proofs. The aggregation proof verifies them recursively and is the one L1 checks. [L1 anchor authentication](l1-anchor.md) describes the aggregation program's last check.

The DA and range programs are tied by commitment, not by content. The DA proof commits the replay commitment of the records its blobs decode to, and the Batch's range proofs must chain to it. So published data and proven execution cannot differ.

### Blob authentication

Production rollups bind blob contents in one of three ways (as of 2026-10-28):

| Family | Projects | L1 cost per proof |
| --- | --- | --- |
| Circuit evaluates the blob at a hash-derived point; L1 calls the point-evaluation precompile per blob | Scroll v1 to v6, zkSync Era, Linea, Starknet | 50,000 gas per blob |
| Guest or circuit verifies the KZG opening itself | Scroll v7, Taiko, ZKsync OS | None |
| Batched equivalence, one precompile call per proof | Aztec | 50,000 gas |

The DA program belongs to the second family. Per blob it:

1. derives a point from the whole blob and its position;
2. evaluates the blob polynomial there;
3. checks that the KZG proof opens the commitment of the versioned hash to that value.

All openings of a Batch go through one batched pairing check. Per-blob precompile calls would grow with the blobs of a Batch (up to 256) and with the Batches of a settlement. Ziren has BLS12-381 G1 and field syscalls but no pairing chip, so patched [`kzg-rs`](https://github.com/ziren-patches/kzg-rs) and [`bls12_381`](https://github.com/ziren-patches/bls12_381) build the pairing from those.

## Verifier

A proof configuration's adapter calls an `IZKMVerifier` of [zkm-contracts](https://github.com/ProjectZKM/zkm-contracts). It must be a Ziren verifier itself, because the adapter pins its `VERIFIER_HASH`. A `ZKMVerifierGateway` has none and cannot be used.

| Terminal | Verifier | Trusted setup |
| --- | --- | --- |
| Groth16, PLONK | The released Ziren verifiers of zkm-contracts | Groth16: circuit-specific. PLONK: universal |
| Compact shrink | [`contracts/ziren-shrink-verifier/`](../contracts/ziren-shrink-verifier/), whose entry answers `verifyProof` itself | None |

The prover service makes Groth16, PLONK or compact shrink aggregation proofs (`AGGREGATION_PROOF_MODE`). A shrink proof takes two transactions ([details](prover.md#shrink-proofs)):

1. The first packet goes to `prepare` of the shrink verifier.
2. `acceptRange` gets the verifier's selector followed by the second packet.

The settlement calls the adapter with a static call. That works because verifying the second packet only reads what `prepare` stored.

### Verification cost

Measured on a local devnet on 2026-12-24, through the adapter. Each mode
settled the same two settlements: one Batch, then two Batches in one
`acceptRange`.

**Compact shrink** ([run](e2e.md#result)):

| | Settlement 1 | Settlement 2 |
| --- | --- | --- |
| Batches | 1 (heights 1..=2) | 2 (heights 3..=4 and 5) |
| Range proofs | 1 | 3, one a height (`RANGE_PROOF_HEIGHTS=1`) |
| `prepare`, gas used | 12,451,592 | 12,344,082 |
| `acceptRange`, gas used | 7,848,856 | 7,752,600 |
| First packet | 85,380 B | 85,380 B |
| Second packet | 121,726 B | 120,190 B |
| `latestAcceptedHeight` after | 2 | 5 |

The proof is sent in two transactions because one packet of 204,740 bytes is more than a node's transaction pool takes. [The verifier's README](../contracts/ziren-shrink-verifier/README.md) breaks the gas down.

**Groth16** (`scripts/e2e/run.sh` with `PROOF_MODE=groth16`):

| | Settlement 1 | Settlement 2 |
| --- | --- | --- |
| Batches | 1 (heights 1..=2) | 2 (heights 3..=4 and 5) |
| Range proofs | 1 | 3, one a height (`RANGE_PROOF_HEIGHTS=1`) |
| `acceptRange`, gas used | 1,313,448 | 1,232,349 |
| Calldata | 932 B | 964 B |
| `latestAcceptedHeight` after | 2 | 5 |

The Groth16 aggregation proof took 101 s and 124 s to make, against 13 s for a shrink proof.

The Groth16 verifier was the `ZKMVerifierGroth16` of the SDK's circuit files, with its `VK_ROOT` set to that of the pinned Ziren. The files were of an earlier release whose recursion keys differ. With the root unchanged the proof was made and `acceptRange` reverted.

In both modes:

- The gas is for the whole transaction, on the devnet's fork. That fork is past Osaka, so it is not what a mainnet transaction costs.
- The gas does not grow with the Batches. Each further Batch adds 32 bytes of calldata and one storage read, and the proof stays the same size.

**Not measured:** publication (`publishDA`) at representative Batch sizes, a Groth16 settlement of a full Batch, a PLONK settlement, and a settlement on a network with an Outbox.

## Settling several Batches

Every Batch is published, but acceptance need not follow each one. One `acceptRange` settles up to 64 contiguous Batches of one protocol version (`MAX_BATCHES`). It costs the proving of all of them and one verification on L1.

The service settles when either holds:

- `MIN_SETTLEMENT_BATCHES` leading Batches have their proofs;
- `MAX_SETTLEMENT_DELAY` seconds have passed since the first Batch's proofs were complete.

It takes at most `MAX_SETTLEMENT_BATCHES` Batches. In practice proving capacity is the tighter bound: every Batch needs its own DA, signature and range proofs.

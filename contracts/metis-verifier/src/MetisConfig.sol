// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

/// @dev One execution fork of the L1 authority that can carry a blob schedule.
struct L1BlobFork {
    /// @dev Whether the fork has an activation time.
    bool hasTime;
    /// @dev Activation time. Ignored without one.
    uint64 time;
    /// @dev Whether the fork has a blob schedule.
    bool hasSchedule;
    /// @dev Most blobs of a block. Ignored without a schedule.
    uint64 max;
    /// @dev Blob base fee update fraction. Ignored without a schedule.
    uint64 baseFeeUpdateFraction;
}

/// @dev Number of forks of `L1Authority.blobForks`.
uint256 constant L1_BLOB_FORKS = 7;

/// @dev The Ethereum whose finalized history the network's L1 sources are: the fields of `authority.json` the
///      range program reads. The file's other fields, its key order and its spacing are not part of it.
struct L1Authority {
    /// @dev Beacon preset: 0 mainnet, 1 minimal.
    uint8 preset;
    /// @dev Execution chain ID.
    uint64 chainId;
    /// @dev Hash of the execution Genesis block.
    bytes32 executionGenesis;
    /// @dev Beacon Genesis time.
    uint64 genesisTime;
    /// @dev Beacon Genesis validators root.
    bytes32 genesisValidatorsRoot;
    /// @dev Seconds of a slot.
    uint64 slotSeconds;
    /// @dev Fulu activation epoch.
    uint64 fuluEpoch;
    /// @dev Gloas activation epoch, `type(uint64).max` for none.
    uint64 gloasEpoch;
    /// @dev Root of the light client's trusted checkpoint header.
    bytes32 checkpoint;
    /// @dev Fulu fork version.
    bytes4 forkVersion;
    /// @dev Whether there is a Gloas fork version.
    bool hasGloasVersion;
    /// @dev Gloas fork version. Ignored without one.
    bytes4 gloasVersion;
    /// @dev Whether Osaka has an activation time.
    bool hasOsaka;
    /// @dev Osaka activation time. Ignored without one.
    uint64 osakaTime;
    /// @dev Whether Amsterdam has an activation time.
    bool hasAmsterdam;
    /// @dev Amsterdam activation time. Ignored without one.
    uint64 amsterdamTime;
    /// @dev Cancun, Prague and BPO1 to BPO5, in this order.
    L1BlobFork[L1_BLOB_FORKS] blobForks;
}

/// @dev Domain tag of `l1AuthorityHash`.
bytes32 constant L1_AUTHORITY_TAG = keccak256("METIS_L1_AUTHORITY_V1");

/// @dev Hash of an L1 authority, a word of `configHash`: the tag and the fields in their order, 52 words. An
///      absent value hashes as a zero word. Same as the range program's `authority_hash`, with shared vectors.
///      The words are encoded in three parts because one `abi.encode` of 52 values does not fit the stack.
/// @param a L1 authority.
/// @return L1 authority hash.
function l1AuthorityHash(L1Authority memory a) pure returns (bytes32) {
    bytes memory words = abi.encode(
        L1_AUTHORITY_TAG,
        a.preset,
        a.chainId,
        a.executionGenesis,
        a.genesisTime,
        a.genesisValidatorsRoot,
        a.slotSeconds,
        a.fuluEpoch,
        a.gloasEpoch,
        a.checkpoint,
        a.forkVersion
    );
    words = bytes.concat(
        words,
        abi.encode(
            a.hasGloasVersion,
            a.hasGloasVersion ? a.gloasVersion : bytes4(0),
            a.hasOsaka,
            a.hasOsaka ? a.osakaTime : 0,
            a.hasAmsterdam,
            a.hasAmsterdam ? a.amsterdamTime : 0
        )
    );

    for (uint256 i; i < L1_BLOB_FORKS; ++i) {
        L1BlobFork memory f = a.blobForks[i];
        words = bytes.concat(
            words,
            abi.encode(
                f.hasTime,
                f.hasTime ? f.time : 0,
                f.hasSchedule,
                f.hasSchedule ? f.max : 0,
                f.hasSchedule ? f.baseFeeUpdateFraction : 0
            )
        );
    }

    return keccak256(words);
}

/// @dev What the range program replays under apart from the protocol schedule, which a proof commits to by
///      itself, and the network and Outbox domain, which `L1Settlement` checks in the anchors.
struct MetisConfig {
    /// @dev Execution chain ID.
    uint64 chainId;
    /// @dev Execution height of Metis Genesis.
    uint64 executionGenesis;
    /// @dev The L1 whose history the L1 sources are.
    L1Authority authority;
}

/// @dev Domain tag of `configHash`.
bytes32 constant CONFIG_TAG = keccak256("METIS_ZIREN_CONFIG_V1");

/// @dev The configuration hash every range proof commits and the aggregation program requires to be one: the tag,
///      the chain ID, the execution Genesis height and the authority hash. Same as the range program's
///      `RollupConfig::hash`, with shared vectors.
/// @param c Configuration.
/// @return Configuration hash.
function configHash(MetisConfig memory c) pure returns (bytes32) {
    return keccak256(abi.encode(CONFIG_TAG, c.chainId, c.executionGenesis, l1AuthorityHash(c.authority)));
}

/// @dev The programs a settlement proof is of, and the configuration its range proofs ran under.
struct Programs {
    /// @dev On-chain key of the aggregation program.
    bytes32 aggregationVkey;
    /// @dev Key commitment of the range program, as the aggregation program verifies its proofs.
    bytes32 rangeVkeyCommitment;
    /// @dev Key commitment of the DA program.
    bytes32 daVkeyCommitment;
    /// @dev Key commitment of the signature program.
    bytes32 signatureVkeyCommitment;
    /// @dev `configHash` of the network.
    bytes32 configHash;
}

/// @dev Whether no value of `p` is zero.
function isValidPrograms(Programs memory p) pure returns (bool) {
    return p.aggregationVkey != 0 && p.rangeVkeyCommitment != 0 && p.daVkeyCommitment != 0
        && p.signatureVkeyCommitment != 0 && p.configHash != 0;
}

/// @dev Domain tag of `childProgramsCommitment`.
bytes32 constant CHILD_PROGRAMS_TAG = keccak256("METIS_ZIREN_CHILD_PROGRAMS_V1");

/// @dev `SettlementProgram.childProgramsCommitment` of `p`: what the aggregation program commits after the
///      settlement's public values, which fixes the three programs it verified proofs of and their configuration.
function childProgramsCommitment(Programs memory p) pure returns (bytes32) {
    return keccak256(
        abi.encode(
            CHILD_PROGRAMS_TAG,
            p.rangeVkeyCommitment,
            p.daVkeyCommitment,
            p.signatureVkeyCommitment,
            p.configHash
        )
    );
}

/// @dev `SettlementProgram.backendJournalSchema`: the settlement's public values followed by the three child key
///      commitments and the configuration hash, as `MetisZirenVerifier.verify` puts them together.
bytes32 constant JOURNAL_SCHEMA = keccak256("METIS_ZIREN_JOURNAL_V1");

/// @dev Metis's `SettlementProgram`, in its field order.
struct SettlementProgram {
    /// @dev The aggregation key.
    bytes32 aggregationProgramID;
    /// @dev `childProgramsCommitment` of the programs.
    bytes32 childProgramsCommitment;
    /// @dev `VERIFIER_HASH` of the Ziren verifier.
    bytes32 verificationKeyCommitment;
    /// @dev `JOURNAL_SCHEMA`.
    bytes32 backendJournalSchema;
}

/// @dev The `SettlementProgram` of `p` verified by the Ziren verifier of `verifierHash`.
function settlementProgram(Programs memory p, bytes32 verifierHash) pure returns (SettlementProgram memory) {
    return SettlementProgram(p.aggregationVkey, childProgramsCommitment(p), verifierHash, JOURNAL_SCHEMA);
}

/// @dev Metis's `settlementProgramCommitment` (`SettlementConfig.sol`): the `program` argument of
///      `L1Settlement.initialize` and `approveProofConfig`.
function settlementProgramCommitment(SettlementProgram memory program) pure returns (bytes32) {
    return keccak256(abi.encode(keccak256("METIS_SETTLEMENT_PROGRAM_V1"), program));
}

/// @dev DA codec version of `L1Settlement` (`CODEC_VERSION`), which the DA program decodes.
uint32 constant DA_CODEC_VERSION = 1;

/// @dev Metis's `productionProofConfigHash` (`SettlementConfig.sol`): the key of `L1Settlement.proofConfigs`.
/// @param protocolVersion Protocol version the configuration settles.
/// @param historyVersion History version of the checkpoints it takes.
/// @param program `settlementProgramCommitment` of its program.
function productionProofConfigHash(uint32 protocolVersion, uint32 historyVersion, bytes32 program)
    pure
    returns (bytes32)
{
    return keccak256(
        abi.encode(
            keccak256("METIS_SETTLEMENT_PROFILE_CONFIG_V1"),
            protocolVersion,
            DA_CODEC_VERSION,
            keccak256("METIS_DA_BLOB_KZG_V1"),
            keccak256("METIS_BLOB_ROOT_V1"),
            historyVersion,
            program,
            keccak256("METIS_SETTLEMENT_PUBLIC_VALUES_V2")
        )
    );
}

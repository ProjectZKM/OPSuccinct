// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {IZKMVerifierWithHash} from "@zkm-contracts/IZKMVerifier.sol";
import {
    Programs,
    isValidPrograms,
    settlementProgram,
    settlementProgramCommitment,
    productionProofConfigHash
} from "./MetisConfig.sol";

/// @title Verifier of Metis settlements proven with Ziren
/// @notice The verifier of one proof configuration of Metis `L1Settlement` (`ISettlementVerifier`): it fixes the
///         Ziren verifier, the four programs and the configuration of the network, and says which
///         `proofConfigHash` those make.
/// @dev `L1Settlement` builds the public values of a settlement itself and asks whether a proof is of them. The
///      aggregation program commits those values followed by the key commitments of the three programs it verified
///      proofs of and the configuration hash of its range proofs, which the settlement does not know. They are
///      appended here from the immutables, so a proof passes only if it is of the settlement's values and of
///      these programs and this configuration.
///
///      Nothing can be changed after deployment: another program, Ziren verifier or network configuration is
///      another contract with another `proofConfigHash`, approved by the settlement's upgrade owner.
contract MetisZirenVerifier {
    /// @dev Length of `abi.encode(SettlementPublicValues)`: 28 words.
    uint256 internal constant PUBLIC_VALUES_BYTES = 28 * 32;

    /// @dev Offset of `proofConfigHash` in the public values: the third word.
    uint256 internal constant PROOF_CONFIG_HASH_OFFSET = 2 * 32;

    /// @notice The Ziren verifier proofs are checked by. For a shrink proof, the contract its `prepare` is called
    ///         on first.
    IZKMVerifierWithHash public immutable verifier;

    /// @notice `VERIFIER_HASH` of `verifier` at deployment.
    bytes32 public immutable verifierHash;

    /// @notice On-chain key of the aggregation program.
    bytes32 public immutable aggregationVkey;

    /// @notice Key commitment of the range program.
    bytes32 public immutable rangeVkeyCommitment;

    /// @notice Key commitment of the DA program.
    bytes32 public immutable daVkeyCommitment;

    /// @notice Key commitment of the signature program.
    bytes32 public immutable signatureVkeyCommitment;

    /// @notice Configuration hash of the network (`configHash` of `MetisConfig.sol`).
    bytes32 public immutable configHash;

    /// @notice Protocol version whose Batches settle under this configuration.
    uint32 public immutable protocolVersion;

    /// @notice History version of the checkpoints it takes.
    uint32 public immutable historyVersion;

    /// @notice `settlementProgramCommitment` of the program: the `program` argument the settlement's upgrade
    ///         owner approves this verifier with.
    bytes32 public immutable programCommitment;

    /// @notice The configuration this contract verifies: the key of `L1Settlement.proofConfigs`.
    bytes32 public immutable proofConfigHash;

    /// @dev A zero address, key or hash, a zero version, or an address without code.
    error InvalidConfiguration();

    /// @param verifier_ Ziren verifier.
    /// @param programs Program keys and configuration hash.
    /// @param protocolVersion_ Protocol version.
    /// @param historyVersion_ History version.
    constructor(
        IZKMVerifierWithHash verifier_,
        Programs memory programs,
        uint32 protocolVersion_,
        uint32 historyVersion_
    ) {
        if (
            address(verifier_).code.length == 0 || !isValidPrograms(programs) || protocolVersion_ == 0
                || historyVersion_ == 0
        ) revert InvalidConfiguration();

        bytes32 hash = verifier_.VERIFIER_HASH();

        if (hash == 0) revert InvalidConfiguration();

        verifier = verifier_;
        verifierHash = hash;
        aggregationVkey = programs.aggregationVkey;
        rangeVkeyCommitment = programs.rangeVkeyCommitment;
        daVkeyCommitment = programs.daVkeyCommitment;
        signatureVkeyCommitment = programs.signatureVkeyCommitment;
        configHash = programs.configHash;
        protocolVersion = protocolVersion_;
        historyVersion = historyVersion_;

        bytes32 program = settlementProgramCommitment(settlementProgram(programs, hash));
        programCommitment = program;
        proofConfigHash = productionProofConfigHash(protocolVersion_, historyVersion_, program);
    }

    /// @notice Whether `proof` is a proof of the aggregation program over `publicValues` and this configuration.
    /// @dev The Ziren verifier reverts for a proof it does not accept, and so does this call: `L1Settlement` takes
    ///      a revert as a refusal.
    /// @param publicValues `abi.encode(SettlementPublicValues)` as the settlement built it.
    /// @param proof Ziren proof bytes.
    /// @return True, or false for public values that are not of this configuration.
    function verify(bytes calldata publicValues, bytes calldata proof) external view returns (bool) {
        if (
            publicValues.length != PUBLIC_VALUES_BYTES
                || bytes32(publicValues[PROOF_CONFIG_HASH_OFFSET:PROOF_CONFIG_HASH_OFFSET + 32]) != proofConfigHash
        ) return false;

        bytes memory committed = bytes.concat(
            publicValues, abi.encode(rangeVkeyCommitment, daVkeyCommitment, signatureVkeyCommitment, configHash)
        );
        verifier.verifyProof(aggregationVkey, committed, proof);
        return true;
    }
}

// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Script, console2} from "forge-std/Script.sol";
import {IZKMVerifierWithHash} from "@zkm-contracts/IZKMVerifier.sol";
import {MetisZirenVerifier} from "../src/MetisZirenVerifier.sol";
import {
    Programs,
    MetisConfig,
    L1Authority,
    L1BlobFork,
    L1_BLOB_FORKS,
    JOURNAL_SCHEMA,
    configHash,
    childProgramsCommitment
} from "../src/MetisConfig.sol";

/// @title Deployment of the verifier of one Metis proof configuration
/// @notice Reads the document the prover's `proof_config` tool prints, checks that its configuration hash is of
///         the configuration it lists, deploys `MetisZirenVerifier` and prints what the upgrade owner of
///         `L1Settlement` approves it with.
/// @dev Environment: `METIS_PROOF_CONFIG` path of the document, `ZIREN_VERIFIER` address of the Ziren verifier,
///      `PROTOCOL_VERSION` and `HISTORY_VERSION` of the configuration. The document is two objects: `programs`,
///      the five words of `Programs`, and `config`, the fields of `MetisConfig` with integers as decimal strings.
contract Deploy is Script {
    function run() external returns (MetisZirenVerifier adapter) {
        Programs memory p = programs(vm.readFile(vm.envString("METIS_PROOF_CONFIG")));
        IZKMVerifierWithHash verifier = IZKMVerifierWithHash(vm.envAddress("ZIREN_VERIFIER"));
        uint32 protocolVersion = version("PROTOCOL_VERSION");
        uint32 historyVersion = version("HISTORY_VERSION");

        vm.broadcast();
        adapter = new MetisZirenVerifier(verifier, p, protocolVersion, historyVersion);

        console2.log("verifier", address(adapter));
        console2.log("codeHash", vm.toString(address(adapter).codehash));

        // The four values of Metis's `SettlementProgram`, whose commitment is `program`.
        console2.log("aggregationProgramID", vm.toString(p.aggregationVkey));
        console2.log("childProgramsCommitment", vm.toString(childProgramsCommitment(p)));
        console2.log("verificationKeyCommitment", vm.toString(adapter.verifierHash()));
        console2.log("backendJournalSchema", vm.toString(JOURNAL_SCHEMA));
        console2.log("program", vm.toString(adapter.programCommitment()));
        console2.log("proofConfigHash", vm.toString(adapter.proofConfigHash()));
    }

    /// @notice The programs of the document `json`, whose configuration hash is of its configuration.
    function programs(string memory json) public view returns (Programs memory p) {
        // The fields read below and no other, so that nothing in the document goes unchecked.
        require(vm.parseJsonKeys(json, "$").length == 2, "document fields");
        require(vm.parseJsonKeys(json, ".programs").length == 5, "program fields");
        require(vm.parseJsonKeys(json, ".config").length == 3, "configuration fields");
        require(vm.parseJsonKeys(json, ".config.authority").length == 17, "L1 authority fields");

        p = Programs(
            vm.parseJsonBytes32(json, ".programs.aggregationVkey"),
            vm.parseJsonBytes32(json, ".programs.rangeVkeyCommitment"),
            vm.parseJsonBytes32(json, ".programs.daVkeyCommitment"),
            vm.parseJsonBytes32(json, ".programs.signatureVkeyCommitment"),
            vm.parseJsonBytes32(json, ".programs.configHash")
        );
        MetisConfig memory c =
            MetisConfig(number(json, ".config.chainId"), number(json, ".config.executionGenesis"), authority(json));
        require(configHash(c) == p.configHash, "configuration hash");
    }

    /// @dev The version the environment variable `name` holds.
    function version(string memory name) private view returns (uint32) {
        uint256 value = vm.envUint(name);
        require(value <= type(uint32).max, name);
        return uint32(value);
    }

    function number(string memory json, string memory key) private pure returns (uint64) {
        uint256 value = vm.parseJsonUint(json, key);
        require(value <= type(uint64).max, key);
        return uint64(value);
    }

    function bytes4At(string memory json, string memory key) private pure returns (bytes4) {
        bytes memory value = vm.parseJsonBytes(json, key);
        require(value.length == 4, key);
        return bytes4(value);
    }

    function authority(string memory json) private view returns (L1Authority memory a) {
        uint256 preset = vm.parseJsonUint(json, ".config.authority.preset");
        require(preset <= 1, "preset");
        a.preset = uint8(preset);
        a.chainId = number(json, ".config.authority.chainId");
        a.executionGenesis = vm.parseJsonBytes32(json, ".config.authority.executionGenesis");
        a.genesisTime = number(json, ".config.authority.genesisTime");
        a.genesisValidatorsRoot = vm.parseJsonBytes32(json, ".config.authority.genesisValidatorsRoot");
        a.slotSeconds = number(json, ".config.authority.slotSeconds");
        a.fuluEpoch = number(json, ".config.authority.fuluEpoch");
        a.gloasEpoch = number(json, ".config.authority.gloasEpoch");
        a.checkpoint = vm.parseJsonBytes32(json, ".config.authority.checkpoint");
        a.forkVersion = bytes4At(json, ".config.authority.forkVersion");
        a.hasGloasVersion = vm.parseJsonBool(json, ".config.authority.hasGloasVersion");
        a.gloasVersion = bytes4At(json, ".config.authority.gloasVersion");
        a.hasOsaka = vm.parseJsonBool(json, ".config.authority.hasOsaka");
        a.osakaTime = number(json, ".config.authority.osakaTime");
        a.hasAmsterdam = vm.parseJsonBool(json, ".config.authority.hasAmsterdam");
        a.amsterdamTime = number(json, ".config.authority.amsterdamTime");
        require(
            !vm.keyExistsJson(json, string.concat(".config.authority.blobForks[", vm.toString(L1_BLOB_FORKS), "]")),
            "blob forks"
        );

        for (uint256 i; i < L1_BLOB_FORKS; ++i) {
            string memory fork = string.concat(".config.authority.blobForks[", vm.toString(i), "]");
            // The five fields read below and no other.
            require(vm.parseJsonKeys(json, fork).length == 5, "blob fork");
            a.blobForks[i] = L1BlobFork(
                vm.parseJsonBool(json, string.concat(fork, ".hasTime")),
                number(json, string.concat(fork, ".time")),
                vm.parseJsonBool(json, string.concat(fork, ".hasSchedule")),
                number(json, string.concat(fork, ".max")),
                number(json, string.concat(fork, ".baseFeeUpdateFraction"))
            );
        }
    }
}

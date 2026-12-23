// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {IZKMVerifierWithHash} from "@zkm-contracts/IZKMVerifier.sol";
import {MetisZirenVerifier} from "../src/MetisZirenVerifier.sol";
import {Deploy} from "../script/Deploy.s.sol";
import {
    Programs,
    MetisConfig,
    L1Authority,
    L1BlobFork,
    l1AuthorityHash,
    configHash,
    childProgramsCommitment,
    settlementProgram,
    settlementProgramCommitment,
    productionProofConfigHash
} from "../src/MetisConfig.sol";

/// @dev Accepts one key, public values and proof, and reverts for anything else, as a Ziren verifier does.
contract OneProofVerifier {
    bytes32 public immutable VERIFIER_HASH;
    bytes32 private immutable accepted;

    constructor(bytes32 hash, bytes32 vkey, bytes memory publicValues, bytes memory proof) {
        VERIFIER_HASH = hash;
        accepted = keccak256(abi.encode(vkey, publicValues, proof));
    }

    function verifyProof(bytes32 vkey, bytes calldata publicValues, bytes calldata proof) external view {
        require(keccak256(abi.encode(vkey, publicValues, proof)) == accepted, "invalid proof");
    }
}

contract MetisZirenVerifierTest is Test {
    bytes32 constant AGGREGATION = bytes32(uint256(0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1));
    bytes32 constant RANGE = bytes32(uint256(0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2));
    bytes32 constant DA = bytes32(uint256(0xa3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3));
    bytes32 constant SIGNATURE = bytes32(uint256(0xa4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4));
    bytes32 constant VERIFIER_HASH =
        bytes32(uint256(0xa5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5));

    // Computed with `cast` from the words, independently of the contracts, and pinned in the prover too.
    bytes32 constant CONFIG_HASH = 0x087cb237ebc7e7d7acd081e0d659c14c97573d9cb985f2998bbf0fc55c877c9d;
    bytes32 constant CHILD_PROGRAMS = 0x13c5a26d70dde19c0899dbcd2f2a1f9c3210fce654f85f9cf27ce9a96e86bcc2;
    bytes32 constant PROGRAM = 0xf96425438547bc55023a492ee631ed5e51a19631ebd2762ecd7a02186b42079a;
    bytes32 constant PROOF_CONFIG_HASH = 0xd6b4cd8b5cdcf4a9eff5aaba4538a514bec1bc5415b61eab705d9ad57d1022d3;

    uint32 constant PROTOCOL_VERSION = 3;
    uint32 constant HISTORY_VERSION = 2;
    bytes constant PROOF = hex"a5a5a5a501020304";

    function hashed(OneProofVerifier v) private pure returns (IZKMVerifierWithHash) {
        return IZKMVerifierWithHash(address(v));
    }

    function vectorAuthority() private pure returns (L1Authority memory a) {
        a.preset = 1;
        a.chainId = 754157;
        a.executionGenesis = bytes32(uint256(0x5555555555555555555555555555555555555555555555555555555555555555));
        a.genesisTime = 1795873690;
        a.genesisValidatorsRoot = bytes32(uint256(0x6666666666666666666666666666666666666666666666666666666666666666));
        a.slotSeconds = 3;
        a.gloasEpoch = 16;
        a.checkpoint = bytes32(uint256(0x7777777777777777777777777777777777777777777777777777777777777777));
        a.forkVersion = 0x060b81ed;
        (a.hasGloasVersion, a.gloasVersion) = (true, 0x070b81ed);
        a.hasOsaka = true;
        (a.hasAmsterdam, a.amsterdamTime) = (true, 1795874074);
        a.blobForks[0] = L1BlobFork(true, 0, true, 6, 3338477);
        a.blobForks[1] = L1BlobFork(true, 0, true, 9, 5007716);
        a.blobForks[2] = L1BlobFork(true, 10, false, 0, 0);
        a.blobForks[4] = L1BlobFork(false, 0, true, 12, 111);
    }

    function vectorPrograms() private pure returns (Programs memory) {
        return Programs(AGGREGATION, RANGE, DA, SIGNATURE, CONFIG_HASH);
    }

    /// @dev Public values of the vector configuration: 28 words, the third its hash.
    function publicValues() private pure returns (bytes memory values) {
        bytes32[28] memory words;

        for (uint256 i; i < 28; ++i) {
            words[i] = keccak256(abi.encode("word", i));
        }

        words[2] = PROOF_CONFIG_HASH;
        values = abi.encodePacked(words);
    }

    function committed(bytes memory values) private pure returns (bytes memory) {
        return bytes.concat(values, abi.encode(RANGE, DA, SIGNATURE, CONFIG_HASH));
    }

    function deploy(bytes memory values) private returns (MetisZirenVerifier) {
        OneProofVerifier ziren = new OneProofVerifier(VERIFIER_HASH, AGGREGATION, committed(values), PROOF);
        return new MetisZirenVerifier(hashed(ziren), vectorPrograms(), PROTOCOL_VERSION, HISTORY_VERSION);
    }

    function testL1AuthorityHashVectors() public pure {
        L1Authority memory a = vectorAuthority();
        bytes32 full = 0x31baebf44f9ccdf6bde16130758b18ca92fb0b8aa6a5be2547e37e37aa05ad86;
        assertEq(l1AuthorityHash(a), full);

        // An absent time or schedule hashes as zero, whatever the fields hold.
        (a.blobForks[2].max, a.blobForks[2].baseFeeUpdateFraction) = (3, 4);
        a.blobForks[3] = L1BlobFork(false, 9, false, 9, 9);
        a.blobForks[4].time = 5;
        assertEq(l1AuthorityHash(a), full);

        // No Gloas: its version and the Amsterdam time hash as zero.
        a = vectorAuthority();
        (a.gloasEpoch, a.hasGloasVersion, a.hasAmsterdam) = (type(uint64).max, false, false);
        bytes32 noGloas = 0x75bb297820f11ec6b974d8d6e1ba7ae0987b955450ca5946ac9676f1bbfb7436;
        assertEq(l1AuthorityHash(a), noGloas);
        (a.gloasVersion, a.amsterdamTime) = (0, 0);
        assertEq(l1AuthorityHash(a), noGloas);

        // A present value is bound, also in the last fork.
        a = vectorAuthority();
        a.checkpoint = bytes32(uint256(1));
        assertNotEq(l1AuthorityHash(a), full);
        a = vectorAuthority();
        a.blobForks[6] = L1BlobFork(true, 0, false, 0, 0);
        assertNotEq(l1AuthorityHash(a), full);
    }

    function testConfigHashVectors() public pure {
        MetisConfig memory c = MetisConfig(1088, 7, vectorAuthority());
        assertEq(configHash(c), CONFIG_HASH);

        // Every word is bound, the authority by its hash.
        c.chainId = 1089;
        assertNotEq(configHash(c), CONFIG_HASH);
        c = MetisConfig(1088, 8, vectorAuthority());
        assertNotEq(configHash(c), CONFIG_HASH);
        c = MetisConfig(1088, 7, vectorAuthority());
        c.authority.slotSeconds = 2;
        assertNotEq(configHash(c), CONFIG_HASH);
    }

    function testProofConfigHashVectors() public pure {
        Programs memory p = vectorPrograms();
        assertEq(childProgramsCommitment(p), CHILD_PROGRAMS);
        bytes32 program = settlementProgramCommitment(settlementProgram(p, VERIFIER_HASH));
        assertEq(program, PROGRAM);
        assertEq(productionProofConfigHash(PROTOCOL_VERSION, HISTORY_VERSION, program), PROOF_CONFIG_HASH);

        // Another program, verifier or version is another configuration.
        p.signatureVkeyCommitment = bytes32(uint256(1));
        assertNotEq(childProgramsCommitment(p), CHILD_PROGRAMS);
        assertNotEq(settlementProgramCommitment(settlementProgram(vectorPrograms(), bytes32(uint256(1)))), PROGRAM);
        assertNotEq(productionProofConfigHash(PROTOCOL_VERSION + 1, HISTORY_VERSION, program), PROOF_CONFIG_HASH);
        assertNotEq(productionProofConfigHash(PROTOCOL_VERSION, HISTORY_VERSION + 1, program), PROOF_CONFIG_HASH);
    }

    function testTellsItsConfiguration() public {
        MetisZirenVerifier adapter = deploy(publicValues());
        assertEq(adapter.verifierHash(), VERIFIER_HASH);
        assertEq(adapter.aggregationVkey(), AGGREGATION);
        assertEq(adapter.rangeVkeyCommitment(), RANGE);
        assertEq(adapter.daVkeyCommitment(), DA);
        assertEq(adapter.signatureVkeyCommitment(), SIGNATURE);
        assertEq(adapter.configHash(), CONFIG_HASH);
        assertEq(adapter.protocolVersion(), PROTOCOL_VERSION);
        assertEq(adapter.historyVersion(), HISTORY_VERSION);
        assertEq(adapter.programCommitment(), PROGRAM);
        assertEq(adapter.proofConfigHash(), PROOF_CONFIG_HASH);
    }

    /// @dev The call `L1Settlement` makes (`verifyProof` of `IProofVerifier.sol`): a static call whose answer
    ///      counts only as one word of value one.
    function accepted(MetisZirenVerifier adapter, bytes memory values, bytes memory proof) private view returns (bool) {
        (bool success, bytes memory result) =
            address(adapter).staticcall(abi.encodeCall(MetisZirenVerifier.verify, (values, proof)));
        return success && result.length == 32 && abi.decode(result, (uint256)) == 1;
    }

    function testVerifiesOverTheValuesAndItsFourWords() public {
        bytes memory values = publicValues();
        MetisZirenVerifier adapter = deploy(values);
        assertTrue(accepted(adapter, values, PROOF));

        // Another proof, or other values of the same configuration.
        assertFalse(accepted(adapter, values, hex"a5a5a5a5"));
        bytes memory other = publicValues();
        other[27 * 32] ^= 0x01;
        assertFalse(accepted(adapter, other, PROOF));
    }

    function testRefusesValuesOfAnotherConfiguration() public {
        // The Ziren verifier accepts these values, which name another configuration: refused before it is asked.
        bytes memory values = publicValues();
        values[2 * 32] ^= 0x01;
        MetisZirenVerifier adapter = deploy(values);
        assertFalse(adapter.verify(values, PROOF));

        // Values of another length: with the four words already appended, or cut short.
        bytes memory good = publicValues();
        adapter = deploy(good);
        assertFalse(adapter.verify(committed(good), PROOF));
        assertFalse(adapter.verify(new bytes(27 * 32), PROOF));
        assertFalse(adapter.verify("", PROOF));
    }

    function testAProofOfOtherProgramsFails() public {
        // A proof of the same values with another range program commits other words after them.
        bytes memory values = publicValues();
        bytes memory foreign = bytes.concat(values, abi.encode(bytes32(uint256(9)), DA, SIGNATURE, CONFIG_HASH));
        OneProofVerifier ziren = new OneProofVerifier(VERIFIER_HASH, AGGREGATION, foreign, PROOF);
        MetisZirenVerifier adapter =
            new MetisZirenVerifier(hashed(ziren), vectorPrograms(), PROTOCOL_VERSION, HISTORY_VERSION);
        assertFalse(accepted(adapter, values, PROOF));
    }

    function testRejectsAnIncompleteConfiguration() public {
        OneProofVerifier ziren = new OneProofVerifier(VERIFIER_HASH, AGGREGATION, "", "");
        Programs memory p = vectorPrograms();

        vm.expectRevert(MetisZirenVerifier.InvalidConfiguration.selector);
        new MetisZirenVerifier(IZKMVerifierWithHash(address(0xdead)), p, PROTOCOL_VERSION, HISTORY_VERSION);
        vm.expectRevert(MetisZirenVerifier.InvalidConfiguration.selector);
        new MetisZirenVerifier(hashed(ziren), p, 0, HISTORY_VERSION);
        vm.expectRevert(MetisZirenVerifier.InvalidConfiguration.selector);
        new MetisZirenVerifier(hashed(ziren), p, PROTOCOL_VERSION, 0);

        OneProofVerifier unnamed = new OneProofVerifier(0, AGGREGATION, "", "");
        vm.expectRevert(MetisZirenVerifier.InvalidConfiguration.selector);
        new MetisZirenVerifier(hashed(unnamed), p, PROTOCOL_VERSION, HISTORY_VERSION);

        p.configHash = 0;
        vm.expectRevert(MetisZirenVerifier.InvalidConfiguration.selector);
        new MetisZirenVerifier(hashed(ziren), p, PROTOCOL_VERSION, HISTORY_VERSION);
        p = vectorPrograms();
        p.daVkeyCommitment = 0;
        vm.expectRevert(MetisZirenVerifier.InvalidConfiguration.selector);
        new MetisZirenVerifier(hashed(ziren), p, PROTOCOL_VERSION, HISTORY_VERSION);
    }

    /// @dev The document the prover's `proof_config` test pins for the vector configuration.
    function testDeploymentReadsTheProversDocument() public {
        string memory json = vm.readFile("../../prover/tests/data/proof-config.json");
        Deploy script = new Deploy();
        Programs memory p = script.programs(json);
        assertEq(keccak256(abi.encode(p)), keccak256(abi.encode(vectorPrograms())));

        // A configuration hash that is not of the listed configuration.
        string memory wrong = vm.replace(json, "\"executionGenesis\": \"7\"", "\"executionGenesis\": \"8\"");
        assertNotEq(keccak256(bytes(wrong)), keccak256(bytes(json)));
        vm.expectRevert("configuration hash");
        script.programs(wrong);
    }
}

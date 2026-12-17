// SPDX-License-Identifier: MIT
pragma solidity ^0.8.30;

import {NativeTerminalVerifier} from "../src/NativeTerminalVerifier.sol";
import {ZKMVerifierGateway} from "@zkm-contracts/ZKMVerifierGateway.sol";

interface Vm {
    function expectRevert(bytes calldata) external;
}

contract Kernel {
    fallback() external {}
}

/// The entry with `verify` replaced: it accepts exactly one (key, wire,
/// digest) triple, as a built verifier accepts a proof for the program and
/// the public values it proves.
contract VerifyProofHarness is NativeTerminalVerifier {
    bytes32 public immutable wireHash;
    bytes32 public immutable digest;

    constructor(address[] memory modules, bytes32 programHash, bytes memory wire, bytes32 digest_)
        NativeTerminalVerifier(modules, keccak256(abi.encode(uint256(1), modules[0].codehash)), 1, programHash)
    {
        wireHash = keccak256(wire);
        digest = digest_;
    }

    function _bindProgram(bytes memory, bytes32) internal pure override {}

    function _prefixLength() internal pure override returns (uint256) {
        return 384;
    }

    function _maxReturnLength() internal pure override returns (uint256) {
        return 352;
    }

    function _initialize(bytes calldata, bytes32) internal pure override returns (bytes memory) {
        return "";
    }

    function _finish(bytes memory) internal pure override returns (bool) {
        return false;
    }

    function verify(bytes32 programVKey, bytes calldata wire, bytes32 outputDigest)
        public
        view
        override
        returns (bool)
    {
        return programVKey == keccak256("aggregation vkey") && keccak256(wire) == wireHash && outputDigest == digest;
    }
}

contract NativeVerifyProofTest {
    Vm constant vm = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));

    bytes32 constant VKEY = keccak256("aggregation vkey");
    bytes32 constant PROGRAM_HASH = keccak256("verification program");
    bytes constant WIRE = hex"a1b2c3";
    bytes constant PUBLIC_VALUES = hex"00112233";

    VerifyProofHarness verifier;
    bytes4 selector;

    function setUp() public {
        address[] memory modules = new address[](1);
        modules[0] = address(new Kernel());
        verifier = new VerifyProofHarness(modules, PROGRAM_HASH, WIRE, sha256(PUBLIC_VALUES));
        selector = bytes4(verifier.VERIFIER_HASH());
    }

    function proof(bytes memory wire) internal view returns (bytes memory) {
        return abi.encodePacked(selector, wire);
    }

    /// The hash names the verification program and no application.
    function testSelector() public view {
        require(
            verifier.VERIFIER_HASH()
                == keccak256(abi.encode(keccak256("ZIREN_COMPACT_SHRINK_KECCAK256_V2"), PROGRAM_HASH)),
            "hash"
        );
        require(selector != bytes4(0), "zero selector");
    }

    function testAcceptsValidProof() public view {
        verifier.verifyProof(VKEY, PUBLIC_VALUES, proof(WIRE));
    }

    function testRejectsWrongSelector() public {
        bytes memory p = proof(WIRE);
        p[0] ^= 0x01;
        vm.expectRevert(
            abi.encodeWithSelector(
                NativeTerminalVerifier.WrongVerifierSelector.selector, selector ^ bytes4(0x01000000), selector
            )
        );
        verifier.verifyProof(VKEY, PUBLIC_VALUES, p);
    }

    function testRejectsShortProof() public {
        vm.expectRevert(abi.encodeWithSelector(NativeTerminalVerifier.InvalidProof.selector));
        verifier.verifyProof(VKEY, PUBLIC_VALUES, hex"010203");
    }

    function testRejectsOtherProgram() public {
        // The key reaches `verify`, which a built entry answers by reverting
        // with `WrongProgramVKey` (`_bindProgram`) and this harness by false.
        vm.expectRevert(abi.encodeWithSelector(NativeTerminalVerifier.InvalidProof.selector));
        verifier.verifyProof(keccak256("range vkey"), PUBLIC_VALUES, proof(WIRE));
    }

    function testRejectsTamperedProofOrPublicValues() public {
        vm.expectRevert(abi.encodeWithSelector(NativeTerminalVerifier.InvalidProof.selector));
        verifier.verifyProof(VKEY, PUBLIC_VALUES, proof(hex"a1b2c4"));
        vm.expectRevert(abi.encodeWithSelector(NativeTerminalVerifier.InvalidProof.selector));
        verifier.verifyProof(VKEY, hex"00112234", proof(WIRE));
    }

    function testAnotherBuildHasAnotherSelector() public {
        address[] memory modules = new address[](1);
        modules[0] = address(new Kernel());
        VerifyProofHarness other =
            new VerifyProofHarness(modules, keccak256("another program"), WIRE, sha256(PUBLIC_VALUES));
        require(other.VERIFIER_HASH() != verifier.VERIFIER_HASH(), "same hash");
        // Both stand behind one gateway, each taking the proofs of its own selector.
        ZKMVerifierGateway gateway = new ZKMVerifierGateway(address(this));
        gateway.addRoute(address(verifier));
        gateway.addRoute(address(other));
        gateway.verifyProof(VKEY, PUBLIC_VALUES, proof(WIRE));
        gateway.verifyProof(VKEY, PUBLIC_VALUES, abi.encodePacked(bytes4(other.VERIFIER_HASH()), WIRE));
        // A proof sent to the other's selector is the other's to refuse.
        vm.expectRevert(
            abi.encodeWithSelector(
                NativeTerminalVerifier.WrongVerifierSelector.selector, selector, bytes4(other.VERIFIER_HASH())
            )
        );
        other.verifyProof(VKEY, PUBLIC_VALUES, proof(WIRE));
    }

    function testRoutesThroughGateway() public {
        ZKMVerifierGateway gateway = new ZKMVerifierGateway(address(this));
        gateway.addRoute(address(verifier));
        gateway.verifyProof(VKEY, PUBLIC_VALUES, proof(WIRE));
        vm.expectRevert(abi.encodeWithSelector(NativeTerminalVerifier.InvalidProof.selector));
        gateway.verifyProof(VKEY, hex"00112234", proof(WIRE));
    }
}

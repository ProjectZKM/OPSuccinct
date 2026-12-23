// SPDX-License-Identifier: MIT
pragma solidity ^0.8.30;

/// Base for an ahead-of-time compiled, separately approved verifier profile.
/// Generated subclasses pin every module's runtime hash and the original KVE2
/// program hash. Modules exchange private intermediate state, never a validity
/// bit supplied by the caller. All calls execute under STATICCALL.
contract NativeKernelTable {
    constructor(bytes memory runtime) {
        // STOP followed by the approved ordered 20-byte module addresses.
        assembly("memory-safe"){return(add(runtime,32),mload(runtime))}
    }
}

abstract contract NativeTerminalVerifier {
    address public immutable kernelTable;
    uint256 public immutable kernelCount;
    bytes32 public immutable verifierProgramHash;
    /// `IZKMVerifierWithHash`: its first four bytes are the route selector of
    /// a `ZKMVerifierGateway` and the prefix of `proofBytes`. It commits to
    /// the verification program, which holds the shrink key and the
    /// recursion root: one per Ziren version and build. The application is
    /// not part of it: it is `programVKey` of each call.
    bytes32 public immutable VERIFIER_HASH;
    /// What the last `prepare` of each sender left for the second
    /// transaction: a hash of the program key, the output digest and the
    /// Merkle claims of the proof it verified.
    mapping(address => bytes32) public prepared;
    error InvalidKernel(uint256 index);
    error InvalidRegisterUpdate(uint256 offset);
    error InvalidPacket();
    error WrongVerifierSelector(bytes4 received, bytes4 expected);
    /// The proof is of another program than `programVKey`, or `programVKey`
    /// is not a key Ziren writes (`vk.bytes32()`).
    error WrongProgramVKey(bytes32 programVKey);
    error InvalidProof();

    constructor(address[] memory modules, bytes32 approvedCommitment, uint256 expectedCount, bytes32 sourceProgramHash) {
        require(modules.length != 0 && modules.length == expectedCount && modules.length <= 1228, "kernel count");
        bytes memory hashes=new bytes(32+32*modules.length);
        assembly("memory-safe"){mstore(add(hashes,32),mload(modules))}
        for (uint256 i; i < modules.length; ++i) {
            if (modules[i].code.length == 0 || modules[i].code.length > 24576) revert InvalidKernel(i);
            bytes32 actual=modules[i].codehash;
            assembly("memory-safe"){mstore(add(add(hashes,64),mul(i,32)),actual)}
        }
        require(keccak256(hashes)==approvedCommitment,"kernel code/order commitment");
        // Reserve a trailing word for unaligned stores, then set the exact
        // runtime length. The leading STOP makes the table non-executable.
        bytes memory runtime=new bytes(1+20*modules.length+32);
        for(uint256 i;i<modules.length;++i){
            address module=modules[i];
            assembly("memory-safe"){mstore(add(add(runtime,33),mul(i,20)),shl(96,module))}
        }
        assembly("memory-safe"){mstore(runtime,add(1,mul(mload(modules),20)))}
        kernelTable=address(new NativeKernelTable(runtime));
        kernelCount=modules.length;
        verifierProgramHash = sourceProgramHash;
        VERIFIER_HASH = keccak256(abi.encode(keccak256("ZIREN_COMPACT_SHRINK_KECCAK256_V2"), sourceProgramHash));
    }

    function kernels(uint256 index) external view returns(address module) {
        if(index>=kernelCount) revert InvalidKernel(index);
        address table=kernelTable;
        assembly("memory-safe") {extcodecopy(table,0,add(1,mul(index,20)),20) module:=shr(96,mload(0))}
    }

    function _initialize(bytes calldata wire, bytes32 outputDigest) internal pure virtual returns (bytes memory);
    function _prefixLength() internal pure virtual returns (uint256);
    function _maxReturnLength() internal pure virtual returns (uint256);
    function _finish(bytes memory context) internal view virtual returns (bool);

    /// `_finish` of a first packet: everything but the Merkle walks. Returns
    /// the hash of what the walks have to check.
    function _finishFirstPart(bytes memory) internal view virtual returns (bytes32) {
        revert InvalidPacket();
    }

    /// Walks the multiproofs of a second packet. Returns the sender it names
    /// and the hash of the claims they were checked against.
    function _verifyQueries(bytes calldata) internal view virtual returns (address, bytes32) {
        revert InvalidPacket();
    }

    /// Mode bytes of the two packets of a proof sent in two transactions, the
    /// first with its fields as they are or with their zero runs shortened.
    /// Every other mode is of a whole proof.
    bytes1 private constant FIRST_PACKET = 0x05;
    bytes1 private constant FIRST_PACKET_ZERO_RUNS = 0x07;
    bytes1 private constant SECOND_PACKET = 0x06;

    /// The mode byte of `wire`; zero, a whole proof's, when it has none.
    function _mode(bytes calldata wire) private pure returns (bytes1) {
        return wire.length < 6 ? bytes1(0) : wire[5];
    }

    function _isFirstPacket(bytes1 mode) private pure returns (bool) {
        return mode == FIRST_PACKET || mode == FIRST_PACKET_ZERO_RUNS;
    }

    /// Reverts with `WrongProgramVKey` unless the proof decoded into
    /// `context` is of the program `programVKey` (Ziren `vk.bytes32()`): the
    /// key's eight field elements are the application key among the proof's
    /// public values, which the kernels bind to the proof.
    function _bindProgram(bytes memory context, bytes32 programVKey) internal pure virtual;

    function VERSION() external pure returns (string memory) {
        return "compact-shrink-keccak256-v1";
    }

    /// `IZKMVerifier`: `proofBytes` is the selector followed by the wire
    /// packet, and the output digest is `sha256(publicValues)` (Ziren
    /// `PublicValues::hash`). The verifier is built for a Ziren version and
    /// not for a program: `programVKey` names the program, and a proof of
    /// another one is refused. The packet is read where the caller put it:
    /// no call copies it on the way.
    function verifyProof(bytes32 programVKey, bytes calldata publicValues, bytes calldata proofBytes)
        external
        view
    {
        if (proofBytes.length < 4) revert InvalidProof();
        bytes4 received = bytes4(proofBytes[:4]);
        bytes4 expected = bytes4(VERIFIER_HASH);
        if (received != expected) revert WrongVerifierSelector(received, expected);
        if (!verify(programVKey, proofBytes[4:], sha256(publicValues))) revert InvalidProof();
    }

    /// Whether `wire` proves that the program `programVKey` committed the
    /// public values of digest `outputDigest`. `wire` is a whole proof, or
    /// the second packet of one whose first packet its sender gave `prepare`.
    function verify(bytes32 programVKey, bytes calldata wire, bytes32 outputDigest)
        public
        view
        virtual
        returns (bool)
    {
        bytes1 mode = _mode(wire);
        if (_isFirstPacket(mode)) revert InvalidPacket();
        if (mode == SECOND_PACKET) {
            (address sender, bytes32 claims) = _verifyQueries(wire);
            return prepared[sender] == keccak256(abi.encode(programVKey, outputDigest, claims));
        }
        return _finish(_execute(programVKey, wire, outputDigest));
    }

    /// The first of two transactions for a proof too large for one. `wire`
    /// holds every field element and the hashes outside the Merkle paths.
    /// Everything is verified here but the Merkle walks; what they have to
    /// check is kept for the sender, in place of what it prepared before.
    /// The second packet then goes to `verifyProof`. Anyone may call this: a
    /// result is of a proof that passed, and it is bound to the statement.
    function prepare(bytes32 programVKey, bytes calldata wire, bytes32 outputDigest) external {
        if (!_isFirstPacket(_mode(wire))) revert InvalidPacket();
        bytes32 claims = _finishFirstPart(_execute(programVKey, wire, outputDigest));
        prepared[msg.sender] = keccak256(abi.encode(programVKey, outputDigest, claims));
    }

    /// Runs every kernel over the proof decoded from `wire`.
    function _execute(bytes32 programVKey, bytes calldata wire, bytes32 outputDigest)
        internal
        view
        virtual
        returns (bytes memory context)
    {
        context = _initialize(wire, outputDigest);
        _bindProgram(context, programVKey);
        uint256 registers = _prefixLength() - 320;
        bytes memory updates = new bytes(_maxReturnLength());
        bytes memory addresses=new bytes(20*kernelCount);
        address table=kernelTable;
        assembly("memory-safe"){extcodecopy(table,add(addresses,32),1,mload(addresses))}
        bytes4 invalidUpdate = InvalidRegisterUpdate.selector;
        for (uint256 i; i < kernelCount; ++i) {
            address kernel;
            assembly("memory-safe"){kernel:=shr(96,mload(add(add(addresses,32),mul(i,20))))}
            bool ok;
            uint256 returned;
            assembly ("memory-safe") {
                // Pinned kernels return transcript state followed by sparse
                // (register byte offset, value) pairs. Reuse one response
                // buffer; never expose the proof suffix to return-data writes.
                ok := staticcall(gas(), kernel, add(context, 32), mload(context), 0, 0)
                returned := returndatasize()
                if iszero(ok) {
                    let at := mload(0x40)
                    returndatacopy(at, 0, returned)
                    revert(at, returned)
                }
            }
            if (returned < 288 || returned > updates.length || (returned - 288) % 64 != 0) revert InvalidKernel(i);
            assembly ("memory-safe") {
                let result := add(updates, 32)
                let state := add(context, 32)
                returndatacopy(result, 0, returned)
                mcopy(add(state, registers), result, 288)
                for { let at := add(result, 288) } lt(at, add(result, returned)) { at := add(at, 64) } {
                    let offset := mload(at)
                    // These checks also make the proof and expected-output
                    // regions immutable even if a module returns a bad frame.
                    if or(iszero(lt(offset, registers)), and(offset, 31)) {
                        mstore(0, invalidUpdate)
                        mstore(4, offset)
                        revert(0, 36)
                    }
                    mstore(add(state, offset), mload(add(at, 32)))
                }
            }
        }
    }
}

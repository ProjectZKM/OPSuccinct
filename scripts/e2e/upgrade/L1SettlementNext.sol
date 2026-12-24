// SPDX-License-Identifier: MIT
pragma solidity 0.8.39;

import {HistoryRegistry} from "./HistoryRegistry.sol";
import {L1Settlement} from "./L1Settlement.sol";

/// Local demonstration only: the same settlement with one more function, so
/// that an upgrade to it changes the implementation address and its code hash.
contract L1SettlementNext is L1Settlement {
    constructor(HistoryRegistry history, bytes32 outboxDomain_, bool development_)
        L1Settlement(history, outboxDomain_, development_)
    {}

    function implementationGeneration() external pure returns (uint256) {
        return 2;
    }
}

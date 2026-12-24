#!/usr/bin/env bash
# Local demonstration: upgrade the Settlement proxy to a second implementation
# and record what changed in the account the historical route pins.
set -euo pipefail
work=$1
export ETH_RPC_URL=$(jq -er .el0 "$work/sources.json")
proxy=$(jq -er .address "$work/route.json")
mnemonic="test test test test test test test test test test test junk"
implementation_slot=0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc
admin_slot=0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103

word_address() { echo "0x$(cast storage "$proxy" "$1" | cut -c27-)"; }
code_hash() { cast keccak "$(cast code "$1")"; }
state() {
  local implementation; implementation=$(word_address $implementation_slot)
  jq -n --arg implementation "$implementation" --arg implementationCodeHash "$(code_hash "$implementation")" \
    --arg proxyCodeHash "$(code_hash "$proxy")" --arg accepted "$(cast call "$proxy" 'latestAcceptedHeight()(uint64)' | cut -d' ' -f1)" \
    '{implementation: $implementation, implementationCodeHash: $implementationCodeHash, proxyCodeHash: $proxyCodeHash, acceptedHeight: $accepted}'
}

before=$(state)
admin=$(word_address $admin_slot)
arguments=$(cast abi-encode 'f(address,bytes32,bool)' "$(cast call "$proxy" 'historyRegistry()(address)')" \
  "$(cast call "$proxy" 'outboxDomain()(bytes32)')" "$(cast call "$proxy" 'development()(bool)')")
code=$(jq -er .bytecode.object contracts/out/L1SettlementNext.sol/L1SettlementNext.json)
next=$(cast send --mnemonic "$mnemonic" --json --create "$code${arguments#0x}" | jq -er 'select(.status == "0x1").contractAddress')

owner=$(cast wallet address --mnemonic "$mnemonic" --mnemonic-index 1)
cast send --mnemonic "$mnemonic" --value 1ether "$owner" > /dev/null
receipt=$(cast send --mnemonic "$mnemonic" --mnemonic-index 1 --json "$admin" 'upgradeAndCall(address,address,bytes)' "$proxy" "$next" 0x)
jq -e '.status == "0x1"' <<< "$receipt" > /dev/null

after=$(state)
test "$(cast call "$proxy" 'implementationGeneration()(uint256)')" = 2
jq -n --argjson before "$before" --argjson after "$after" --arg block "$(jq -r .blockNumber <<< "$receipt")" \
  --arg transaction "$(jq -r .transactionHash <<< "$receipt")" --arg proxy "$proxy" --arg admin "$admin" \
  '{proxy: $proxy, proxyAdmin: $admin, block: ($block | ltrimstr("0x") | explode | reduce .[] as $c (0; . * 16 + (if $c > 96 then $c - 87 else $c - 48 end))), transaction: $transaction, before: $before, after: $after}' \
  | tee "$work/upgrade.json"
jq -e '.before.implementation != .after.implementation and .before.implementationCodeHash != .after.implementationCodeHash
  and .before.proxyCodeHash == .after.proxyCodeHash and .before.acceptedHeight == .after.acceptedHeight' "$work/upgrade.json" > /dev/null

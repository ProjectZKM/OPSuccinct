# Upgrades

How to move a running settlement to new guest programs, a new Ziren version or a changed network configuration: what changes on L1, in which order, and which scripts of the Metis repository the procedure uses.

Status: the checks of `SetProofConfig.s.sol` and the output of `proof-config` are covered by tests. The whole procedure has not been run against a deployed settlement yet.

## What L1 holds

| On L1 | Where | Changed by |
| --- | --- | --- |
| Proof configuration: the verifier `acceptRange` calls (`rangeVerifier`), the aggregation key, the key commitments of the range, DA and signature programs, and the rollup configuration hash | Storage of `L1Settlement` | `setProgramKeys`, `setProofConfig`, `withdrawProofConfig`, each only as the data of `upgradeAndCall` on the proxy admin |
| The routes of the verifier, if it is a `ZKMVerifierGateway` | Storage of the gateway | `addRoute` and `freezeRoute`, by the gateway's owner |

There is one proof configuration and it is replaced in one transaction. No time exists in which the old and the new one are both accepted, so proofs made under the old one are rejected from that transaction on ([Proof configuration](settlement.md#proof-configuration)).

## Kinds of upgrade

| Change | Program keys | Rollup configuration hash | Call |
| --- | --- | --- | --- |
| A guest is rebuilt: a fix, or a new revision of the Metis crates that leaves the configuration's encoding alone | Change | Same | `setProgramKeys` |
| A new Ziren version | All four change | Same | `setProgramKeys`, with the verifier of that version |
| The network configuration changes and the guests can already replay it: a Hub upgrade height is scheduled, the Outbox successor is scheduled, the L1 authority gets a new fork time | Same | Changes | `setProofConfig` |
| Both: a Hub upgrade that ships new execution code, or a change of how the configuration is hashed | Change | Changes | `setProofConfig` |
| A faulty program has to stop settling | — | — | `withdrawProofConfig`, then `setProofConfig` to resume |

You do not pick the call by hand: `SetProofConfig.s.sol` picks `setProgramKeys` when the settlement already holds the hash of the new configuration and `setProofConfig` otherwise. `setProgramKeys` does not take the hash, so a program upgrade cannot change the network configuration. It takes the verifier with the keys: the script passes the one in place unless `METIS_RANGE_VERIFIER` names another.

The rollup configuration is an input of the range program, which commits its hash. Changing a value of it changes no program key; only a rebuilt guest does.

## Scripts and commands

| Step | Repository | Script or command | What it does |
| --- | --- | --- | --- |
| Build the guests | this one | `guest/build.sh <da\|signature\|range\|aggregation>` | Builds one guest ELF |
| Print the configuration | this one | `cargo run -p metis-prover --bin proof-config` | Prints the four program keys of the ELFs and the rollup configuration of the network's Genesis files, field by field, with its hash. Needs no database, L1 or Metis node |
| Check it and get the call | Metis | [`contracts/script/SetProofConfig.s.sol`](https://github.com/metisl2/metis/blob/main/contracts/script/SetProofConfig.s.sol) | Recomputes the hash in Solidity, compares the configuration with the deployed settlement, picks the call, runs it as the owner of the proxy admin and prints it. Broadcasts nothing |
| Hash definition | Metis | `rollupConfigHash` and `l1AuthorityHash` of [`SettlementRange.sol`](https://github.com/metisl2/metis/blob/main/contracts/contracts/l1/SettlementRange.sol) | What the script hashes with. The range program computes the same ([`crates/range`](../crates/range/src/lib.rs)) |
| Send the call | — | The upgrade owner's own wallet or governance | No script of either repository sends it |

Not used by an upgrade: `tools/deployment/l1.mjs` and `contracts/script/DeployL1.s.sol` of Metis deploy a new settlement. Their `settlement.json` takes the Genesis proof configuration under `proofConfig`, with the same five keys as the `proofConfig` object that `proof-config` prints; the verifier is its `rangeVerifier`.

## Procedure

Steps 1 to 4 change nothing on L1 and are done while the service still runs.

### 1. Build the new programs

For a new Ziren version, change the Ziren revision in the root `Cargo.toml` and in every `guest/*/Cargo.toml`; `scripts/check-dependencies.py` checks that they agree. For a new revision of the Metis crates, update them in the root `Cargo.lock` and in every `guest/*/Cargo.lock`. Then:

```sh
guest/build.sh da && guest/build.sh signature && guest/build.sh range && guest/build.sh aggregation
```

### 2. Print the configuration

```sh
cargo run -p metis-prover --bin proof-config -- \
  --network-dir <directory with manifest.json and authority.json> \
  --execution-genesis <execution height of Metis Genesis> \
  --outbox-domain <L1Settlement.outboxDomain> \
  > proof-config.json
```

- A network whose Outbox has a scheduled successor also gives `--successor-outbox-domain` and `--outbox-activation` (`successorOutboxDomain` and `outboxActivationE` of the settlement). A network without an Outbox gives none of the three.
- The ELFs are read from where `guest/build.sh` leaves them; `--da-elf`, `--signature-elf`, `--range-elf` and `--aggregation-elf` name others.
- `--execution-genesis` is the service's `EXECUTION_GENESIS`.

### 3. Prepare the verifier, if it changes

- Groth16 and PLONK: the verifier belongs to a Ziren version. A new version needs that version's verifier; a rebuilt guest does not.
- Shrink: the verifier also belongs to a Ziren version. It pins the shrink key and the recursion root and takes the aggregation key from the settlement's proof configuration, so a rebuilt aggregation guest keeps it. For a new Ziren version, export a shrink proof under that version and build the verifier as in [the shrink verifier guide](shrink-verifier.md#3-build-the-verifier) ([shrink proofs](prover.md#shrink-proofs)). The service sends a shrink proof in two transactions, the first to the verifier itself (`prepare`), so the verifier must be built to take them, which `scripts/build-native.py` does.

How the settlement reaches the new verifier depends on its `rangeVerifier`:

- A `ZKMVerifierGateway`: the gateway's owner adds the verifier as a route (`addRoute`). The settlement does not change.
- A verifier itself: it is a value of the proof configuration. Deploy the new verifier and give its address to the script of step 4 in `METIS_RANGE_VERIFIER`; the call then sets it together with the keys. The implementation and the settlement profile do not change. The script only requires the address to hold code, so review the verifier as you would an implementation.

### 4. Check the configuration against the settlement

In the Metis repository, at the revision the settlement was deployed from:

```sh
cd contracts
METIS_PROOF_CONFIG="$(cat proof-config.json)" METIS_SETTLEMENT="$SETTLEMENT" \
  forge script script/SetProofConfig.s.sol --rpc-url "$L1_RPC_URL"
```

Add `METIS_RANGE_VERIFIER="$VERIFIER"` when step 3 deployed a verifier the settlement is to call directly. Without it the configuration keeps the verifier in place.

The script stops with the name of the first check that fails:

| Check | Against |
| --- | --- |
| `rollupConfigHash` of the document's rollup configuration is the document's hash | Solidity's own computation |
| Network instance | `L1Settlement.network` |
| Outbox domain, successor domain and activation height | `outboxDomain`, `successorOutboxDomain`, `outboxActivationE` |
| L1 chain ID of the authority | The chain of `--rpc-url` |
| Ethereum Genesis hash, Gloas epoch, Beacon preset | `network`, `gloasEpoch`, `slotsPerEpoch` of the settlement's `HistoryRegistry` |
| The call succeeds as the owner of the proxy admin, and the settlement then holds the configuration with its implementation unchanged | A simulation on the state of `--rpc-url` |

It prints which call it picked, the sender (the owner of the proxy admin), the target (the proxy admin) and the calldata.

L1 holds nothing to check these fields against, so review them in `proof-config.json`: the execution chain ID and profile, the Hub upgrade heights, the execution Genesis height, and the rest of the L1 authority (Beacon Genesis, fork versions, checkpoint, fork times and blob schedules).

### 5. Stop the service

Stop it once its last settlement is mined. Proofs it has made for Batches that are not settled are of no use after the next step.

### 6. Send the call

If a verifier changed and the settlement calls a gateway, add its route first, so that the first settlement under the new configuration finds it. With shrink proofs behind a gateway, also give the service the new verifier in `SHRINK_VERIFIER` before it is started again: a proof whose `prepare` or `acceptRange` reverts for 15 minutes is given up and made again ([failures](prover.md#failures)).

The upgrade owner sends the calldata of step 4 to the proxy admin, for example:

```sh
cast send "$PROXY_ADMIN" "$CALLDATA" --rpc-url "$L1_RPC_URL" --account <upgrade owner>
```

The settlement Owner cannot send it. The implementation and the settlement profile do not change, and Accepted records are not touched.

### 7. Confirm and start the service

```sh
cast call "$SETTLEMENT" "proofConfig()((address,bytes32,bytes32,bytes32,bytes32,bytes32))" --rpc-url "$L1_RPC_URL"
```

The first value is the verifier: the one of `METIS_RANGE_VERIFIER`, or the one that was in place. The other five are, in order, those of `proofConfig` in `proof-config.json`. Start the service with the new ELFs:

- It logs its five values as `programs set up`. With a real backend it stops if they differ from the settlement's.
- Requests are keyed by the program keys and the rollup configuration hash, so nothing made under the old ones is reused. Unsettled Batches are proven again.

## Withdrawing a configuration

For a faulty program the upgrade owner withdraws the configuration. No range is accepted and no service starts until one is set again. There is no script for it:

```sh
ADMIN=$(cast admin "$SETTLEMENT" --rpc-url "$L1_RPC_URL")
IMPLEMENTATION=$(cast implementation "$SETTLEMENT" --rpc-url "$L1_RPC_URL")
cast send "$ADMIN" "upgradeAndCall(address,address,bytes)" \
  "$SETTLEMENT" "$IMPLEMENTATION" "$(cast calldata 'withdrawProofConfig()')" \
  --rpc-url "$L1_RPC_URL" --account <upgrade owner>
```

To resume, run the procedure from step 2. The settlement holds no hash and no verifier while withdrawn, so the script picks `setProofConfig` and has no verifier to keep: give the verifier in `METIS_RANGE_VERIFIER`, also when it is the one that was in place before the withdrawal.

## What an upgrade does not do

- It does not keep two configurations. A service still running when the configuration is replaced settles nothing: its public values no longer equal `proofPublicValues`, so it sends no proof.
- It does not change Accepted records, published Batches, the settlement profile or the implementation.
- It does not upgrade Metis nodes. A change of the network configuration that the nodes must follow, such as a Hub upgrade height, is released for them separately and takes effect at the height the configuration names.

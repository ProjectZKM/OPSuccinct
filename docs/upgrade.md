# Upgrades

How to move a running settlement to new guest programs, a new Ziren version, a changed network configuration or a new protocol version: what changes on L1, in which order, and which tools the procedure uses.

Status: the deployment script of the verifier adapter and the output of `proof-config` are covered by tests, and so is approving and disabling a configuration on a local L1 ([`prover/tests/l1.rs`](../prover/tests/l1.rs)). The whole procedure has not been run against a deployed settlement yet.

## What L1 holds

| On L1 | Where | Changed by |
| --- | --- | --- |
| Proof configurations, by `proofConfigHash`: a verifier, a protocol version, a history version, whether it is enabled | Storage of `L1Settlement` (`proofConfigs`) | `approveProofConfig` and `disableProofConfig`, by the settlement's upgrade owner |
| The Ziren verifier, the aggregation key, the key commitments of the range, DA and signature programs, the configuration hash | Immutables of the configuration's verifier, a [`MetisZirenVerifier`](../contracts/metis-verifier/) | Nothing: another value is another verifier |
| The protocol schedule | Storage of `L1Settlement` (`upgrades`) | `appendUpgrade`, by the upgrade owner |
| The routes of the Ziren verifier, if it is a `ZKMVerifierGateway` | Storage of the gateway | `addRoute` and `freezeRoute`, by the gateway's owner |

The upgrade owner is the owner of the settlement's proxy admin. It calls the settlement itself; the settlement's own owner cannot make these calls.

Configurations do not replace one another. A new one is approved beside the old one, both are accepted while both are enabled, and the old one is disabled when nothing is to settle under it any more. A hash is used once: a disabled configuration cannot be enabled again, and no other can take its hash ([Proof configuration](settlement.md#proof-configuration)).

## Kinds of upgrade

| Change | What is new | Calls |
| --- | --- | --- |
| A guest is rebuilt: a fix, or a new revision of the Metis crates | Program keys, so a verifier adapter and a `proofConfigHash` | `approveProofConfig`, later `disableProofConfig` of the old one |
| A new Ziren version | All four program keys and the Ziren verifier, so an adapter and a hash | Same |
| The network configuration changes: the L1 authority gets a new fork time | The configuration hash, so an adapter and a hash | Same |
| A new protocol version | An adapter and a hash for that version, then the upgrade in the schedule | `approveProofConfig`, then `appendUpgrade` |
| A faulty program has to stop settling | — | `disableProofConfig` |

Every one of them deploys an adapter. Its `proofConfigHash` follows from the protocol version, the history version, the four programs, the configuration hash and the Ziren verifier's `VERIFIER_HASH`, so a change of any of them is another hash.

A new protocol version leaves the earlier version's configuration enabled: Batches from before the upgrade's time are of the earlier version and still settle under it.

## Tools

| Step | Repository | Tool | What it does |
| --- | --- | --- | --- |
| Build the guests | this one | `guest/build.sh <da\|signature\|range\|aggregation>` | Builds one guest ELF |
| Print the configuration | this one | `cargo run -p metis-prover --bin proof-config` | Prints the four program keys of the ELFs and the configuration of the network's Genesis files, field by field, with its hash. Needs no database, L1 or Metis node |
| Deploy the adapter | this one | [`contracts/metis-verifier/script/Deploy.s.sol`](../contracts/metis-verifier/script/Deploy.s.sol) | Recomputes the configuration hash in Solidity, deploys `MetisZirenVerifier` and prints its address, code hash, the four values of its settlement program, their commitment and its `proofConfigHash` |
| Plan and check the governance calls | Metis | `tools/deployment/l1.mjs` ([L1 deployment guide](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md)) | `derive-proof`, `plan-proof`, `verify-proof`, `plan-upgrade`, `verify-upgrade`, `plan-disable`, `verify-disable`. They simulate, print `from`, `to` and `data`, and check the result. They do not sign |
| Send the calls | — | The upgrade owner's own wallet or governance | No tool of either repository sends them |

## Procedure

Steps 1 to 4 change nothing the running service uses, and are done while it runs.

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
  > proof-config.json
```

- The ELFs are read from where `guest/build.sh` leaves them; `--da-elf`, `--signature-elf`, `--range-elf` and `--aggregation-elf` name others.
- `--execution-genesis` is the service's `EXECUTION_GENESIS`.

L1 holds nothing to check the configuration against, so review it in `proof-config.json`: the execution chain ID, the execution Genesis height, and the L1 authority (chain ID, Genesis, Beacon Genesis, fork versions, checkpoint, fork times and blob schedules).

### 3. Prepare the Ziren verifier, if it changes

- Groth16 and PLONK: the verifier belongs to a Ziren version. A new version needs that version's verifier; a rebuilt guest does not.
- Shrink: the verifier also belongs to a Ziren version. It pins the shrink key and the recursion root and takes the aggregation key from its caller, so a rebuilt aggregation guest keeps it. For a new Ziren version, export a shrink proof under that version and build the verifier as in [the shrink verifier guide](shrink-verifier.md#3-build-the-verifier) ([shrink proofs](prover.md#shrink-proofs)). The service sends a shrink proof in two transactions, the first to the verifier itself (`prepare`), so the verifier must be built to take them, which `scripts/build-native.py` does.

The adapter of step 4 names a Ziren verifier or a `ZKMVerifierGateway`. Behind a gateway, the gateway's owner adds the new verifier as a route (`addRoute`) before the first settlement under the new configuration. The adapter pins the `VERIFIER_HASH` of what it names at its deployment.

### 4. Deploy the adapter

```sh
cd contracts/metis-verifier
METIS_PROOF_CONFIG=proof-config.json ZIREN_VERIFIER="$VERIFIER" \
PROTOCOL_VERSION=<version the configuration settles> HISTORY_VERSION=1 \
  forge script script/Deploy.s.sol --rpc-url "$L1_RPC_URL" --account <deployer> --broadcast
```

`METIS_PROOF_CONFIG` is a path inside `contracts/metis-verifier` or `prover/tests/data`, which are the directories the script may read. The script stops if the configuration hash of the document is not the hash of the configuration it lists. Anyone can deploy an adapter: it has no owner and no state, and it settles nothing until the upgrade owner approves its hash.

`HISTORY_VERSION` is the version `HistoryRegistry` registers checkpoints under, 1 today. These programs take those checkpoints and authenticate history under them along the execution chain ([L1 anchor authentication](l1-anchor.md#why-the-execution-chain)).

### 5. Approve the configuration

In the Metis repository, follow [Approve a proof program](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md#approve-a-proof-program) with what step 4 printed:

| `proof.json` | From step 4 |
| --- | --- |
| `settlementProgram` | `aggregationProgramID`, `childProgramsCommitment`, `verificationKeyCommitment`, `backendJournalSchema` |
| `rangeVerifier` | `verifier` and `codeHash` |
| `version`, `historyVersion` | `PROTOCOL_VERSION`, `HISTORY_VERSION` |

`derive-proof` must give the `proofConfigHash` step 4 printed. The upgrade owner sends the planned `approveProofConfig`, and `verify-proof` checks the result. The settlement itself requires the hash to be the one it recomputes, and the adapter to answer the same from `proofConfigHash()`.

```sh
cast call "$SETTLEMENT" "proofConfigs(bytes32)(address,uint32,uint32,bool)" "$PROOF_CONFIG_HASH" --rpc-url "$L1_RPC_URL"
```

### 6. Move the service

For new programs, a new Ziren version or a changed network configuration, of the same protocol version:

1. Stop the service once its last settlement is mined.
2. Start it with the new ELFs and the new `PROOF_CONFIG_HASH`. It logs its values as `programs set up` and, with a real backend, stops if they differ from the adapter's.
3. Requests are keyed by the program keys, the configuration hash and the proof configuration, so nothing made under the old ones is reused. Unsettled Batches are proven again.
4. Disable the old configuration ([below](#disabling-a-configuration)) when nothing is to settle under it.

With shrink proofs behind a gateway, also give the service the new verifier in `SHRINK_VERIFIER`: a proof whose `prepare` or `acceptRange` reverts for 15 minutes is given up and made again ([failures](prover.md#failures)).

### 7. A new protocol version

After step 5 for the new version, the upgrade owner appends the upgrade to the schedule ([Append a protocol version](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md#append-a-protocol-version)): `appendUpgrade` takes the version, the execution time it starts at, and the approved `proofConfigHash` of that version.

- Batches do not cross the time: the settlement registers a Batch only if its first and last execution time have one version.
- The service of the earlier version keeps settling its Batches and stops its frontier at the first Batch of the new version, which it logs.
- Start a second service with the new version's ELFs, its `PROOF_CONFIG_HASH`, a database of its own and a prover key of its own, so that the two do not take each other's lock or nonces. It reads the schedule up to its version at start, so start it after `appendUpgrade` is mined. It settles from the first Batch of its version, once the earlier service has settled up to it.
- The earlier service can be stopped when the cursor has passed its last Batch.

The guests of the new version must replay under its rules: they are built from a revision of the Metis crates that knows the version.

## Disabling a configuration

For a faulty program, or an old configuration nothing settles under any more, the upgrade owner disables the hash ([Disable a proof configuration](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md#disable-a-proof-configuration)):

```sh
cast send "$SETTLEMENT" "disableProofConfig(bytes32)" "$PROOF_CONFIG_HASH" \
  --rpc-url "$L1_RPC_URL" --account <upgrade owner>
```

No range is accepted under it from then on, and a service of it sends nothing. It cannot be enabled again: to resume with the same programs, deploy and approve a configuration of another hash, which needs another program, Ziren verifier, configuration or version.

## What an upgrade does not do

- It does not change Accepted records or published Batches. An Accepted record names the configuration it was accepted under.
- It does not change an adapter. The address of a configuration's verifier and everything it pins stay as approved.
- It does not upgrade Metis nodes. A protocol version is released for them separately and takes effect at the execution time the schedule names.
- It does not change the history version. That is an upgrade of `HistoryRegistry` ([Upgrade the History Registry](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md#upgrade-the-history-registry)), after which new checkpoints need configurations of the new version.

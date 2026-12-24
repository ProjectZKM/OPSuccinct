# Upgrades

How to move a running settlement to new guest programs, a new Ziren version, a changed network configuration or a new protocol version. This page lists what changes on L1, in which order, and with which tools.

**Status.** Tests cover the adapter's deployment script, the output of `proof-config`, and approving and disabling a configuration on a local L1 ([`prover/tests/l1.rs`](../prover/tests/l1.rs)). The whole procedure has not been run against a deployed settlement.

## What L1 holds

| On L1 | Where | Changed by |
| --- | --- | --- |
| Proof configurations, by `proofConfigHash`: a verifier, a protocol version, a history version, whether it is enabled | Storage of `L1Settlement` (`proofConfigs`) | `approveProofConfig` and `disableProofConfig`, by the settlement's upgrade owner |
| The Ziren verifier, the aggregation key, the key commitments of the range, DA and signature programs, the configuration hash | Immutables of the configuration's verifier, a [`MetisZirenVerifier`](../contracts/metis-verifier/) | Nothing. Another value means another verifier |
| The protocol schedule | Storage of `L1Settlement` (`upgrades`) | `appendUpgrade`, by the upgrade owner |

The upgrade owner is the owner of the settlement's proxy admin. It calls the settlement directly. The settlement's own owner cannot make these calls.

Configurations do not replace one another:

- A new one is approved next to the old one, and both are accepted while both are enabled.
- The old one is disabled once nothing is left to settle under it.
- A hash is used once. A disabled configuration cannot be enabled again, and its hash cannot be reused ([Proof configuration](settlement.md#proof-configuration)).

## Kinds of upgrade

| Change | What is new | Calls |
| --- | --- | --- |
| A guest is rebuilt: a fix, or a new revision of the Metis crates | Program keys, so a verifier adapter and a `proofConfigHash` | `approveProofConfig`, later `disableProofConfig` of the old one |
| A new Ziren version | All four program keys and the Ziren verifier, so an adapter and a hash | Same |
| The network configuration changes: the L1 authority gets a new fork time | The configuration hash, so an adapter and a hash | Same |
| A new protocol version | An adapter and a hash for that version, then the upgrade in the schedule | `approveProofConfig`, then `appendUpgrade` |
| A faulty program has to stop settling | Nothing | `disableProofConfig` |

Every row except the last deploys an adapter. Its `proofConfigHash` follows from the protocol version, the history version, the four programs, the configuration hash and the Ziren verifier's `VERIFIER_HASH`, so changing any of them gives another hash.

A new protocol version leaves the earlier version's configuration enabled. Batches from before the upgrade time have the earlier version and still settle under it.

## Tools

| Step | Repository | Tool | What it does |
| --- | --- | --- | --- |
| Build the guests | this one | `guest/build.sh <da\|signature\|range\|aggregation>` | Builds one guest ELF |
| Print the configuration | this one | `cargo run -p metis-prover --bin proof-config` | Prints the four program keys of the ELFs and the configuration of the network's Genesis files, field by field, with its hash. Needs no database, L1 or Metis node |
| Deploy the adapter | this one | [`contracts/metis-verifier/script/Deploy.s.sol`](../contracts/metis-verifier/script/Deploy.s.sol) | Recomputes the configuration hash in Solidity, deploys `MetisZirenVerifier` and prints its address, code hash, the four values of its settlement program, their commitment and its `proofConfigHash` |
| Plan and check the governance calls | Metis | `tools/deployment/l1.mjs` ([L1 deployment guide](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md)) | `derive-proof`, `plan-proof`, `verify-proof`, `plan-upgrade`, `verify-upgrade`, `plan-disable`, `verify-disable`. They simulate, print `from`, `to` and `data`, and check the result. They do not sign |
| Send the calls | Neither | The upgrade owner's own wallet or governance | No tool of either repository sends them |

## Procedure

Steps 1 to 4 change nothing the running service uses, so do them while it runs.

### 1. Build the new programs

- **New Ziren version:** change the Ziren revision in the root `Cargo.toml`, in `prover/Cargo.toml` and in every `guest/*/Cargo.toml`. `scripts/check-dependencies.py` checks that they agree.
- **New revision of the Metis crates:** update them in the root `Cargo.lock` and in every `guest/*/Cargo.lock`.

Then build:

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

- The ELFs are read from where `guest/build.sh` leaves them. `--da-elf`, `--signature-elf`, `--range-elf` and `--aggregation-elf` select others.
- `--execution-genesis` is the service's `EXECUTION_GENESIS`.

L1 holds nothing to check the configuration against, so review `proof-config.json` by hand: the execution chain ID, the execution Genesis height, and the L1 authority (chain ID, Genesis, Beacon Genesis, fork versions, checkpoint, fork times and blob schedules).

### 3. Prepare the Ziren verifier, if it changes

The verifier belongs to a Ziren version. A new Ziren version needs a new verifier. A rebuilt guest does not.

- **Groth16 and PLONK:** use the released verifier of that Ziren version.
- **Shrink:** the verifier pins the shrink key and the recursion root, and takes the aggregation key from its caller, so a rebuilt aggregation guest keeps it. For a new Ziren version, export a shrink proof under that version and build the verifier as in [the shrink verifier guide](shrink-verifier.md#3-build-the-verifier) ([shrink proofs](prover.md#shrink-proofs)). The service sends a shrink proof in two transactions, the first to the verifier's `prepare`. `scripts/build-native.py` builds a verifier that takes them.

The adapter of step 4 names the Ziren verifier directly and pins its `VERIFIER_HASH` at deployment. That hash enters the `proofConfigHash`, so the approval covers that exact verifier. The adapter cannot name a `ZKMVerifierGateway`: a gateway has no `VERIFIER_HASH`, and its owner could change what verifies a proof without a new approval.

### 4. Deploy the adapter

```sh
cd contracts/metis-verifier
METIS_PROOF_CONFIG=proof-config.json ZIREN_VERIFIER="$VERIFIER" \
PROTOCOL_VERSION=<version the configuration settles> HISTORY_VERSION=1 \
  forge script script/Deploy.s.sol --rpc-url "$L1_RPC_URL" --account <deployer> --broadcast
```

- `METIS_PROOF_CONFIG` must be a path inside `contracts/metis-verifier` or `prover/tests/data`, the directories the script may read.
- The script stops if the configuration hash in the document is not the hash of the configuration it lists.
- Anyone can deploy an adapter. It has no owner and no state, and it settles nothing until the upgrade owner approves its hash.

- `HISTORY_VERSION` is the version `HistoryRegistry` registers checkpoints under, currently 1. These programs authenticate history under those checkpoints along the execution chain ([L1 anchor authentication](l1-anchor.md#why-the-execution-chain)).

### 5. Approve the configuration

In the Metis repository, follow [Approve a proof program](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md#approve-a-proof-program) with what step 4 printed:

| `proof.json` | From step 4 |
| --- | --- |
| `settlementProgram` | `aggregationProgramID`, `childProgramsCommitment`, `verificationKeyCommitment`, `backendJournalSchema` |
| `rangeVerifier` | `verifier` and `codeHash` |
| `version`, `historyVersion` | `PROTOCOL_VERSION`, `HISTORY_VERSION` |

`derive-proof` must give the `proofConfigHash` that step 4 printed. The upgrade owner sends the planned `approveProofConfig`, and `verify-proof` checks the result. The settlement itself requires the hash to equal the one it recomputes and the one the adapter's `proofConfigHash()` returns.

To read the result:

```sh
cast call "$SETTLEMENT" "proofConfigs(bytes32)(address,uint32,uint32,bool)" "$PROOF_CONFIG_HASH" --rpc-url "$L1_RPC_URL"
```

### 6. Move the service

For new programs, a new Ziren version or a changed network configuration, with the protocol version unchanged:

1. Stop the service once its last settlement is mined.
2. Start it with the new ELFs and the new `PROOF_CONFIG_HASH`. It logs its values as `programs set up`. With a real backend it stops if they differ from the adapter's.
3. Unsettled Batches are proven again. Requests are keyed by the program keys, the configuration hash and the proof configuration, so nothing made under the old ones is reused.
4. Disable the old configuration ([below](#disabling-a-configuration)) once nothing is left to settle under it.

### 7. A new protocol version

After step 5 for the new version, the upgrade owner appends the upgrade to the schedule ([Append a protocol version](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md#append-a-protocol-version)). `appendUpgrade` takes the version, the execution time it starts at, and that version's approved `proofConfigHash`.

- **Batches do not cross the upgrade time.** The settlement registers a Batch only if its first and last execution time have the same version.
- **The earlier service keeps running.** It settles its own Batches, stops its frontier at the first Batch of the new version, and logs that.
- **Start a second service** with the new version's ELFs and `PROOF_CONFIG_HASH`, its own database and its own prover key, so the two do not take each other's lock or nonces. It reads the schedule up to its version at start, so start it after `appendUpgrade` is mined. It settles from the first Batch of its version, once the earlier service has settled up to it.
- **Stop the earlier service** when the cursor has passed its last Batch.

The new version's guests must replay under its rules, so build them from a revision of the Metis crates that knows the version.

## Disabling a configuration

For a faulty program, or an old configuration with nothing left to settle, the upgrade owner disables the hash ([Disable a proof configuration](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md#disable-a-proof-configuration)):

```sh
cast send "$SETTLEMENT" "disableProofConfig(bytes32)" "$PROOF_CONFIG_HASH" \
  --rpc-url "$L1_RPC_URL" --account <upgrade owner>
```

From then on no range is accepted under it, and a service running under it sends nothing. It cannot be enabled again. To resume, deploy and approve a configuration with another hash, which requires another program, Ziren verifier, configuration or version.

## What an upgrade does not do

- It does not change Accepted records or published Batches. An Accepted record names the configuration it was accepted under.
- It does not change an adapter. A configuration's verifier address and everything it pins stay as approved.
- It does not upgrade Metis nodes. A protocol version is released for them separately and takes effect at the execution time the schedule names.
- It does not change the history version. That is an upgrade of `HistoryRegistry` ([Upgrade the History Registry](https://github.com/metisl2/metis/blob/main/docs/guides/l1-deployment.md#upgrade-the-history-registry)), after which new checkpoints need configurations of the new version.

# End-to-end run with real proofs

A record of settling Metis Batches on a local L1 devnet with real Ziren
proofs, made on a GPU and verified on chain, by the Groth16 verifier or by
the shrink verifier.

[Commands](#commands) starts every part of such a run, from the L1 to the
settlement.

[Result](#result) is the run of 2026-12-10: four programs (DA, signature,
range, aggregation), a settlement that takes a claim and the name of a proof
configuration, and Blob coverage checked in the proof. Where a case was run
more than once, only the latest run is recorded.
[A full Batch](#a-full-batch) is of an earlier devnet of the same day,
[Gas under Osaka](#gas-under-osaka) of 2026-12-09, and
[The shrink mode of the service](#the-shrink-mode-of-the-service) of
2026-12-18 and 2026-12-23.

## Commands

The commands that settle one Batch (heights 1..=2) with a shrink proof on a
local L1, as in [the run of 2026-12-23](#settled-in-two-transactions). Run
them in order in one Bash shell. Everything here is for a local devnet: the
keys are public test keys.

Needed: Docker, Go, Rust, Foundry, Node.js with pnpm, `jq`, the AWS CLI,
Python 3.11 with
[the verifier's requirements](shrink-verifier.md#1-set-up), solc 0.8.30, the
guest toolchain ([Run](prover.md#run)) and an NVIDIA GPU for Ziren.

### 1. Build

```sh
export OPS=/path/to/OPSuccinct METIS=/path/to/metis   # the settlement branch
export RUN=/path/outside/both/repositories            # everything this run writes
export SOLC=/path/to/solc-0.8.30
mkdir -p $RUN/bin

cd $OPS
for g in da signature range aggregation; do guest/build.sh $g; done
cargo build --release -p metis-prover --bin prover
cargo build --release -p ziren-shrink-export --features machine --example export_fixture

cd $METIS
make bootstrap-js bootstrap-contracts
(cd contracts && forge build)
go build -o $RUN/bin/metis-node ./cmd/metis-node
GOBIN=$RUN/bin go install github.com/islishude/eth-genesis-generator/cmd/ethgen@v0.0.3
```

`guest/build.sh` takes the toolchain `zkm`; name another one, on rustc 1.100
or later, in `ZKM_GUEST_TOOLCHAIN`.

### 2. Start the L1

Two geth and two Prysm nodes with one validator client: minimal preset, 2 s
slots, Gloas from epoch 16. `up.sh` returns when both nodes have finalized a
checkpoint, and `sources.json` then holds their URLs.

```sh
cd $METIS && mkdir -p build
work=$(mktemp -d build/settlement.XXXXXX)   # relative: the Metis tools expect it
export W=$PWD/$work METIS_L1_SOURCES=$PWD/$work/sources.json
export COMPOSE_PROJECT_NAME=metis-$(basename $work | tr '[:upper:].' '[:lower:]-')

$RUN/bin/ethgen init --preset-base minimal --out $work --chain-id 754157 \
  --validator-count 64 --fork fulu --fork-epoch gloas=16 \
  --execution-contracts system,utils --consensus-param SLOT_DURATION_MS=2000 \
  --prefund 0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266=100000000000000000000
$RUN/bin/ethgen generate --config $work/genesis.yaml --out $work/network
(umask 077; openssl rand -hex 32 > $work/jwt)
METIS_REFERENCE_STATE_SCHEME=hash METIS_REFERENCE_GCMODE=archive \
  METIS_L1_DATA=$work bash tools/l1/up.sh
bash tools/l1/capture.sh $work

export ETH_RPC_URL=$(jq -r .el0 $W/sources.json)       # execution, read by cast
export L1_BEACON_RPC=$(jq -r .bn0 $W/sources.json)     # Beacon
```

### 3. Deploy the Metis contracts

```sh
node tools/da/deploy-local.mjs $work

export SETTLEMENT=$(jq -r .address $W/route.json)
# The upgrade owner of this deployment, also an authorized prover.
export KEY=$(cast wallet private-key \
  "test test test test test test test test test test test junk" 1)
```

`route.json` holds the addresses. The settlement starts with a development
verifier, which steps 7 and 9 replace.

### 4. Make the history and publish a Batch

Heights 1..=5, of which the Batch of 1..=2 is published to the L1 and to the
DA archive:

```sh
mkdir $work/history
METIS_GENESIS_SOURCE_DIR=$W/source METIS_MIXED_HISTORY=$W/history \
  go test -count=1 -run '^TestMixedHistory$' ./node
$RUN/bin/metis-node replay signed --network $work/source \
  --datadir $work/producer --records $work/history --through 5 > $work/head.json

export AWS_ACCESS_KEY_ID=metis-da AWS_SECRET_ACCESS_KEY=metis-da-development
export AWS_DEFAULT_REGION=us-east-1 AWS_EC2_METADATA_DISABLED=true
docker compose -f tools/l1/compose.yaml --profile da up -d --no-deps da-archive
endpoint=http://$(docker compose -f tools/l1/compose.yaml --profile da port da-archive 9000)
until aws --endpoint-url $endpoint s3 mb s3://replay-da; do sleep 2; done
export METIS_DA_ARCHIVE_CONFIG=$W/da-archive.json
jq -n --arg endpoint $endpoint \
  '[{Bucket:"replay-da",Region:"us-east-1",Endpoint:$endpoint}]' > $METIS_DA_ARCHIVE_CONFIG

bash tools/da/prepare-range.sh $work first 2
```

### 5. Start the Metis node

An archive node with the same history, which serves the prover:

```sh
source tools/devnet/standalone.sh
prepare_standalone_node $RUN/bin/metis-node $RUN/node $W/source archive
$RUN/bin/metis-node replay signed --datadir $RUN/node --network $W/source \
  --records $W/history --resume --through 5
nohup $RUN/bin/metis-node run --datadir $RUN/node --network $W/source \
  --history.mode archive --http --http.port 24745 \
  --http.api eth,net,web3,metis > $RUN/node.log 2>&1 &
```

### 6. Start the GPU server and the database

Start `zkm-gpu-server` with Docker or as an application of zkm-fleet. Both
publish it on `127.0.0.1:50600` of the GPU machine. It has no
authentication, so keep it on the loopback.

**With Docker**, on a machine whose GPUs are yours to use. The server listens
on 30000 in this image, whatever port the image declares:

```sh
docker run -d --name zkm-gpu-server --gpus '"device=0"' --shm-size 32g \
  -e RUST_LOG=info -p 127.0.0.1:50600:30000 \
  ghcr.io/projectzkm/ziren-gpu:28a4b3e-ee571871
```

**With fleet**, on a machine whose GPUs the fleet gives out. The fleet takes
an application as ready when its `health_path` answers 200, and the server
answers 404 to everything but its RPC. So the container also runs a small
forwarder on 8080, in Perl because the image has no Python: it answers
`/healthz` and passes every other connection to the server.

```sh
cat > $RUN/front.pl <<'PERL'
# Listens on 8080: answers GET /healthz (200 while the GPU server accepts
# connections) and passes every other connection through to it.
use strict; use IO::Socket::INET; use Socket;
my ($port, $back) = @ARGV;
$SIG{CHLD} = 'IGNORE'; $SIG{PIPE} = 'IGNORE';
my $l = IO::Socket::INET->new(LocalAddr => '0.0.0.0', LocalPort => $port, Listen => 128, ReuseAddr => 1) or die "listen: $!";
sub put { my ($s, $d) = @_; my $o = 0; while ($o < length $d) { my $n = syswrite($s, $d, length($d) - $o, $o); return 0 unless defined $n; $o += $n } 1 }
sub pump { my ($a, $b) = @_; my $d; while (sysread($a, $d, 1 << 18)) { put($b, $d) or last } shutdown($b, 1) }
while (1) {
  my $c = $l->accept or next;
  my $pid = fork; if ($pid) { close $c; next }
  close $l; $SIG{CHLD} = 'DEFAULT';
  my $head = ''; my $d;
  while (length $head < 12) { sysread($c, $d, 65536) or exit; $head .= $d }
  my $s = IO::Socket::INET->new(PeerAddr => '127.0.0.1', PeerPort => $back, Timeout => 3);
  if ($head =~ m{^GET /healthz}) { my ($t, $b) = $s ? ('200 OK', 'ok') : ('503 Service Unavailable', 'no'); put($c, "HTTP/1.1 $t\r\nContent-Length: 2\r\nConnection: close\r\n\r\n$b"); exit }
  $s or exit; put($s, $head) or exit;
  my $k = fork; if (!$k) { pump($s, $c); exit }
  pump($c, $s); waitpid $k, 0; exit;
}
PERL

jq -n --arg front "$(base64 -w0 $RUN/front.pl)" '{
  kind: "app", image: "ghcr.io/projectzkm/ziren-gpu:28a4b3e-ee571871",
  replicas: 1, gpus: 1, cpus: 16, shm_gb: 32, memory_gb: 64, memory_limit_gb: 80,
  runtime: {executor: "shim", driver: "docker"},
  port_base: 50600, container_port: 8080, health_path: "/healthz",
  ready_timeout_s: 600, stop_timeout_s: 60,
  entrypoint: "bash",
  command: ["-c", "echo \($front) | base64 -d > /tmp/front.pl; zkm-gpu-server & perl /tmp/front.pl 8080 30000 & wait -n; exit 1"],
  env: {
    CUDA_VISIBLE_DEVICES: "{gpus}", ZKM_GPU_DEVICES: "{gpus}",
    NVIDIA_DRIVER_CAPABILITIES: "compute,utility", RAYON_NUM_THREADS: "{cpu_count}",
    VERIFY_VK: "true", SHARD_SIZE: "16777216", ZIREN_PROCESS_PER_GPU: "1",
    TMPDIR: "/dev/shm", RUST_LOG: "info", ZIREN_SERVER_PORT: "30000"
  }
}' > $RUN/gpu-server.json

# Where fleetctl reaches the scheduler, with an administrator's token.
fleetctl app add metis-e2e-gpu-server --spec $RUN/gpu-server.json --namespace <namespace>
fleetctl app enable metis-e2e-gpu-server   # takes a free GPU and starts it
fleetctl app metis-e2e-gpu-server          # state running, and the node it is on
```

`app add` is needed once: a disabled application keeps its settings, and
`app enable` starts it again. The fleet chooses the node, and the port is on
that node's loopback, so the prover service has to run there or reach it
through a tunnel.

Check either one before going on. Only the forwarder has `/healthz`; the
server alone answers 404, which shows that it listens:

```sh
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:50600/healthz
```

The database:

```sh
docker run -d --name prover-pg -e POSTGRES_PASSWORD=prover -e POSTGRES_DB=prover \
  -p 127.0.0.1:55439:5432 postgres:16
```

### 7. Set the program keys

The service logs the keys of the four programs when it starts, and stops
because the settlement holds others. The upgrade owner then sets them, with
the development verifier still in place:

```sh
prover() {
  DATABASE_URL=postgres://postgres:prover@127.0.0.1:55439/prover \
  L1_RPC=$ETH_RPC_URL METIS_RPC=http://127.0.0.1:24745 \
  SETTLEMENT_ADDRESS=$SETTLEMENT L1_START_BLOCK=$(jq -r .fromBlock $W/route.json) \
  L1_BLOCK_TAG=finalized PROVER_PRIVATE_KEY=$KEY \
  PROVER_BACKEND=cuda CUDA_RUN_DOCKER=0 CUDA_ENDPOINT=http://127.0.0.1:50600/twirp/ \
  AGGREGATION_PROOF_MODE=shrink SHRINK_EXPORT_DIR=$RUN/shrink \
  MIN_SETTLEMENT_BATCHES=1 LOOP_INTERVAL=10 RUST_LOG=info NO_COLOR=1 \
  $OPS/target/release/prover
}
# A call on the settlement by its upgrade owner; the implementation stays.
owner_call() {
  local admin=0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103
  local implementation=0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc
  slot() { cast parse-bytes32-address $(cast storage $SETTLEMENT $1); }
  cast send --private-key $KEY $(slot $admin) "upgradeAndCall(address,address,bytes)" \
    $SETTLEMENT $(slot $implementation) $1
}
key() { grep "programs set up" $RUN/keys.log | grep -o "$1=0x[0-9a-f]*" | cut -d= -f2; }

cd $OPS                      # the guests are found from here
prover > $RUN/keys.log 2>&1  # ends with "rollup config hash ... differs"
owner_call $(cast calldata \
  "setProofConfig((address,bytes32,bytes32,bytes32,bytes32,bytes32))" \
  "($(cast call $SETTLEMENT 'rangeVerifier()(address)'),$(key aggregation_vkey),$(key range_vkey),$(key da_vkey),$(key signature_vkey),$(key rollup_config_hash))")
```

### 8. Start the prover and register a checkpoint

```sh
prover > $RUN/prover.log 2>&1 &

# Register the finalized slot as a history checkpoint.
register() (
  cd $METIS
  node tools/genesis/register-checkpoint.mjs $W settlement-gloas \
    $(curl -s $L1_BEACON_RPC/eth/v1/beacon/headers/finalized | jq -r .data.header.message.slot)
)
register
```

The checkpoint must not be older than the Batch's publications. Run
`register` again when the log says `waiting for a later one` or `proof input
unavailable`. The service proves DA, range, signature and aggregation, and
leaves the shrink proof in `$RUN/shrink`. It then logs `no shrink verifier
answers there` until step 9 is done.

### 9. Build and deploy the shrink verifier

One verifier serves every program of a Ziren version, so a build made before
from another proof of the same version can be deployed instead:

```sh
cd $OPS && V=contracts/ziren-shrink-verifier
target/release/examples/export_fixture replay $RUN/shrink $RUN/proof --derived
python3 $V/compile-machine.py $RUN/proof/machine $RUN/proof/compiled
cp $RUN/proof/statement.json $RUN/proof/compiled/
python3 scripts/build-native.py --fixtures $RUN/proof --out $RUN/build --solc $SOLC
```

It is 37 kernels, the WHIR and closing modules, and the entry, whose
constructor takes the addresses of the others:

```sh
create() {
  cast send --private-key $KEY --gas-limit 50000000 --json --create "$1" |
    jq -er 'select(.status == "0x1").contractAddress'
}
code() { jq -r '.bytecode.object | ltrimstr("0x")' $RUN/build/$1-artifact.json; }

kernels=()
for bytecode in $(jq -r '.kernels[].bytecode | ltrimstr("0x")' $RUN/build/native.json); do
  kernels+=($(create 0x$bytecode))
done
whir=$(create 0x$(code whir))
closing=$(create 0x$(code closing))
args=$(cast abi-encode "f(address[],address,address)" \
  "[$(IFS=,; echo "${kernels[*]}")]" $whir $closing)
VERIFIER=$(create 0x$(code entry)${args#0x})

# The two must be equal.
cast call $VERIFIER 'verifierProgramHash()(bytes32)'
jq -r .source_program_hash $RUN/build/native.json

owner_call $(cast calldata "setProgramKeys(address,bytes32,bytes32,bytes32,bytes32)" \
  $VERIFIER $(key aggregation_vkey) $(key range_vkey) $(key da_vkey) $(key signature_vkey))
```

### 10. Check the settlement

The running service finds the verifier on its next pass and sends `prepare`,
then `acceptRange`:

```sh
grep -E "prepare sent|acceptRange sent|settled id" $RUN/prover.log
cast call $SETTLEMENT 'latestAcceptedHeight()(uint64)'   # 2
```

### 11. Stop

```sh
kill $(jobs -p)              # the service and the Metis node
docker rm -f zkm-gpu-server  # or: fleetctl app disable metis-e2e-gpu-server
docker rm -f prover-pg
cd $METIS && docker compose -f tools/l1/compose.yaml --profile da down -v
```

## The settlement since

The settlement contract has changed since these runs. The record keeps what
was run; where it names something below, read it as of that day:

| In the record | Now |
| --- | --- |
| Named proof configurations, approved in turn, the previous one accepted in an overlap until it retires (`approveProofConfig`, `retireProofConfig`, `currentProofConfig`, `previousProofConfig`, `PROOF_CONFIG_NAME`) | One proof configuration without a name. `setProgramKeys` or `setProofConfig` replaces it at once and `withdrawProofConfig` clears it. There is no overlap: a proof under the replaced one is rejected |
| `acceptRange(configName, claim, proof)` | `acceptRange(claim, proof)` |
| A claim that names the Batches by one commitment | A claim that lists the Batch IDs, at most 64 over at most 1,024 heights. The contract commits to the list |
| `rangeVerifier` as an immutable of the implementation, so the real verifier needed a new implementation (step 4) | The verifier is a value of the proof configuration. A new verifier is set with the program keys and the implementation stays |
| A proof configuration of five values | Six: the verifier and those five |

[Settlement](settlement.md#proof-configuration) and
[Upgrades](upgrade.md) describe the contract as it is.
[The shrink mode of the service](#the-shrink-mode-of-the-service) ran
against it with real proofs, and settled one Batch; for what no run did, see
[Not covered](#not-covered).

## Result

Three settlements on one devnet, each through
`L1Settlement.acceptRange(configName, claim, proof)`. Three proof
configurations were approved in turn, all with the same five values and the
same implementation:

| | Settlement A | Settlement B | Settlement C |
| --- | --- | --- | --- |
| Batches | 1 (heights 1..=2) | 1 (height 3) | 2 (heights 4 and 5) |
| Proof configuration | 1, the current one | 2, the previous one, in its overlap | 3, the current one |
| Transaction status | Success | Success | Success |
| Gas used | 1,290,897 | 1,207,019 | 1,206,146 |
| Calldata | 804 bytes | 804 bytes | 804 bytes |
| `latestAcceptedHeight` after | 2 | 3 | 5 |

The calldata does not depend on the number of Batches: selector 4,
configuration name 32, claim 416, offset and length of the proof 64, Groth16
proof 260, padded to 288. The signed transaction (type 2) is 912 bytes.
Settlements B and C start their range proofs from the accepted height
(`metis_getReplayParent`).

That is the claim of the settlement then, which named the Batches by one
commitment. The claim now lists the Batch IDs, so the calldata grows by 32
bytes a Batch. No Groth16 settlement has been sent with that claim; the
shrink run of 2026-12-23 sent one.

The gas is that of the devnet's fork, which is past Osaka; see
[Gas under Osaka](#gas-under-osaka).

What was checked, in the order of the run:

| Case | Outcome |
| --- | --- |
| The node has no signed record of height 2 (`metis_getReplayInput` answered through a proxy that removes it), `MAX_ATTEMPTS=2` | The signature request fails twice with `the Metis node has no signed record of height 2 (it recovered the height without signatures), so the signatures of the Batch cannot be proven from this node`, then `request failed too often; not retrying`. Nothing is sent; `latestAcceptedHeight` stays 0 |
| Settlement A's call with one byte of the proof changed | Reverts with `InvalidRange` |
| Configuration 2 approved, configuration 1 to retire an hour later | Implementation and `settlementProfile()` unchanged |
| The service started under configuration 1 after that hour | Stops at start: `the settlement accepts no proof configuration named …: it was never approved, or has retired` |
| Configuration 3 approved, configuration 2 to retire two hours later; the service under configuration 2 | Warns `the proof configuration is being replaced: the settlement rejects proofs under it from this L1 timestamp`, and settles B |
| `retireProofConfig(configuration 2, now)`; the service started under it | Stops at start with the message above |
| Settlement C's call under configuration 2, under configuration 1, and under a name never approved | Each reverts with `InvalidRange` |
| The Accepted records of A, B and C given to Metis's `tools/da/accepted-evidence.mjs` (`accepted-demand`) with the route file of step 4 | `L1AcceptedFinalityVerifier.isAcceptedFinalized` goes from false to true for each |

The three calls of the last but one row, and the changed proof, are the
settlement's own calldata sent again as `eth_call` at the block before it,
from the prover's address, with the name or one proof byte replaced. The
unchanged calldata succeeds there.

Proving on one RTX 5090. Times are measured by the service, cycles are the
GPU server's. Its log does not name the request, so each cycle count was
matched to a proof by the order the service finished them, one at a time:

| Proof | Kind | Cycles | Time |
| --- | --- | --- | --- |
| DA, 1..=2 | compressed | 6,421,656 | 8 s |
| Signature, 1..=2 | compressed | 42,422,242 | 8 s |
| Range, 1..=2 | compressed | 74,154,941 | 10 s |
| Aggregation, A | Groth16 | 3,481,763 | 136 s |
| DA, 3, 4, 5 | compressed | 266,988,642, 6,029,359, 50,380,933 | 18 s, 6 s, 8 s |
| Signature, 3, 4, 5 | compressed | 35,794,866, 17,054,793, 48,724,533 | 6 s, 6 s, 8 s |
| Range, 3, 4, 5 | compressed | 522,427,783, 41,247,064, 150,127,616 | 30 s, 8 s, 16 s |
| Aggregation, B | Groth16 | 60,320,498 | 128 s |
| Aggregation, C | Groth16 | 63,786,652 | 80 s |

These Batches are small, one blob each; for a Batch filled to capacity see
[A full Batch](#a-full-batch). The aggregations of B and C took about twenty
times the cycles of A, with no longer proving time. They were made when the L1
chain was about 4,700 blocks long, against a few hundred for the others;
whether that is the cause was not looked into.

What differed from the plan:

- **The overlap ran out.** Settlement B was meant to be made under
  configuration 1 in its overlap. The service was stopped and started again
  within two minutes, the second one stopped with `another prover holds the
  lock for this settlement contract` (a stopped service leaves its lock for
  120 seconds), and the hour passed before this was noticed. Configuration 3
  was approved instead, which made configuration 2 the previous one.
- **Failures counted across a restart were not checked.** The restart meant
  to show it met the same lock.
- **The evidence tool needs the record's height.** Its demand file takes
  `height` next to `acceptedID`, `settlement`, `instance`, `network` and
  `blockNumber`.

## Setup

| Part | What ran |
| --- | --- |
| L1 | geth v1.17.11 and Prysm (`develop-minimal-6272efe`), two nodes each, minimal preset, 2 s slots, Gloas at slot 128 |
| Metis | Contracts and node of the settlement branch as it was that day; a standalone node serving the replay RPC, with the signed records |
| Prover service | `prover`, release build, `PROVER_BACKEND=spool`, `AGGREGATION_PROOF_MODE=groth16`, `L1_BLOCK_TAG=finalized` |
| Proofs | Ziren SDK v2.1.0 (`f3e69bb2`), `spool-prove --backend cuda --watch`, in a container of `ghcr.io/projectzkm/ziren-gpu:6e9bdda-6dfbec03` with one RTX 5090 and 10 CPUs |
| Verifier | `ZKMVerifierGroth16` of zkm-contracts v2.1.0, `VERIFIER_HASH` `0x54ee6d74…958f` |
| Database | Postgres 16 |

The service used the [spool backend](prover.md#run), so it ran on the host, where it reaches the nodes
and the database, and wrote each proof request to a directory shared with
the job ([Run](prover.md#run), `spool`).

## Steps

The steps of the run of 2026-12-10, with the contract of that day
([The settlement since](#the-settlement-since)).

1. **Devnet and first Batch.** Start the L1 devnet, deploy the Metis L1
   contracts in the development configuration, produce Metis heights 1..=5
   and publish the Batch of heights 1..=2.
2. **Metis node.** Replay the same history into a standalone node and serve
   `eth,net,web3,metis` over HTTP for the prover (`METIS_RPC`).
3. **Keys.** Start the service once with the name the configuration will
   get. It sets the four programs up, logs the five values, and stops
   because the settlement accepts no configuration of that name yet.
4. **Real verifier and first configuration.** The development deployment
   verifies with a fixture, and `rangeVerifier` is an immutable of the
   implementation. So, from the upgrade owner:
   - deploy `ZKMVerifierGroth16` (solc 0.8.20);
   - deploy a new `L1Settlement` implementation with the constructor
     arguments of the current one and the new verifier;
   - `ProxyAdmin.upgradeAndCall(proxy, implementation,
     approveProofConfig(name1, (aggregation key, range, DA and signature
     key commitments, rollup configuration hash), previousRetiresAt))`.

   After it `rangeVerifier()` is the new verifier, `currentProofConfig()` is
   `name1`, `previousProofConfig()` is the genesis one, and
   `settlementProfile()` and `settlementInstance()` are unchanged.

   Now the second and third of these are one call with the implementation
   in place: `upgradeAndCall(proxy, implementation, setProgramKeys(verifier,
   the four keys))`, which Metis's `SetProofConfig.s.sol` builds when
   `METIS_RANGE_VERIFIER` names the verifier ([Upgrades](upgrade.md)).
5. **Checkpoint.** Register a history checkpoint not older than the Batch's
   publications.
6. **GPU job.** In the job's container, start `zkm-gpu-server`, wait for its
   port, and run `spool-prove --backend cuda --watch <spool>` with
   `CUDA_RUN_DOCKER=0` and `CUDA_ENDPOINT=http://localhost:30000/twirp/`.
   The job mounts the spool directory and `~/.zkm/circuits`.
7. **Settlement A.** Start the service with `PROOF_CONFIG_NAME=name1` and
   `MIN_SETTLEMENT_BATCHES=1`. It proves DA, signature and range,
   aggregates, and sends `acceptRange`.
8. **Next configuration.** Stop the service and call
   `ProxyAdmin.upgradeAndCall(proxy, implementation,
   approveProofConfig(name2, the same five values, previousRetiresAt))` with
   the **same** implementation address. After it the implementation slot and
   `settlementProfile()` are unchanged, `currentProofConfig()` is `name2`,
   and `previousProofConfig()` is `name1` with that retirement time. The
   third configuration was approved the same way.
9. **Settlement B.** Publish the Batch of height 3 and start the service
   under the previous configuration. It warns that the configuration is
   being replaced, proves, and settles.
10. **Retirement and settlement C.**
    `upgradeAndCall(proxy, implementation, retireProofConfig(name, now))`
    for the previous configuration, publish the Batches of heights 4 and 5,
    and start the service under the current configuration with
    `MIN_SETTLEMENT_BATCHES=2`. It waits for a checkpoint not older than the
    last publication, aggregates the two and sends one `acceptRange`.
11. **Finality.** Register a checkpoint past each settlement and run
    `node tools/da/accepted-evidence.mjs <work> accepted-demand <acceptedID>`
    in the Metis tree for each Accepted record.

## A full Batch

An earlier devnet of the same day held one Batch filled to capacity: heights
1..=39, 133 blobs, published in full. The four programs were the same. The
settlement of that devnet took its program values from a separate contract
in front of the verifier and no configuration name, which changes the
`acceptRange` call but no proof. The service split the Batch into one DA
proof, one signature proof and four range proofs, the last three resuming
inside the Batch (`RANGE_PROOF_HEIGHTS=10`), and settled it:

| Proof | Kind | Cycles | Time |
| --- | --- | --- | --- |
| DA, heights 1..=39, 133 blobs | compressed | 568,964,207 | 108 s, the first proof after the GPU server started |
| Signature, 1..=39 | compressed | 1,370,926,321 | 70 s |
| Range, 1..=10 | compressed | 396,470,171 | 32 s |
| Range, 11..=20, resumed after 10 | compressed | 399,195,501 | 32 s |
| Range, 21..=30, resumed after 20 | compressed | 1,172,214,893 | 90 s |
| Range, 31..=39, resumed after 30 | compressed | 1,020,685,555 | 80 s |
| Aggregation of 1 Batch in 4 ranges | Groth16 | 11,044,318 | 138 s |

`acceptRange` succeeded with 1,284,461 gas and 772 bytes of calldata, without
the configuration name, and `latestAcceptedHeight` moved to 39. The cycle
counts were matched to the proofs as in [Result](#result); the times agree
with that order.

- **The signature proof is the largest.** It is one proof for the Batch and
  cannot be split across cards: the aggregation takes one signature proof per
  Batch.
- **The DA proof costs more than the earlier program's.** That one took 142
  to 179 million cycles for a full Batch, proven alone on 2026-12-09. Where
  the difference comes from was not looked into.
- **Device memory.** The highest memory in use the GPU server logged was
  about 24 GB of the card's 32 GB. It logged `CUDA Error out of memory`
  twice, in one second, each followed by a 4608 MiB block served as two of
  2304 MiB; every proof completed.
- **Checkpoints.** The aggregation's input was unavailable three times: the
  devnet's geth no longer served `eth_getProof` at the checkpoint's block.
  A later checkpoint was registered each time, and the fourth was used.

## What the run needed

- **A bucket made by hand.** Metis's archive fixture creates the DA archive
  bucket with `curl --aws-sigv4`. curl 7.81 does not send the
  `x-amz-content-sha256` header the archive server requires, so the fixture
  timed out; the bucket was made with the AWS CLI and
  `METIS_DA_ARCHIVE_CONFIG` set.
- **Port of the GPU server.** In this image `zkm-gpu-server` listens on
  30000, not on the 3000 the SDK assumes without `CUDA_ENDPOINT`.
- **L1 state at the checkpoint.** The service reads the Batch's publications
  with `eth_getProof` at the checkpoint's execution block. The devnet's geth
  serves state for about the last 128 blocks, here about four minutes. A
  checkpoint older than that makes the aggregation's input unavailable; the
  service keeps asking and goes on when a later checkpoint is registered.
  [L1 node requirements](prover.md#l1-node-requirements) says what
  production needs.

## Not covered

By the run of 2026-12-10:

- The bridges after a configuration is approved; of
  `L1AcceptedFinalityVerifier` only the authentication of Accepted records.
- A proof under a configuration that is still in its overlap when the next
  one is approved. Metis's contract tests cover the configurations.
- The count of a request's failures kept across a restart of the service.

By any run:

- A full Batch settled through the current `acceptRange`.
- Several Batches of several ranges each in one settlement.
- A PLONK aggregation proof.
- A multisig or timelock as upgrade owner with the real verifier.
- reth as the L1 execution node.
- The proving network backend.
- A Groth16 settlement with the claim that lists the Batch IDs.
- The one proof configuration: a settlement that is accepted after
  `setProgramKeys`, a rejected proof under the replaced configuration, and
  `withdrawProofConfig`. Metis's contract tests and this repository's
  `settlement_on_anvil` cover them without real proofs.

## Gas under Osaka

Measured on 2026-12-09, with three programs (no signature program) and
signed records in the Blobs, on the settlement of a full Batch made then.
It was not measured again.

The devnet's execution chain is past Osaka: its blocks carry a block access
list (`blockAccessListHash`). The gas figures of this record are that fork's
and are not what the same transactions cost under Osaka's schedule.

The full Batch's settlement was sent again on a local Osaka node (Anvil,
with the 16,777,216-gas transaction cap) holding the settlement's state of
the block before it: the same claim and Groth16 proof, with a
`ZKMVerifierGateway` as `rangeVerifier` routing to the same
`ZKMVerifierGroth16`. It used **507,750 gas**, against 1,288,193 on the
devnet. The contract built the same 960 bytes of public values as the proof
commits.

## The shrink mode of the service

A run of 2026-12-18 proved one Batch (heights 1..=2) on a devnet with the
service in `AGGREGATION_PROOF_MODE=shrink` and simulated its settlement;
the transaction was not sent. [A run of 2026-12-23](#settled-in-two-transactions)
sent it. Both are against the settlement as it is now: one proof
configuration that holds the verifier, `acceptRange(claim, proof)`, and a
claim that lists the Batch IDs.

- The L1 was geth, on a fork past Osaka.
- Ziren was `8744c02d` with the query indices of the verification handed
  out, and the GPU server was built from the GPU prover's `48bf9117`.
- The shrink verifier was not built for this run. It is one for the Ziren
  version, built beforehand from another aggregation proof, and it took this
  one. `setProgramKeys` put it into the proof configuration with the four
  program keys, and the implementation stayed.
- The service of this run submitted the depth-first packet: the raw packet
  with one Merkle multiproof for each queried oracle in place of a path for
  each query. It now sends the same proof in two packets.

| Proof | Kind | Time |
| --- | --- | --- |
| DA | compressed | 360 s on 48 CPU threads, before the GPU job was there |
| Signature | compressed | 8 s |
| Range, 1..=2 | compressed | 118 s, with the wait for the GPU job to start |
| Aggregation | compressed, then shrunk | 14 s |

The raw packet is 246,750 bytes (22,606 field elements and 4,884 hashes),
with derived sumchecks; the depth-first packet of the same proof is 204,126
bytes. The verifier's 37 contracts took 927,333,089 gas to deploy: that L1
prices contract creation after its last fork far above earlier ones.

| Call | Packet | Calldata | Gas used | Smallest gas limit that succeeds |
| --- | --- | --- | --- | --- |
| `verify` on the verifier alone | raw | 246,884 B | 15,815,576 | about 15,815,700 |
| `verify` on the verifier alone | depth-first | 204,260 B | 14,779,537 | about 14,903,000 |
| `acceptRange`, as the service sends it | depth-first | 204,740 B | 16,088,579 | about 16,292,700 |

The gas used is from `eth_simulateV1`; the smallest limit is searched with
`eth_call`.

`acceptRange` fits the 16,777,216 gas a transaction may use: the smallest
limit it succeeds with is 484,492 below the cap. With the raw packet it did
not: a run of 2026-12-17 needed a limit 159,123 above the cap. The limit
exceeds the gas used because every call on the way to the verification
keeps a 64th of the gas back.

**The settlement was not sent.** The signed transaction is 204,850 bytes,
and geth's transaction pool takes at most 131,072 bytes a transaction and
refuses this one before it runs (`oversized data`). The service has since
been changed to send a shrink proof in
[two transactions](prover.md#shrink-proofs), which
[the next run](#settled-in-two-transactions) sent.

The two transactions were measured with this proof on the verifier alone
(2026-12-21), on a local node past Osaka with the gas cap and a verifier
built to take them:

| Call | Packet | Calldata | Gas used |
| --- | --- | --- | --- |
| `verify`, one transaction | 204,126 B | 204,260 B | 14,773,012 |
| `prepare` | 90,654 B | 90,788 B | 12,364,158 |
| `verify` of the second packet | 121,342 B | 121,476 B | 4,857,450 |

- Both fit the pool. Together they use about 2,450,000 gas more than one
  transaction: the second runs for 793,145 gas and pays the calldata floor
  of EIP-7623.
- The second packet is refused before `prepare` and taken after it.
- The first packet has one size here. The service now shortens its long runs
  of zero fields, which makes this one 85,380 bytes and never adds more than
  2 to it. The second varies with the positions the
  queries fall on: over 200,000 random draws for this proof's shape it was
  117,406 to 124,062 bytes, and it cannot exceed 125,150.
- The second packet inside `acceptRange`, with the claim and the selector,
  was measured in [the next run](#settled-in-two-transactions).

These are the gas figures of the devnet's fork. On a local Osaka node the
same verifier's `verify` uses 15,323,050 gas with the raw packet of an
aggregation proof and 14,771,324 with the depth-first one; `acceptRange` was
not run there.

### Settled in two transactions

A run of 2026-12-23 proved one Batch (heights 1..=2) on a new devnet and
settled it: `latestAcceptedHeight` went from 0 to 2. The service sent both
transactions itself.

| Transaction | Packet | Calldata | Gas used |
| --- | --- | --- | --- |
| `prepare` on the shrink verifier | 85,380 B, mode 7 (zero runs) | 85,540 B | 12,437,677 |
| `acceptRange` on the settlement | 120,286 B, mode 6 | 120,900 B | 7,752,600 |

Both are under the 16,777,216 gas and the pool's 131,072 bytes. The gas is
that of the devnet's fork, past Osaka, and not what a mainnet transaction
costs.

- The service ran with `PROVER_BACKEND=cuda`, against `zkm-gpu-server` of
  `ghcr.io/projectzkm/ziren-gpu:28a4b3e-ee571871` with one RTX 5090 and 16
  CPUs. Ziren was `82f394b1`.
- The verifier was built from the shrink proof of another program, a small
  Fibonacci guest, made on the same GPU server. `setProgramKeys` put it into
  the proof configuration with the four program keys. Its 37 contracts took
  927,333,089 gas to deploy.

| Proof | Kind | Time |
| --- | --- | --- |
| DA | compressed | 5 s |
| Range, 1..=2 | compressed | 10 s |
| Signature | compressed | 5 s |
| Aggregation | shrink | 15 s, the second attempt |

- **The first aggregation attempt failed.** The GPU server's process for the
  shrink had ended with SIGTERM before the request reached it (`Broken
  pipe`). The service asked again and the server started a new one. Why it
  ended was not established; it was not out of memory.
- **A build plan is of one Ziren version.** `build-native.py --plan` refused
  the plan of the verifier for the earlier version, so the boundaries were
  computed again.

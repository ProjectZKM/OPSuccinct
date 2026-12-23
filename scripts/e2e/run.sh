#!/usr/bin/env bash
# Settle one Batch with a shrink proof on a local L1: docs/e2e.md, "Commands".
#
#   scripts/e2e/run.sh all              every stage in order
#   scripts/e2e/run.sh STAGE...         only these: build l1 contracts batch node
#                                       gpu database keys prove verifier settle
#   scripts/e2e/run.sh stop             stop what the run started
#
# Required:
#   RUN    directory for everything the run writes, outside both repositories
#   METIS  checkout of the Metis settlement branch
#   SOLC   solc 0.8.30 (stage verifier)
# Optional:
#   GPU=docker|fleet|external   how the GPU server is started (default docker);
#                               external: it runs already, at CUDA_ENDPOINT
#   GPU_DEVICE, GPU_IMAGE, GPU_PORT, FLEET_APP, FLEET_NAMESPACE
#   CUDA_ENDPOINT               default http://127.0.0.1:$GPU_PORT/twirp/
#   DATABASE_URL                an empty database; default: a new container
#   NODE_PORT, PG_PORT          ports of the Metis node and of that container
#   PROVER_BIN, EXPORT_BIN, DA_ELF, SIGNATURE_ELF, RANGE_ELF, AGGREGATION_ELF
#                               programs built elsewhere
#   VERIFIER_BUILD              a verifier build of the same Ziren version to
#                               deploy in place of a new one
#
# For a local devnet only: the keys are public test keys.
set -euo pipefail
shopt -s inherit_errexit   # a failure inside $(...) counts too

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
OPS=$(cd "$HERE/../.." && pwd)

die() { echo "error: $*" >&2; exit 1; }
say() { echo "== $*"; }

[ $# -gt 0 ] || { sed -n '2,/^set -/{/^#/s/^# \{0,1\}//p}' "${BASH_SOURCE[0]}"; exit 2; }
: "${RUN:?set RUN to a directory outside the repositories}"
mkdir -p "$RUN/bin"
RUN=$(cd "$RUN" && pwd)
case "$RUN/" in "$OPS"/*) die "RUN must be outside $OPS" ;; esac

if [ -n "${METIS:-}" ]; then METIS=$(cd "$METIS" && pwd); fi
case "$RUN/" in "${METIS:-/nonexistent}"/*) die "RUN must be outside $METIS" ;; esac

GPU=${GPU:-docker}
GPU_DEVICE=${GPU_DEVICE:-0}
GPU_IMAGE=${GPU_IMAGE:-ghcr.io/projectzkm/ziren-gpu:28a4b3e-ee571871}
GPU_PORT=${GPU_PORT:-50600}
FLEET_APP=${FLEET_APP:-metis-e2e-gpu-server}
NODE_PORT=${NODE_PORT:-24745}
PG_PORT=${PG_PORT:-55439}
export CUDA_ENDPOINT=${CUDA_ENDPOINT:-http://127.0.0.1:$GPU_PORT/twirp/}
PROVER_BIN=${PROVER_BIN:-$OPS/target/release/prover}
EXPORT_BIN=${EXPORT_BIN:-$OPS/target/release/examples/export_fixture}
NODE_BIN=$RUN/bin/metis-node
BATCH_END=2   # the Batch is of heights 1..=2
# Named after RUN, so that two runs do not share or stop each other's containers.
RUN_ID=$(basename "$RUN" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9\n' '-')
GPU_CONTAINER=zkm-gpu-server-$RUN_ID
PG_CONTAINER=prover-pg-$RUN_ID

# ERC-1967 slots of the settlement's proxy.
ADMIN_SLOT=0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103
IMPLEMENTATION_SLOT=0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc

metis() { [ -n "${METIS:-}" ] || die "set METIS to a checkout of Metis"; cd "$METIS"; }

# wait_for SECONDS WHAT COMMAND...: until the command succeeds.
wait_for() {
  local deadline=$((SECONDS + $1)) what=$2
  shift 2
  until "$@"; do
    [ "$SECONDS" -lt "$deadline" ] || die "timed out waiting for $what"
    sleep 2
  done
}

# The devnet of this run. `work` is relative to METIS: the Metis tools expect it.
devnet() {
  [ -s "$RUN/work" ] || die "no devnet: run stage l1"
  metis
  work=$(cat "$RUN/work")
  W=$PWD/$work
  export METIS_L1_SOURCES=$W/sources.json
  COMPOSE_PROJECT_NAME=metis-$(basename "$work" | tr '[:upper:].' '[:lower:]-')
  export COMPOSE_PROJECT_NAME
}

settlement() {
  devnet
  [ -s "$W/route.json" ] || die "no contracts: run stage contracts"
  ETH_RPC_URL=$(jq -er .el0 "$W/sources.json")
  export ETH_RPC_URL
  L1_BEACON_RPC=$(jq -er .bn0 "$W/sources.json")
  SETTLEMENT=$(jq -er .address "$W/route.json")
  # The upgrade owner of this deployment, also an authorized prover.
  KEY=$(cast wallet private-key \
    "test test test test test test test test test test test junk" 1)
}

slot() { cast parse-bytes32-address "$(cast storage "$SETTLEMENT" "$1")"; }

# A call on the settlement by its upgrade owner; the implementation stays.
owner_call() {
  local admin implementation
  admin=$(slot $ADMIN_SLOT)
  implementation=$(slot $IMPLEMENTATION_SLOT)
  cast send --private-key "$KEY" --json "$admin" "upgradeAndCall(address,address,bytes)" \
    "$SETTLEMENT" "$implementation" "$1" | jq -e '.status == "0x1"' > /dev/null ||
    die "the owner's call reverted"
}

# A value of the service's "programs set up" line.
key() { grep -a "programs set up" "$RUN/keys.log" | tail -1 | grep -o "$1=0x[0-9a-f]*" | cut -d= -f2; }

# Becomes the prover service, so call it in a subshell or in the background. It
# runs from the repository, where it finds the guests.
service() {
  cd "$OPS"
  exec env \
    DATABASE_URL="${DATABASE_URL:-postgres://postgres:prover@127.0.0.1:$PG_PORT/prover}" \
    L1_RPC="$ETH_RPC_URL" L1_BEACON_RPC="$L1_BEACON_RPC" \
    METIS_RPC="http://127.0.0.1:$NODE_PORT" \
    SETTLEMENT_ADDRESS="$SETTLEMENT" L1_START_BLOCK="$(jq -er .fromBlock "$W/route.json")" \
    L1_BLOCK_TAG=finalized PROVER_PRIVATE_KEY="$KEY" \
    PROVER_BACKEND=cuda CUDA_RUN_DOCKER=0 \
    AGGREGATION_PROOF_MODE=shrink SHRINK_EXPORT_DIR="$RUN/shrink" \
    MIN_SETTLEMENT_BATCHES=1 LOOP_INTERVAL=10 RUST_LOG=info NO_COLOR=1 \
    nohup "$PROVER_BIN" "$@"
}

# The process a stage left behind is still this run's: its pid may be reused.
alive() {
  [ -s "$RUN/$1.pid" ] && [ "$(readlink "/proc/$(cat "$RUN/$1.pid")/exe" 2> /dev/null)" = "$(realpath "$2")" ]
}

# The server answers 404 to a GET, the forwarder of the fleet 200.
gpu_answers() {
  local status
  status=$(curl -s -m 5 -o /dev/null -w '%{http_code}' "${CUDA_ENDPOINT%/twirp/}/healthz") || return 1
  [ "$status" = 200 ] || [ "$status" = 404 ]
}

accepted() { cast call "$SETTLEMENT" 'latestAcceptedHeight()(uint64)' | cut -d' ' -f1; }

stage_build() {
  cd "$OPS"
  for guest in da signature range aggregation; do guest/build.sh $guest; done
  cargo build --release -p metis-prover --bin prover
  cargo build --release -p ziren-shrink-export --features machine --example export_fixture
}

stage_l1() {
  [ ! -e "$RUN/work" ] || die "$RUN has a devnet already: use another RUN"
  metis
  [ -d node_modules ] || make bootstrap-js
  [ -d contracts/dependencies ] || make bootstrap-contracts
  (cd contracts && forge build)
  go build -o "$NODE_BIN" ./cmd/metis-node
  GOBIN=$RUN/bin go install github.com/islishude/eth-genesis-generator/cmd/ethgen@v0.0.3

  mkdir -p build
  mktemp -d build/settlement.XXXXXX > "$RUN/work"
  devnet
  "$RUN/bin/ethgen" init --preset-base minimal --out "$work" --chain-id 754157 \
    --validator-count 64 --fork fulu --fork-epoch gloas=16 \
    --execution-contracts system,utils --consensus-param SLOT_DURATION_MS=2000 \
    --prefund 0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266=100000000000000000000
  "$RUN/bin/ethgen" generate --config "$work/genesis.yaml" --out "$work/network"
  (umask 077; openssl rand -hex 32 > "$work/jwt")
  METIS_REFERENCE_STATE_SCHEME=hash METIS_REFERENCE_GCMODE=archive \
    METIS_L1_DATA=$work bash tools/l1/up.sh
  bash tools/l1/capture.sh "$work"
}

stage_contracts() {
  devnet
  node tools/da/deploy-local.mjs "$work"
}

stage_batch() {
  settlement
  mkdir "$work/history"
  METIS_GENESIS_SOURCE_DIR=$W/source METIS_MIXED_HISTORY=$W/history \
    go test -count=1 -run '^TestMixedHistory$' ./node
  "$NODE_BIN" replay signed --network "$work/source" --datadir "$work/producer" \
    --records "$work/history" --through 5 > "$work/head.json"

  export AWS_ACCESS_KEY_ID=metis-da AWS_SECRET_ACCESS_KEY=metis-da-development
  export AWS_DEFAULT_REGION=us-east-1 AWS_EC2_METADATA_DISABLED=true
  local compose=(docker compose -f tools/l1/compose.yaml --profile da) endpoint
  "${compose[@]}" up -d --no-deps da-archive
  endpoint=http://$("${compose[@]}" port da-archive 9000)
  wait_for 60 "the DA archive" aws --endpoint-url "$endpoint" s3 mb s3://replay-da
  export METIS_DA_ARCHIVE_CONFIG=$W/da-archive.json
  jq -n --arg endpoint "$endpoint" \
    '[{Bucket:"replay-da",Region:"us-east-1",Endpoint:$endpoint}]' > "$METIS_DA_ARCHIVE_CONFIG"
  bash tools/da/prepare-range.sh "$work" first $BATCH_END
}

node_answers() {
  curl -s -m 5 -X POST -H 'content-type: application/json' \
    --data '{"jsonrpc":"2.0","id":1,"method":"metis_getReplayConfig","params":[]}' \
    "http://127.0.0.1:$NODE_PORT" | grep -q result
}

stage_node() {
  devnet
  ! node_answers || die "port $NODE_PORT is taken: set NODE_PORT"
  # shellcheck source=/dev/null
  source tools/devnet/standalone.sh
  prepare_standalone_node "$NODE_BIN" "$RUN/node" "$W/source" archive
  "$NODE_BIN" replay signed --datadir "$RUN/node" --network "$W/source" \
    --records "$W/history" --resume --through 5
  nohup "$NODE_BIN" run --datadir "$RUN/node" --network "$W/source" \
    --history.mode archive --http --http.port "$NODE_PORT" \
    --http.api eth,net,web3,metis > "$RUN/node.log" 2>&1 < /dev/null &
  echo $! > "$RUN/node.pid"
  wait_for 60 "the Metis node (see $RUN/node.log)" node_answers
}

fleet_state() { fleetctl app "$FLEET_APP" --json | jq -r .state; }
fleet_running() { [ "$(fleet_state)" = running ]; }

gpu_fleet() {
  if ! fleetctl app "$FLEET_APP" --json > /dev/null 2>&1; then
    : "${FLEET_NAMESPACE:?set FLEET_NAMESPACE to add the application}"
    # The fleet needs a health path that answers 200, and the server has none:
    # gpu-front.pl answers it and passes the rest on.
    jq -n --arg image "$GPU_IMAGE" --argjson port "$GPU_PORT" \
      --arg front "$(base64 -w0 "$HERE/gpu-front.pl")" '{
        kind: "app", image: $image, replicas: 1, gpus: 1, cpus: 16,
        shm_gb: 32, memory_gb: 64, memory_limit_gb: 80,
        runtime: {executor: "shim", driver: "docker"},
        port_base: $port, container_port: 8080, health_path: "/healthz",
        ready_timeout_s: 600, stop_timeout_s: 60, entrypoint: "bash",
        command: ["-c", "echo \($front) | base64 -d > /tmp/front.pl; zkm-gpu-server & perl /tmp/front.pl 8080 30000 & wait -n; exit 1"],
        env: {
          CUDA_VISIBLE_DEVICES: "{gpus}", ZKM_GPU_DEVICES: "{gpus}",
          NVIDIA_DRIVER_CAPABILITIES: "compute,utility", RAYON_NUM_THREADS: "{cpu_count}",
          VERIFY_VK: "true", SHARD_SIZE: "16777216", ZIREN_PROCESS_PER_GPU: "1",
          TMPDIR: "/dev/shm", RUST_LOG: "info", ZIREN_SERVER_PORT: "30000"
        }
      }' > "$RUN/gpu-server.json"
    fleetctl app add "$FLEET_APP" --spec "$RUN/gpu-server.json" --namespace "$FLEET_NAMESPACE"
  fi
  fleetctl app enable "$FLEET_APP"
  wait_for 600 "$FLEET_APP to run" fleet_running
  say "$FLEET_APP serves 127.0.0.1:$GPU_PORT of $(fleetctl app "$FLEET_APP" --json | jq -r '[.replicas[].node] | join(", ")')"
}

stage_gpu() {
  case "$GPU" in
    docker)
      # The server has no authentication: the loopback only.
      docker run -d --name "$GPU_CONTAINER" --gpus "\"device=$GPU_DEVICE\"" --shm-size 32g \
        -e RUST_LOG=info -p "127.0.0.1:$GPU_PORT:30000" "$GPU_IMAGE" ;;
    fleet) gpu_fleet ;;
    external) ;;
    *) die "GPU is docker, fleet or external" ;;
  esac
}

stage_database() {
  [ -z "${DATABASE_URL:-}" ] || { say "using DATABASE_URL"; return; }
  docker run -d --name "$PG_CONTAINER" -e POSTGRES_PASSWORD=prover -e POSTGRES_DB=prover \
    -p "127.0.0.1:$PG_PORT:5432" postgres:16
  # Over TCP: the image's first start answers on the socket before it is ready.
  wait_for 60 "Postgres" docker exec "$PG_CONTAINER" pg_isready -q -h 127.0.0.1 -U postgres
}

stage_keys() {
  settlement
  wait_for 120 "the GPU server at $CUDA_ENDPOINT" gpu_answers
  # The service logs its keys and stops: the settlement holds others.
  (service) > "$RUN/keys.log" 2>&1 < /dev/null || true
  [ -n "$(key rollup_config_hash || true)" ] || die "the service set no programs up: see $RUN/keys.log"
  owner_call "$(cast calldata \
    "setProofConfig((address,bytes32,bytes32,bytes32,bytes32,bytes32))" \
    "($(cast call "$SETTLEMENT" 'rangeVerifier()(address)'),$(key aggregation_vkey),$(key range_vkey),$(key da_vkey),$(key signature_vkey),$(key rollup_config_hash))")"
}

# Registers the finalized slot as a history checkpoint.
register() (
  metis
  node tools/genesis/register-checkpoint.mjs "$W" settlement-gloas \
    "$(curl -sf "$L1_BEACON_RPC/eth/v1/beacon/headers/finalized" | jq -er .data.header.message.slot)" \
    >> "$RUN/register.log" 2>&1
)

start_service() {
  ! alive prover "$PROVER_BIN" || return 0
  service >> "$RUN/prover.log" 2>&1 < /dev/null &
  echo $! > "$RUN/prover.pid"
  # Until then the process is still this shell.
  wait_for 10 "the service to start (see $RUN/prover.log)" alive prover "$PROVER_BIN"
}

stage_prove() {
  settlement
  wait_for 120 "the GPU server at $CUDA_ENDPOINT" gpu_answers
  register || say "no checkpoint registered yet: see $RUN/register.log"
  start_service
  # The checkpoint must not be older than the Batch's publications, and the L1
  # serves its state for a limited time: register a later one when asked.
  local asked=0 count deadline=$((SECONDS + 3600))
  until [ -f "$RUN/shrink/public_values.bin" ]; do
    alive prover "$PROVER_BIN" || die "the service stopped: see $RUN/prover.log"
    [ "$SECONDS" -lt "$deadline" ] || die "no shrink proof in an hour: see $RUN/prover.log"
    count=$(grep -a -c "proof input unavailable\|waiting for a later one" "$RUN/prover.log" || true)
    if [ "$count" -gt "$asked" ]; then register || true; asked=$count; fi
    sleep 5
  done
}

create() {
  cast send --private-key "$KEY" --gas-limit 50000000 --json --create "$1" < /dev/null |
    jq -er 'select(.status == "0x1").contractAddress' || die "a contract creation failed"
}

# deploy_verifier BUILD: prints the address of the entry.
deploy_verifier() {
  local build=$1 bytecode kernel whir closing args kernels=()
  code() { jq -er '.bytecode.object | ltrimstr("0x")' "$build/$1-artifact.json"; }
  for bytecode in $(jq -er '.kernels[].bytecode | ltrimstr("0x")' "$build/native.json"); do
    kernel=$(create "0x$bytecode")
    kernels+=("$kernel")
  done
  whir=$(create "0x$(code whir)")
  closing=$(create "0x$(code closing)")
  args=$(cast abi-encode "f(address[],address,address)" \
    "[$(IFS=,; echo "${kernels[*]}")]" "$whir" "$closing")
  create "0x$(code entry)${args#0x}"
}

stage_verifier() {
  settlement
  cd "$OPS"
  local native=contracts/ziren-shrink-verifier build=${VERIFIER_BUILD:-$RUN/build} program verifier
  export PYTHONDONTWRITEBYTECODE=1
  "$EXPORT_BIN" replay "$RUN/shrink" "$RUN/proof" --derived
  python3 $native/compile-machine.py "$RUN/proof/machine" "$RUN/proof/compiled" > /dev/null
  cp "$RUN/proof/statement.json" "$RUN/proof/compiled/"
  if [ -z "${VERIFIER_BUILD:-}" ]; then
    : "${SOLC:?set SOLC to solc 0.8.30}"
    say "building the verifier: about 15 minutes, log in $RUN/verifier.log"
    python3 scripts/build-native.py --fixtures "$RUN/proof" --out "$build" --solc "$SOLC" \
      > "$RUN/verifier.log" 2>&1 || die "the build failed: see $RUN/verifier.log"
  fi
  program=$(PYTHONPATH=$native/native python3 -c \
    'import sys; from reference import kh; print("0x" + kh(open(sys.argv[1], "rb").read()).hex())' \
    "$RUN/proof/compiled/program.bin")
  [ "$program" = "$(jq -er .source_program_hash "$build/native.json")" ] ||
    die "$build is for another Ziren version than this proof"

  verifier=$(deploy_verifier "$build")
  [ "$(cast call "$verifier" 'verifierProgramHash()(bytes32)')" = "$program" ] ||
    die "the deployed verifier is for another program"
  echo "$verifier" > "$RUN/verifier"
  owner_call "$(cast calldata "setProgramKeys(address,bytes32,bytes32,bytes32,bytes32)" \
    "$verifier" "$(key aggregation_vkey)" "$(key range_vkey)" "$(key da_vkey)" "$(key signature_vkey)")"
  say "shrink verifier $verifier"
}

settled() { [ "$(accepted)" = $BATCH_END ]; }

stage_settle() {
  settlement
  [ -s "$RUN/verifier" ] || die "no verifier: run stage verifier"
  start_service
  wait_for 900 "the settlement (see $RUN/prover.log)" settled
  local tx
  for tx in $(grep -a -E "prepare sent|acceptRange sent" "$RUN/prover.log" | grep -o "tx=0x[0-9a-f]*" | cut -d= -f2); do
    echo "$tx status $(cast receipt "$tx" status) gas $(cast receipt "$tx" gasUsed)"
  done
  say "accepted up to height $(accepted)"
}

stage_stop() {
  if alive prover "$PROVER_BIN"; then kill "$(cat "$RUN/prover.pid")"; fi
  if alive node "$NODE_BIN"; then kill "$(cat "$RUN/node.pid")"; fi
  case "$GPU" in
    docker) docker rm -f "$GPU_CONTAINER" > /dev/null 2>&1 || true ;;
    fleet) fleetctl app disable "$FLEET_APP" ;;
  esac
  docker rm -f "$PG_CONTAINER" > /dev/null 2>&1 || true
  if [ -s "$RUN/work" ]; then
    devnet
    docker compose -f tools/l1/compose.yaml --profile da down -v
  fi
}

STAGES="build l1 contracts batch node gpu database keys prove verifier settle"
[ "$*" != all ] || eval "set -- $STAGES"
for stage in "$@"; do
  case " $STAGES stop " in *" $stage "*) ;; *) die "unknown stage $stage" ;; esac
done
for stage in "$@"; do
  say "$stage"
  "stage_$stage"
done

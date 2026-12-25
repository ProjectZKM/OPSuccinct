#!/usr/bin/env bash
# Settle one Batch with a real proof on a local L1: docs/e2e.md, "Commands".
#
#   scripts/e2e/run.sh all              every stage in order
#   scripts/e2e/run.sh STAGE...         only these: build l1 contracts batch node
#                                       gpu database verifier config prove settle
#   scripts/e2e/run.sh stop             stop what the run started
#
# Required:
#   RUN    directory for everything the run writes, outside both repositories
#   METIS  checkout of the Metis settlement branch
#   One of (stage verifier), unless PROOF_MODE=groth16:
#     VERIFIER_BUILD  a build of the shrink verifier for this Ziren version
#     SHRINK_PROOF    a saved shrink proof of this Ziren version, of any
#                     program, to build the verifier from, with SOLC
#                     (solc 0.8.30)
# Optional:
#   PROOF_MODE=shrink|groth16   the aggregation proof (default shrink). groth16
#                               deploys the ZKMVerifierGroth16 of
#                               GROTH16_CIRCUITS, by default the newest
#                               directory of ~/.zkm/circuits/groth16.
#                               GROTH16_VK_ROOT replaces its VK_ROOT, for a
#                               Ziren whose recursion keys are not those of
#                               the circuit files: the third public input
#                               of a Groth16 proof of that Ziren
#   BATCH=small|full            the Batch (default small): heights 1..=2 in one
#                               blob, or one filled to BATCH_BLOBS blobs
#                               (256 or 133, default 256)
#   GPU=docker|fleet|external   how the GPU server is started (default docker);
#                               external: it runs already, at CUDA_ENDPOINT
#   GPU_DEVICE, GPU_IMAGE, GPU_PORT, FLEET_APP, FLEET_NAMESPACE
#   CUDA_ENDPOINT               default http://127.0.0.1:$GPU_PORT/twirp/
#   DATABASE_URL                an empty database; default: a new container
#   NODE_PORT, PG_PORT          ports of the Metis node and of that container
#   PROVER_BIN, PROOF_CONFIG_BIN, EXPORT_BIN, DA_ELF, SIGNATURE_ELF, RANGE_ELF,
#   AGGREGATION_ELF             programs built elsewhere
#
# For a local devnet only: the keys are public test keys.
set -euo pipefail
shopt -s inherit_errexit   # a failure inside $(...) counts too

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
OPS=$(cd "$HERE/../.." && pwd)

die() { echo "error: $*" >&2; exit 1; }
say() { echo "== $*"; }

# Another script sources this one for its functions: scripts/e2e/obstacles.
sourced() { [ "${BASH_SOURCE[0]}" != "$0" ]; }

sourced || [ $# -gt 0 ] || { sed -n '2,/^set -/{/^#/s/^# \{0,1\}//p}' "${BASH_SOURCE[0]}"; exit 2; }
: "${RUN:?set RUN to a directory outside the repositories}"
mkdir -p "$RUN/bin"
RUN=$(cd "$RUN" && pwd)
case "$RUN/" in "$OPS"/*) die "RUN must be outside $OPS" ;; esac

if [ -n "${METIS:-}" ]; then METIS=$(cd "$METIS" && pwd); fi
case "$RUN/" in "${METIS:-/nonexistent}"/*) die "RUN must be outside $METIS" ;; esac

GPU=${GPU:-docker}
GPU_DEVICE=${GPU_DEVICE:-0}
GPU_IMAGE=${GPU_IMAGE:-ghcr.io/projectzkm/ziren-gpu:2c16b62-a9322c28}
GPU_PORT=${GPU_PORT:-50600}
FLEET_APP=${FLEET_APP:-metis-e2e-gpu-server}
NODE_PORT=${NODE_PORT:-24745}
PG_PORT=${PG_PORT:-55439}
export CUDA_ENDPOINT=${CUDA_ENDPOINT:-http://127.0.0.1:$GPU_PORT/twirp/}
PROVER_BIN=${PROVER_BIN:-$OPS/target/release/prover}
PROOF_CONFIG_BIN=${PROOF_CONFIG_BIN:-$OPS/target/release/proof-config}
EXPORT_BIN=${EXPORT_BIN:-$OPS/target/release/examples/export_fixture}
NODE_BIN=$RUN/bin/metis-node
PROOF_MODE=${PROOF_MODE:-shrink}
BATCH=${BATCH:-small}
BATCH_BLOBS=${BATCH_BLOBS:-256}
# Named after RUN, so that two runs do not share or stop each other's containers.
RUN_ID=$(basename "$RUN" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9\n' '-')
GPU_CONTAINER=zkm-gpu-server-$RUN_ID
PG_CONTAINER=prover-pg-$RUN_ID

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

# A value of what the deployment of the adapter printed.
printed() { grep -a "^  $1 " "$RUN/adapter.log" | tail -1 | awk '{print $2}'; }

# Becomes the prover service, so call it in a subshell or in the background. It
# runs from the repository, where it finds the guests.
service() {
  cd "$OPS"
  exec env \
    DATABASE_URL="${DATABASE_URL:-postgres://postgres:prover@127.0.0.1:$PG_PORT/prover}" \
    L1_RPC="$ETH_RPC_URL" L1_BEACON_RPC="$L1_BEACON_RPC" \
    METIS_RPC="${METIS_RPC:-http://127.0.0.1:$NODE_PORT}" \
    SETTLEMENT_ADDRESS="$SETTLEMENT" L1_START_BLOCK="$(jq -er .fromBlock "$W/route.json")" \
    L1_BLOCK_TAG=finalized PROVER_PRIVATE_KEY="$KEY" \
    PROOF_CONFIG_HASH="$(cat "$RUN/proof-config-hash")" \
    PROVER_BACKEND=cuda CUDA_RUN_DOCKER=0 \
    AGGREGATION_PROOF_MODE="$PROOF_MODE" SHRINK_EXPORT_DIR="$RUN/shrink" \
    MIN_SETTLEMENT_BATCHES="${MIN_SETTLEMENT_BATCHES:-1}" LOOP_INTERVAL=10 RUST_LOG=info NO_COLOR=1 \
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

# The last height of the Batch, and of the history the Metis node holds.
batch_end() { cat "$RUN/batch-end"; }
history_end() { cat "$RUN/history-end"; }

accepted() { cast call "$SETTLEMENT" 'latestAcceptedHeight()(uint64)' | cut -d' ' -f1; }

stage_build() {
  cd "$OPS"
  for guest in da signature range aggregation; do guest/build.sh $guest; done
  cargo build --release -p metis-prover --bin prover --bin proof-config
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
    --validator-count 64 --fork gloas \
    --execution-contracts system,utils --consensus-param SLOT_DURATION_MS=2000 \
    --prefund 0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266=100000000000000000000
  "$RUN/bin/ethgen" generate --config "$work/genesis.yaml" --out "$work/network"
  (umask 077; openssl rand -hex 32 > "$work/jwt")
  METIS_L1_DATA=$work bash tools/l1/up.sh
  bash tools/l1/capture.sh "$work"
}

stage_contracts() {
  devnet
  node tools/da/deploy-local.mjs "$work"
}

# The DA archive of the devnet, which the Metis tools publish through.
archive() {
  export AWS_ACCESS_KEY_ID=metis-da AWS_SECRET_ACCESS_KEY=metis-da-development
  export AWS_DEFAULT_REGION=us-east-1 AWS_EC2_METADATA_DISABLED=true
  local compose=(docker compose -f tools/l1/compose.yaml --profile da) endpoint
  "${compose[@]}" up -d --no-deps da-archive
  endpoint=http://$("${compose[@]}" port da-archive 9000)
  bucket() {
    aws --endpoint-url "$endpoint" s3 ls s3://replay-da > /dev/null 2>&1 ||
      aws --endpoint-url "$endpoint" s3 mb s3://replay-da
  }
  wait_for 60 "the DA archive" bucket
  export METIS_DA_ARCHIVE_CONFIG=$W/da-archive.json
  jq -n --arg endpoint "$endpoint" \
    '{Bucket:"replay-da",Region:"us-east-1",Endpoint:$endpoint}' > "$METIS_DA_ARCHIVE_CONFIG"
}

# The signed history of the Metis network, in the node the Batches are built
# from. BATCH_FLAGS are the flags its Batches are built with.
history() {
  BATCH_FLAGS=()
  mkdir "$work/history"

  case "$BATCH" in
    small)
      METIS_GENESIS_SOURCE_DIR=$W/source METIS_MIXED_HISTORY=$W/history \
        go test -count=1 -run '^TestMixedHistory$' ./node
      echo 5 > "$RUN/history-end"
      echo 2 > "$RUN/batch-end"
      ;;
    full)
      # Records that do not compress, so that the Batch fills its blobs.
      METIS_GENESIS_SOURCE_DIR=$W/source METIS_CAPACITY_HISTORY=$W/history \
        METIS_CAPACITY_BLOBS=$BATCH_BLOBS \
        go test -count=1 -run '^TestSettlementBlobCapacity$' ./node
      find "$W/history" -name '*.ssz' | wc -l | tr -d ' ' > "$RUN/history-end"
      cp "$RUN/history-end" "$RUN/batch-end"
      BATCH_FLAGS=(--none)
      ;;
    *) die "BATCH is small or full" ;;
  esac

  "$NODE_BIN" replay signed --network "$work/source" --datadir "$work/producer" \
    --records "$work/history" --through "$(history_end)" > "$work/head.json"
}

stage_batch() {
  settlement
  history
  archive
  bash tools/da/prepare-range.sh "$work" first "$(batch_end)" "${BATCH_FLAGS[@]}"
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
    --records "$W/history" --resume --through "$(history_end)"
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

create() {
  cast send --private-key "$KEY" --json --create "$1" < /dev/null |
    jq -er 'select(.status == "0x1").contractAddress' || die "a contract creation failed"
}

# program_hash PROOF: the verification program of the Ziren version a saved
# shrink proof is of, which a verifier build is for. It leaves the proof
# replayed in $RUN/proof, the fixtures the verifier is built from.
program_hash() {
  local native=contracts/ziren-shrink-verifier
  cd "$OPS"
  rm -rf "$RUN/proof"
  PYTHONDONTWRITEBYTECODE=1 "$EXPORT_BIN" replay "$1" "$RUN/proof" --derived >&2
  PYTHONDONTWRITEBYTECODE=1 python3 $native/compile-machine.py "$RUN/proof/machine" "$RUN/proof/compiled" > /dev/null
  cp "$RUN/proof/statement.json" "$RUN/proof/compiled/"
  PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=$native/native python3 -c \
    'import sys; from reference import kh; print("0x" + kh(open(sys.argv[1], "rb").read()).hex())' \
    "$RUN/proof/compiled/program.bin"
}

# The shrink verifier belongs to a Ziren version, not to a program, and the
# adapter pins it at its deployment: it comes before the first proof.
# The Groth16 verifier the SDK's circuit files come with. Its verifying key
# is the one the service proves against.
deploy_groth16() {
  local circuits=${GROTH16_CIRCUITS:-$(ls -d "$HOME"/.zkm/circuits/groth16/v* 2> /dev/null | sort -V | tail -1)}
  local root=$RUN/groth16 code
  [ -s "$circuits/ZKMVerifierGroth16.sol" ] || die "no Groth16 circuit files: set GROTH16_CIRCUITS"

  rm -rf "$root"
  mkdir -p "$root/src/groth16"
  cp "$circuits/ZKMVerifierGroth16.sol" "$circuits/Groth16Verifier.sol" "$root/src/groth16/"
  cp "$OPS/contracts/lib/zkm-contracts/contracts/src/IZKMVerifier.sol" "$root/src/"

  if [ -n "${GROTH16_VK_ROOT:-}" ]; then
    sed -i "/function VK_ROOT()/,/}/ s/return 0x[0-9a-f]*;/return $GROTH16_VK_ROOT;/" \
      "$root/src/groth16/ZKMVerifierGroth16.sol"
    grep -q "return $GROTH16_VK_ROOT;" "$root/src/groth16/ZKMVerifierGroth16.sol" ||
      die "VK_ROOT was not found in the Groth16 verifier"
  fi

  printf '[profile.default]\nsrc = "src"\nout = "out"\noptimizer = true\noptimizer_runs = 200\n' > "$root/foundry.toml"
  forge build --root "$root" > "$RUN/verifier.log" 2>&1 || die "the build failed: see $RUN/verifier.log"
  code=$(jq -er .bytecode.object "$root/out/ZKMVerifierGroth16.sol/ZKMVerifier.json")
  create "$code"
}

stage_verifier() {
  settlement
  cd "$OPS"
  local build=${VERIFIER_BUILD:-$RUN/build} program verifier

  if [ "$PROOF_MODE" = groth16 ]; then
    verifier=$(deploy_groth16)
    echo "$verifier" > "$RUN/verifier"
    say "Groth16 verifier $verifier, $(cast call "$verifier" 'VERIFIER_HASH()(bytes32)')"
    return
  fi

  if [ -z "${VERIFIER_BUILD:-}" ]; then
    : "${SHRINK_PROOF:?set VERIFIER_BUILD, or SHRINK_PROOF to build the verifier from}"
    : "${SOLC:?set SOLC to solc 0.8.30}"
    program=$(program_hash "$SHRINK_PROOF")
    say "building the verifier: about 15 minutes, log in $RUN/verifier.log"
    PYTHONDONTWRITEBYTECODE=1 python3 scripts/build-native.py --fixtures "$RUN/proof" --out "$build" \
      --solc "$SOLC" > "$RUN/verifier.log" 2>&1 || die "the build failed: see $RUN/verifier.log"
    [ "$program" = "$(jq -er .source_program_hash "$build/native.json")" ] ||
      die "$build is for another Ziren version than $SHRINK_PROOF"
  fi

  verifier=$(deploy_verifier "$build")
  [ "$(cast call "$verifier" 'verifierProgramHash()(bytes32)')" = "$(jq -er .source_program_hash "$build/native.json")" ] ||
    die "the deployed verifier is for another program"
  echo "$build" > "$RUN/verifier-build"
  echo "$verifier" > "$RUN/verifier"
  say "shrink verifier $verifier"
}

# approve_config VERSION: the proof configuration of the built guests and this
# network for a protocol version. Its adapter is deployed and the upgrade
# owner approves it. Prints the configuration's hash. Call it in a subshell:
# it sets a trap.
approve_config() {
  local version=$1 history adapter hash route
  history=$(jq -er .historyVersion "$W/route.json")
  (cd "$OPS" && "$PROOF_CONFIG_BIN" --network-dir "$W/source") > "$RUN/proof-config.json"

  # The script reads the document from its own directory only. Its estimate
  # is forge's own, without the state gas of a creation after Amsterdam.
  cd "$OPS/contracts/metis-verifier"
  trap 'rm -f "$OPS/contracts/metis-verifier/e2e-proof-config.json"' EXIT
  cp "$RUN/proof-config.json" e2e-proof-config.json
  METIS_PROOF_CONFIG=e2e-proof-config.json ZIREN_VERIFIER=$(cat "$RUN/verifier") \
    PROTOCOL_VERSION=$version HISTORY_VERSION=$history \
    forge script script/Deploy.s.sol --rpc-url "$ETH_RPC_URL" --private-key "$KEY" --broadcast \
    --gas-estimate-multiplier 2000 \
    > "$RUN/adapter.log" 2>&1 || die "the adapter was not deployed: see $RUN/adapter.log"
  adapter=$(printed verifier)
  hash=$(printed proofConfigHash)

  cast send --private-key "$KEY" --json "$SETTLEMENT" \
    "approveProofConfig(uint32,uint32,(address,bytes32),bytes32)" \
    "$version" "$history" "($adapter,$hash)" "$(printed program)" |
    jq -e '.status == "0x1"' > /dev/null || die "approveProofConfig reverted"
  route=$(cast call "$SETTLEMENT" "proofConfigs(bytes32)(address,uint32,uint32,bool)" "$hash" | tr '\n' ' ')
  [ "$route" = "$adapter $version $history true " ] || die "the settlement holds $route under $hash"
  echo "$hash"
}

stage_config() {
  settlement
  [ -s "$RUN/verifier" ] || die "no verifier: run stage verifier"
  local hash
  hash=$(approve_config "$(jq -er .ProtocolVersion "$W/source/manifest.json")")
  echo "$hash" > "$RUN/proof-config-hash"
  say "adapter $(printed verifier) approved as $hash"
}

start_service() {
  ! alive prover "$PROVER_BIN" || return 0
  service >> "$RUN/prover.log" 2>&1 < /dev/null &
  echo $! > "$RUN/prover.pid"
  # Until then the process is still this shell.
  wait_for 10 "the service to start (see $RUN/prover.log)" alive prover "$PROVER_BIN"
}

stop_service() {
  alive prover "$PROVER_BIN" || return 0
  local pid
  pid=$(cat "$RUN/prover.pid")
  kill "$pid"
  while kill -0 "$pid" 2> /dev/null; do sleep 1; done
}

# The service registers the history checkpoints it needs.
stage_prove() {
  settlement
  [ -s "$RUN/proof-config-hash" ] || die "no proof configuration: run stage config"
  wait_for 120 "the GPU server at $CUDA_ENDPOINT" gpu_answers
  start_service
  local deadline=$((SECONDS + 3600))
  until grep -qa "proved .*req_type=Aggregation" "$RUN/prover.log"; do
    alive prover "$PROVER_BIN" || die "the service stopped: see $RUN/prover.log"
    [ "$SECONDS" -lt "$deadline" ] || die "no aggregation proof in an hour: see $RUN/prover.log"
    sleep 5
  done
}

settled() { [ "$(accepted)" = "$(batch_end)" ]; }

stage_settle() {
  settlement
  [ -s "$RUN/proof-config-hash" ] || die "no proof configuration: run stage config"
  start_service
  wait_for 900 "the settlement (see $RUN/prover.log)" settled
  local tx
  for tx in $(grep -a -E "prepare sent|acceptRange sent" "$RUN/prover.log" | grep -o "tx=0x[0-9a-f]*" | cut -d= -f2); do
    echo "$tx status $(cast receipt "$tx" status) gas $(cast receipt "$tx" gasUsed)"
  done
  say "accepted up to height $(accepted)"
}

stage_stop() {
  stop_service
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

STAGES="build l1 contracts batch node gpu database verifier config prove settle"

main() {
  local stage
  [ "$*" != all ] || eval "set -- $STAGES"
  for stage in "$@"; do
    case " $STAGES stop " in *" $stage "*) ;; *) die "unknown stage $stage" ;; esac
  done
  for stage in "$@"; do
    say "$stage"
    "stage_$stage"
  done
}

sourced || main "$@"

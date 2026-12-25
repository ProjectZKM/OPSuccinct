#!/usr/bin/env bash
# Three obstacles the prover service gets past, on a local L1 with real
# proofs: README.md.
#
#   scripts/e2e/obstacles/run.sh all       every step in order
#   scripts/e2e/obstacles/run.sh STEP...   only these: setup unsigned checkpoint
#                                          upgrade version
#   scripts/e2e/obstacles/run.sh stop      stop what the run started
#
# The settings are those of scripts/e2e/run.sh (RUN, METIS, VERIFIER_BUILD,
# GPU, ...), with the small Batch, and:
#   PROXY_PORT   port of the proxy in front of the Beacon node (default 24746)
#
# For a local devnet only: the keys are public test keys.
set -euo pipefail

OBSTACLES=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
[ $# -gt 0 ] || { sed -n '2,/^set -/{/^#/s/^# \{0,1\}//p}' "${BASH_SOURCE[0]}"; exit 2; }

# shellcheck source=scripts/e2e/run.sh
source "$OBSTACLES/../run.sh"
[ "$BATCH" = small ] || die "the obstacles are built on the small Batch"

PROXY_PORT=${PROXY_PORT:-24746}
# While this file exists the proxy withholds the finality update.
FAILING=$RUN/beacon-failing
MNEMONIC="test test test test test test test test test test test junk"

sent() { jq -e '.status == "0x1"' > /dev/null; }
logged() { grep -qai -- "$1" "$RUN/prover.log"; }
settled_to() { [ "$(accepted)" = "$1" ]; }

# running COMMAND...: the command, while the service runs.
running() {
  alive prover "$PROVER_BIN" || die "the service stopped: see $RUN/prover.log"
  "$@"
}

# publish NAME THROUGH: the next Batch of the network, through this height.
publish() {
  bash tools/da/prepare-range.sh "$work" "$1" "$2" > "$RUN/publish-$1.log" 2>&1 ||
    die "Batch $1 was not published: see $RUN/publish-$1.log"
}

# A Batch of heights 1..=2 that the network did not sign: of a second history
# from the same genesis, which the test writes with one more transaction at
# height 1. Its records are consistent, so only the signatures tell it apart.
unsigned_batch() {
  local id
  mkdir -p "$work/fork/history"
  METIS_GENESIS_SOURCE_DIR=$W/source METIS_MIXED_HISTORY=$W/fork/history METIS_MIXED_FEE_FIXTURE=1 \
    go test -count=1 -run '^TestMixedHistory$' ./node
  ! cmp -s "$W/fork/history/1.ssz" "$W/history/1.ssz" || die "the second history is the first"

  "$NODE_BIN" replay signed --network "$work/source" --datadir "$work/fork/producer" \
    --records "$work/fork/history" --through 2 > "$work/fork/head.json"
  export METIS_DA_BIN=$W/metis-da
  go build -o "$METIS_DA_BIN" ./cmd/metis-da
  "$METIS_DA_BIN" builder build --archive "$work/fork/archive" --network "$work/source" \
    --datadir "$work/fork/producer" --route "$work/route.json" --through 2 > "$work/fork/batch.json"
  id=$(jq -ers 'if length == 1 then .[0].ID else error("not one Batch") end' "$work/fork/batch.json")

  # As tools/da/prepare-range.sh publishes, from the archive of this history.
  (
    "$METIS_DA_BIN" archive serve --archive "$work/fork/archive" --listen 127.0.0.1:0 > "$work/fork/listen" &
    server=$!
    trap 'kill $server' EXIT
    wait_for 30 "the archive of the second history" test -s "$work/fork/listen"
    # shellcheck source=/dev/null
    source tools/da/publisher.sh
    publish_group publisher "$id" all "http://$(cat "$work/fork/listen")" "$work/route.json" "$ETH_RPC_URL" \
      > "$work/fork/publication.json"
  ) > "$RUN/publish-unsigned.log" 2>&1 || die "the unsigned Batch was not published: see $RUN/publish-unsigned.log"
  echo "$id" > "$RUN/unsigned-batch"
}

# other_version_batch TIME: a Batch after the second one, registered with
# these execution times. Only its Manifest matters: its blob is not a Batch.
other_version_batch() {
  local time=$1 previous=$W/second.batch.json blob=$RUN/other-version.blob
  local owner height hash leaf root range manifest id

  # The owner of the settlement publishes it, apart from the network's publisher.
  owner=$(cast wallet private-key "$MNEMONIC" 0)
  cast send --private-key "$owner" --json "$SETTLEMENT" "setDAPublisher(address,bool)" \
    "$(cast wallet address --private-key "$owner")" true | sent || die "setDAPublisher reverted"

  # The versioned hash of the blob, from a transaction that is not sent.
  printf 'not a Batch' > "$blob"
  cast mktx --private-key "$owner" --blob --path "$blob" --nonce 0 --chain "$(cast chain-id)" \
    --gas-limit 100000 --gas-price 1gwei --priority-gas-price 1gwei --blob-gas-price 1gwei \
    "$SETTLEMENT" > "$RUN/other-version.tx"
  hash=$(cast decode-transaction < "$RUN/other-version.tx" | jq -er '.blobVersionedHashes[0]')

  # blobHashesRoot of one blob: contracts/l1/BlobCoverage.sol of Metis.
  leaf=$(cast keccak "$(cast concat-hex "$(cast keccak METIS_BLOB_GROUP_V1)" "$(cast to-uint256 0)" "$hash")")
  root=$(cast keccak "$(cast concat-hex "$(cast keccak METIS_BLOB_ROOT_V1)" "$(cast to-uint256 1)" "$leaf")")

  height=$(($(jq -er .Manifest.endHeight "$previous") + 1))
  range=$(printf '0x%016x%016x%016x%016x' "$height" "$height" "$time" "$((time + 1))")
  manifest="($(jq -er .Manifest.networkInstanceId "$previous")"
  # The codec, and a length of one blob.
  manifest+=",$(printf '0x%08x%016x' "$(jq -er .Manifest.daCodecVersion "$previous")" "$(wc -c < "$blob")")"
  manifest+=",$(cast keccak "no signature obligations"),$range"
  manifest+=",$(jq -er .Manifest.lastBlockId "$previous"),$(cast keccak "no block")"
  manifest+=",$(cast keccak "no records"),$root)"

  cast send --private-key "$owner" --json --blob --path "$blob" --gas-limit 1000000 "$SETTLEMENT" \
    "publishDA((bytes32,uint96,bytes32,bytes32,bytes32,bytes32,bytes32,bytes32),uint32,bytes32[])" \
    "$manifest" 0 "[]" > "$RUN/other-version.json"
  sent < "$RUN/other-version.json" || die "the Batch of another version was not published"
  id=$(jq -er '.logs[0].topics[1]' "$RUN/other-version.json")
  [ "$(cast call "$SETTLEMENT" 'publishedBitmap(bytes32)(uint256)' "$id" | cut -d' ' -f1)" = 1 ] ||
    die "$id is not the Batch that was published"
  echo "$id" > "$RUN/other-version-batch"
}

proxy_alive() {
  [ -s "$RUN/proxy.pid" ] && grep -qa beacon-proxy.py "/proc/$(cat "$RUN/proxy.pid")/cmdline" 2> /dev/null
}

# The service, asking the Beacon node through the proxy and passing a Batch
# over after two rejections.
session() {
  settlement

  if ! proxy_alive; then
    nohup python3 "$OBSTACLES/beacon-proxy.py" "$L1_BEACON_RPC" "$PROXY_PORT" "$FAILING" \
      > "$RUN/proxy.log" 2>&1 < /dev/null &
    echo $! > "$RUN/proxy.pid"
    wait_for 10 "the Beacon proxy (see $RUN/proxy.log)" \
      curl -sf -m 5 -o /dev/null "http://127.0.0.1:$PROXY_PORT/eth/v1/node/version"
  fi

  L1_BEACON_RPC=http://127.0.0.1:$PROXY_PORT
  export MAX_ATTEMPTS=2
  wait_for 120 "the GPU server at $CUDA_ENDPOINT" gpu_answers
  start_service
}

# proven_from HEIGHT COUNT: at least COUNT requests that start at HEIGHT are proven.
proven_from() {
  local id n=0

  for id in $(grep -a " proving id=" "$RUN/prover.log" | grep -a "start_height=$1 " |
    grep -o " id=[0-9]*" | cut -d= -f2); do
    ! logged "proved id=$id " || n=$((n + 1))
  done

  [ "$n" -ge "$2" ]
}

# A devnet with every Batch of the first two obstacles published, in the
# order the service takes them: the unsigned Batch before the signed one of
# the same heights. Nothing is settled and no checkpoint is registered.
step_setup() {
  local stage

  for stage in build l1 contracts; do
    say "$stage"
    "stage_$stage"
  done

  say "batches"
  settlement
  history
  archive
  unsigned_batch
  publish first 2
  publish second 4

  for stage in node gpu database verifier config; do
    say "$stage"
    "stage_$stage"
  done
}

# The service proves the DA of the unsigned Batch, refuses its signatures
# twice, passes it over and goes on with the signed Batch.
step_unsigned() {
  touch "$FAILING"
  session
  local id
  id=$(cat "$RUN/unsigned-batch")

  wait_for 1800 "the unsigned Batch to be passed over" running logged "passing it over batch=$id"
  logged "signature journal differs from the Batch's" || die "the Batch was rejected for another reason"
  # No signature proof is made for the unsigned Batch.
  wait_for 1800 "the signature proof of the signed Batch" running logged "proved id=[0-9]* req_type=Signature"
  say "the unsigned Batch $id was passed over"
}

# With the first Batch proven the service needs a checkpoint, and the Beacon
# node gives no finality update. The second Batch is proven all the same.
step_checkpoint() {
  session

  wait_for 1800 "a registration to fail" running logged "history checkpoint not registered"
  wait_for 1800 "the proofs of the second Batch" running proven_from 3 3
  settled_to 0 || die "a Batch was settled without a checkpoint"
  ! logged "history checkpoint registered" || die "a checkpoint was registered"
  say "the second Batch was proven while no checkpoint could be registered"

  rm -f "$FAILING"
  wait_for 1800 "the settlement of both Batches" running settled_to 4
  say "accepted up to height $(accepted)"
}

# The next protocol version is scheduled an hour ahead, and a Batch with
# execution times of that version is registered before the network's own
# Batch of height 5.
step_upgrade() {
  settlement
  archive
  local next hash time
  next=$(($(jq -er .ProtocolVersion "$W/source/manifest.json") + 1))
  hash=$(approve_config "$next")
  time=$(($(cast block latest -f timestamp) + 3600))

  cast send --private-key "$KEY" --json "$SETTLEMENT" "appendUpgrade((uint64,uint32),bytes32)" \
    "($time,$next)" "$hash" | sent || die "appendUpgrade reverted"
  other_version_batch "$time"
  publish third 5
  say "version $next from $time, Batch $(cat "$RUN/other-version-batch") of that version"
}

# The service leaves the Batch of the other version and settles its own.
step_version() {
  session
  local id
  id=$(cat "$RUN/other-version-batch")

  wait_for 1800 "the Batch of another version to be left" running logged "another protocol version.*batch=$id"
  wait_for 1800 "the settlement of the last Batch" running settled_to 5
  say "accepted up to height $(accepted)"
}

step_stop() {
  if proxy_alive; then kill "$(cat "$RUN/proxy.pid")"; fi
  rm -f "$FAILING"
  stage_stop
}

STEPS="setup unsigned checkpoint upgrade version"
[ "$*" != all ] || eval "set -- $STEPS"
for step in "$@"; do
  case " $STEPS stop " in *" $step "*) ;; *) die "unknown step $step" ;; esac
done
for step in "$@"; do
  say "$step"
  "step_$step"
done

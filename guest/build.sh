#!/usr/bin/env bash
# Build a guest program for the Ziren zkVM: ./guest/build.sh da
#
# Equivalent to `zkm_build::build_program`, plus a C compiler for the guest
# target: `blst` (via metis-protocol) is C, and the host compiler cannot build
# it for mipsel-zkm-zkvm-elf. clang targeting bare-metal MIPS32r2 can.
#
# Needs a Ziren Rust toolchain on rustc 1.100 or later (`evm2` in the range
# guest) and clang. ZKM_GUEST_TOOLCHAIN names the toolchain; the default is `zkm`.
set -euo pipefail
program=${1:?usage: build.sh <program directory under guest/>}
cd "$(dirname "$0")/$program"

# getrandom 0.4 (under evm2, through k256 and p256 0.14) has no backend for the
# zkVM target and does not compile without one. `custom` names an external
# function that no guest defines: nothing in the range guest calls it, and a
# call would fail at link time.
flags=(-C target-cpu=mips32r2 -C target-feature=+crt-static -C link-arg=-nostdlib -C link-arg=-g -C link-arg=--entry=main --cfg "getrandom_backend=\"custom\"")
export RUSTUP_TOOLCHAIN=${ZKM_GUEST_TOOLCHAIN:-zkm}
export CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f'; echo "${flags[*]}")
export CC_mipsel_zkm_zkvm_elf=${ZIREN_ZKM_CC:-clang}
export CFLAGS_mipsel_zkm_zkvm_elf="--target=mipsel-unknown-none -march=mips32r2 -mfloat-abi=soft -ffreestanding"
unset RUSTC RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER

cargo build --locked --release --target mipsel-zkm-zkvm-elf
elf="target/mipsel-zkm-zkvm-elf/release/$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["name"])')"
ls -l "$elf"

# The zkVM proves a table with a row for every word of the program image in
# every shard, padded to a power of two: the first word over the power of two
# the image is under doubles that table. These are the ones the programs are
# under now. Raise one knowingly.
case $program in
  range) limit=$((1 << 20)) ;;
  da) limit=$((1 << 19)) ;;
  signature | aggregation) limit=$((1 << 16)) ;;
  *) limit=0 ;;
esac
python3 - "$elf" "$limit" <<'PY'
import struct, sys

elf, limit = open(sys.argv[1], "rb").read(), int(sys.argv[2])
offset, = struct.unpack_from("<I", elf, 28)
size, count = struct.unpack_from("<HH", elf, 42)
# Every loaded segment, up to its size in memory.
words = 0
for i in range(count):
    kind, _, _, _, _, memory = struct.unpack_from("<6I", elf, offset + i * size)
    if kind == 1:
        words += (memory + 3) // 4
if limit == 0:
    print(f"program image: {words} words")
    sys.exit(0)
print(f"program image: {words} words, {100 * words / limit:.1f}% of the limit of {limit}")
if words > limit:
    sys.exit(f"the program image has {words} words, over the limit of {limit}: its table would double in every shard")
PY

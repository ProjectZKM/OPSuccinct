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
ls -l "target/mipsel-zkm-zkvm-elf/release/$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["name"])')"

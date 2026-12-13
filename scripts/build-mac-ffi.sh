#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="$PWD/target"
export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --release --locked -p core-ffi
tool="$CARGO_TARGET_DIR/tools/bin/cbindgen"
if [[ ! -x "$tool" ]]; then
    cargo install --locked --root "$CARGO_TARGET_DIR/tools" --version 0.29.4 cbindgen
fi
"$tool" --config crates/core-ffi/cbindgen.toml crates/core-ffi/src/lib.rs --output target/core_ffi.h
test -s target/release/libcore_ffi.a
test -s target/core_ffi.h

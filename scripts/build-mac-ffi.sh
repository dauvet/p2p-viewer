#!/usr/bin/env bash
set -euo pipefail
# Phase 3: Build libcore_ffi.a and generate C header via cbindgen
echo "Building core-ffi for macOS..."
cargo build -p core-ffi --release

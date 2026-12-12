$ErrorActionPreference = "Stop"
# Phase 2: Build win-hwenc (CMake) and win-host (Cargo)
Write-Host "Building win-host for Windows..."
cargo build -p win-host --release

$ErrorActionPreference = "Stop"
Push-Location (Join-Path $PSScriptRoot "..")
try {
    cargo build --release --locked -p win-host
    if ($LASTEXITCODE -ne 0) { throw "win-host build failed" }
    cargo build --release --locked -p core-net --example client_cli
    if ($LASTEXITCODE -ne 0) { throw "client_cli build failed" }
} finally {
    Pop-Location
}

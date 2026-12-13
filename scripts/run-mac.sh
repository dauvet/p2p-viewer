#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
xcodebuild -version
bash scripts/build-mac-ffi.sh
out="$PWD/target/mac"
xcodebuild -quiet -project apple/P2PViewerMac/P2PViewerMac.xcodeproj \
    -target P2PViewerMac -configuration Release ARCHS="$(uname -m)" \
    SYMROOT="$out" OBJROOT="$out/intermediates" build
app="$out/Release/P2PViewerMac.app"
test -s "$app/Contents/Resources/Video.metal"
echo "$app"
if [[ "${1:-}" != --build-only ]]; then open "$app"; fi

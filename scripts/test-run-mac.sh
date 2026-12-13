#!/usr/bin/env bash
# Exercise launcher policy with a disposable HOME and no real Keychain/TCC changes.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
work=$(mktemp -d "$PWD/target/launcher-test.XXXXXX")
mkdir -p "$work/scripts" "$work/bin" "$work/home" "$work/target/mac/Release/P2PViewerMac.app/Contents/Resources"
cp scripts/run-mac.sh "$work/scripts/"
echo ':' > "$work/scripts/build-mac-ffi.sh"
echo shader > "$work/target/mac/Release/P2PViewerMac.app/Contents/Resources/Video.metal"
cd "$work"
export HOME="$work/home" PATH="$work/bin:$PATH" LOG="$work/calls"
unset P2P_VIEWER_SIGN_IDENTITY
export first=1111111111111111111111111111111111111111
export second=2222222222222222222222222222222222222222
cat > mock <<'MOCK'
#!/bin/bash
name=${0##*/}
echo "$name $*" >> "$LOG"
case "$name" in
    security)
        if [[ "$keys" != none ]]; then echo "  1) $first \"Apple Development: Personal\""; fi
        if [[ "$keys" == both ]]; then echo "  2) $second \"Apple Development: Work\""; fi ;;
    codesign)
        if [[ "$1" == -dv ]]; then echo "Identifier=com.dauvet.P2PViewerMac"; echo "CDHash=$build_hash"; echo "Signature=adhoc"; fi
        if [[ "$1" == --sign || "$1" == --force ]]; then exit "${sign_status:-0}"; fi ;;
    tccutil) exit "${reset_status:-0}" ;;
    xcrun) exit "${stop_status:-0}" ;;
esac
MOCK
for cmd in security codesign xcrun open tccutil xcodebuild; do
    cp mock "bin/$cmd"
    chmod +x "bin/$cmd"
done
run() { : > "$LOG"; bash scripts/run-mac.sh "$@"; }
absent() { if grep -Eq "$1" "$LOG"; then cat "$LOG"; exit 1; fi; }
export keys=both
run --build-only
absent '^(security|codesign|xcrun|open|tccutil) '
if run; then exit 1; fi
absent '^(xcrun|open|tccutil) '
export keys=none build_hash="$first"
run
grep -q '^open -n .*P2PViewerMac.app --args --request-accessibility$' "$LOG"
grep -q '^tccutil reset Accessibility com.dauvet.P2PViewerMac$' "$LOG"
run
absent '^tccutil '
export build_hash="$second"
run
grep -q '^tccutil reset Accessibility com.dauvet.P2PViewerMac$' "$LOG"
if reset_status=1 run --reset-accessibility; then exit 1; fi
absent '^open '
run --reset-accessibility
grep -q '^open -n .*P2PViewerMac.app --args --request-accessibility$' "$LOG"
export keys=one
if sign_status=1 run; then exit 1; fi
absent '^(open|tccutil) '
run
grep -q '^xcrun swift scripts/stop-mac.swift com.dauvet.P2PViewerMac$' "$LOG"
grep -q "^codesign --force --sign $first " "$LOG"
grep -q '^tccutil reset Accessibility com.dauvet.P2PViewerMac$' "$LOG"
export keys=both
run
grep -q "^codesign --force --sign $first " "$LOG"
absent '^tccutil '
run --reset-accessibility
grep -q '^tccutil reset Accessibility com.dauvet.P2PViewerMac$' "$LOG"
if stop_status=1 run; then exit 1; fi
absent '^(xcodebuild|open|tccutil) '
export keys=none
if run; then exit 1; fi
absent '^(xcrun|open|tccutil) '
echo "Launcher policy passed."

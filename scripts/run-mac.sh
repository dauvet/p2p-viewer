#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

mode=${1:-run}
if (( $# > 1 )) || [[ "$mode" != run && "$mode" != --build-only && "$mode" != --reset-accessibility ]]; then
    echo "Usage: bash scripts/run-mac.sh [--build-only | --reset-accessibility]" >&2
    exit 2
fi

bundle=com.dauvet.P2PViewerMac
out="$PWD/target/mac"
app="$out/Release/P2PViewerMac.app"
prefs="$HOME/Library/Application Support/$bundle"
pin="$prefs/signing-identity"
identity=""
migrate=false

select_identity() {
    local identities candidates
    identities=$(security find-identity -v -p codesigning)
    if [[ -n "${P2P_VIEWER_SIGN_IDENTITY:-}" ]]; then
        identity=$P2P_VIEWER_SIGN_IDENTITY
    elif [[ -f "$pin" ]]; then
        identity=$(cat "$pin")
    else
        candidates=$(printf '%s\n' "$identities" | awk '/"Apple Development: / && length($2)==40 {print $2}')
        case "$candidates" in
            "") echo "No Apple Development certificate. Using ad hoc signing. Accessibility may need renewed approval." >&2
                echo "Create an Apple Development certificate in Xcode > Settings > Accounts > Manage Certificates." >&2
                return 0 ;;
            *$'\n'*) echo "Multiple Apple Development identities. Choose your personal certificate once:" >&2
                printf '%s\n' "$identities" >&2
                echo 'P2P_VIEWER_SIGN_IDENTITY=<40-digit-hash> bash scripts/run-mac.sh' >&2
                exit 2 ;;
            *) identity=$candidates ;;
        esac
    fi
    identity=$(printf '%s' "$identity" | tr 'a-f' 'A-F')
    if [[ ! "$identity" =~ ^[A-F0-9]{40}$ ]] ||
       ! awk -v id="$identity" 'toupper($2)==id {found=1} END {exit !found}' <<< "$identities"; then
        echo "Signing identity unavailable. Run security find-identity -v -p codesigning and set P2P_VIEWER_SIGN_IDENTITY to a valid certificate hash." >&2
        exit 2
    fi
}

if [[ "$mode" != --build-only ]]; then
    select_identity
    if [[ -n "$identity" && ! -e "$pin" && -d "$app" ]]; then
        previous=$(codesign -dv "$app" 2>&1 || true)
        if grep -Fxq "Identifier=$bundle" <<< "$previous" && grep -Fxq "Signature=adhoc" <<< "$previous"; then
            migrate=true
        fi
    fi
    xcrun swift scripts/stop-mac.swift "$bundle"
fi

xcodebuild -version
bash scripts/build-mac-ffi.sh
xcodebuild -quiet -project apple/P2PViewerMac/P2PViewerMac.xcodeproj \
    -target P2PViewerMac -configuration Release ARCHS="$(uname -m)" \
    SYMROOT="$out" OBJROOT="$out/intermediates" build
test -s "$app/Contents/Resources/Video.metal"
echo "$app"
if [[ "$mode" == --build-only ]]; then exit 0; fi

# Keep the Xcode project usable without a team. Sign the final local bundle
# with the same Keychain identity on each launch, independently of Cargo clean.
if [[ -n "$identity" ]]; then
    codesign --force --sign "$identity" --timestamp=none "$app"
    codesign --verify --strict "$app"
    echo "Signing identity: $identity"
fi

# A reset revokes an existing grant. Never reset on routine rebuilds.
if [[ "$mode" == --reset-accessibility || "$migrate" == true ]]; then
    echo "Resetting Accessibility for $bundle only."
    if ! tccutil reset Accessibility "$bundle"; then
        echo "Reset failed. Check Privacy & Security > Accessibility for an old P2P Viewer entry." >&2
        if [[ "$mode" == --reset-accessibility ]]; then exit 1; fi
    fi
fi
if [[ -n "$identity" ]]; then
    mkdir -p "$prefs"
    tmp=$(mktemp "$prefs/signing-identity.XXXXXX")
    printf '%s\n' "$identity" > "$tmp"
    mv -f "$tmp" "$pin"
fi
open "$app"

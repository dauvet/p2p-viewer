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
had_app=false
last_build="$prefs/accessibility-build"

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
    if [[ -d "$app" ]]; then had_app=true; fi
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

# Compare the final signed bundle, including when no development certificate
# exists. Rebuilding ad hoc can invalidate the old entry despite its enabled toggle.
signature=$(codesign -dv --verbose=4 "$app" 2>&1)
if ! grep -Fxq "Identifier=$bundle" <<< "$signature"; then
    echo "Unexpected viewer identifier. Leaving Accessibility unchanged." >&2
    exit 1
fi
if [[ -z "$identity" ]]; then
    hash=$(awk -F= '$1=="CDHash" {print $2}' <<< "$signature")
    if [[ ! "$hash" =~ ^[[:xdigit:]]{40}$ ]]; then
        echo "Cannot identify the ad hoc build. Leaving Accessibility unchanged." >&2
        exit 1
    fi
    build_key="adhoc:$hash"
else
    build_key="signed:$identity"
fi
previous=""
if [[ -f "$last_build" ]]; then previous=$(cat "$last_build"); fi
remember=true
if [[ "$mode" == --reset-accessibility || ( "$previous" != "$build_key" && ( "$had_app" == true || -n "$previous" ) ) ]]; then
    echo "Resetting Accessibility for $bundle only."
    if ! tccutil reset Accessibility "$bundle"; then
        echo "Reset failed. Check Privacy & Security > Accessibility for an old P2P Viewer entry." >&2
        remember=false
        if [[ "$mode" == --reset-accessibility ]]; then exit 1; fi
    fi
fi
mkdir -p "$prefs"
if [[ -n "$identity" ]]; then
    tmp=$(mktemp "$prefs/signing-identity.XXXXXX")
    printf '%s\n' "$identity" > "$tmp"
    mv -f "$tmp" "$pin"
fi
# The app, not Terminal, must make the Accessibility request.
open -n "$app" --args --request-accessibility
if [[ "$remember" == true ]]; then
    tmp=$(mktemp "$prefs/accessibility-build.XXXXXX")
    printf '%s\n' "$build_key" > "$tmp"
    mv -f "$tmp" "$last_build"
fi

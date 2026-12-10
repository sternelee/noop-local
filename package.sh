#!/usr/bin/env bash
# Build and sign the macOS app, then archive it. Ad hoc by default:
#   bash package.sh
# For distribution, pass a Developer ID and a notarytool keychain profile:
#   SIGN="Developer ID Application: Example Inc (TEAMID)" \
#   NOTARY_PROFILE=noop-notary bash package.sh
# ARCH=universal needs `rustup target add x86_64-apple-darwin`; DMG=1 also writes a DMG.
set -euo pipefail
cd "$(dirname "$0")"

# NSH builds its runner with cargo. A cargo wrapper earlier on PATH can hide the
# shared target directory and the matching rustc, so prefer rustup's stable.
if cargo_path="$(rustup which --toolchain stable cargo 2>/dev/null)"; then
  export PATH="$(dirname "$cargo_path"):$PATH"
fi

# The runner profile strips, and with the deployment target nsh sets from
# LSMinimumSystemVersion, the stripped proc-macro dylibs rustc builds come out
# with a mis-aligned LINKEDIT string pool. dyld on macOS 26+ refuses them, and
# the build dies with a misleading `can't find crate for \`rustversion\`` in a
# build script. Unstripped, the dylibs load and the runner is still small.
export CARGO_PROFILE_RUNNER_STRIP="${CARGO_PROFILE_RUNNER_STRIP:-false}"

VERSION="$(python3 -c 'import json; print(json.load(open("nsh.json"))["version"])')"
APP=".nsh/out/Noop Local.app"
case "$(uname -m)" in
  arm64) ARCH_NAME=aarch64 ;;
  x86_64) ARCH_NAME=x86_64 ;;
  *) ARCH_NAME="$(uname -m)" ;;
esac

args=(--target macos -o .nsh/out)
[[ -n "${SIGN:-}" ]] && args+=(--sign "$SIGN")
[[ -n "${ARCH:-}" ]] && args+=(--arch "$ARCH")

echo "Building Noop Local $VERSION (${ARCH:-this Mac})"
nsh package "${args[@]}"

codesign --verify --deep --strict --verbose=2 "$APP"

if [[ -n "${NOTARY_PROFILE:-}" ]]; then
  echo "Notarizing with keychain profile $NOTARY_PROFILE"
  zip=".nsh/out/Noop-Local-${VERSION}-notarize.zip"
  ditto -c -k --keepParent "$APP" "$zip"
  xcrun notarytool submit "$zip" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$APP"
  xcrun stapler validate "$APP"
  rm -f "$zip"
  spctl --assess --type execute --verbose=4 "$APP"
fi

TARBALL=".nsh/out/Noop-Local-${VERSION}-macos-${ARCH_NAME}.tar.gz"
tar -czf "$TARBALL" -C .nsh/out "Noop Local.app"
echo "App:      $APP"
echo "Archive:  $TARBALL"

if [[ "${DMG:-0}" == "1" ]]; then
  DMG_PATH=".nsh/out/Noop-Local-${VERSION}-macos-${ARCH_NAME}.dmg"
  hdiutil create -volname "Noop Local" -srcfolder "$APP" -ov -format UDZO "$DMG_PATH"
  echo "DMG:      $DMG_PATH"
fi

#!/usr/bin/env bash
# Final publishing gate for a macOS release candidate. All checks are read-only.
set -euo pipefail

if [[ $# -ne 4 && $# -ne 6 ]]; then
  echo "usage: verify-macos-release.sh APP.app VERSIONED.dmg TAG APPLE_TEAM_ID [RELEASE_ASSETS.json latest.json]" >&2
  exit 2
fi

APP="$1"
DMG="$2"
TAG="$3"
TEAM_ID="$4"
VERSION="${TAG#v}"
BUNDLE_DIR="$(dirname "$APP")"
ARCHIVE="$BUNDLE_DIR/Permagent.app.tar.gz"
SIGNATURE="$ARCHIVE.sig"
PUBKEY_B64="$(/usr/bin/plutil -extract plugins.updater.pubkey raw -o - "$(dirname "${BASH_SOURCE[0]}")/../src-tauri/tauri.conf.json")"
WORK="$(mktemp -d)"
trap 'python3 -c '\''from pathlib import Path; import sys; p=Path(sys.argv[1]); [x.unlink() for x in p.iterdir() if x.is_file()]; p.rmdir()'\'' "$WORK"' EXIT

for path in "$APP" "$DMG" "$ARCHIVE" "$SIGNATURE"; do
  test -e "$path" || { echo "release verification failed: required artifact missing: $path" >&2; exit 1; }
done
test -x "$APP/Contents/Resources/permagent-audiocap" || {
  echo "release verification failed: bundled meeting recorder helper missing" >&2; exit 1;
}
test -f "$APP/Contents/Resources/ui/index.html" || {
  echo "release verification failed: bundled daemon UI missing" >&2; exit 1;
}

for runner_file in runner.py install_stage.py model_pins.py smollm_stage.py shard_manifest.py README.md; do
  test -s "$APP/Contents/Resources/mesh-stage/$runner_file" || {
    echo "release verification failed: bundled Mesh model runner is missing $runner_file" >&2; exit 1;
  }
done

APP_VERSION="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP/Contents/Info.plist")"
test "$APP_VERSION" = "$VERSION" || {
  echo "release verification failed: app version $APP_VERSION does not match tag $TAG" >&2; exit 1;
}

codesign --verify --deep --strict --verbose=2 "$APP"
DETAILS="$(codesign -dv --verbose=4 "$APP" 2>&1)"
AUTHORITY="$(printf '%s\n' "$DETAILS" | sed -n 's/^Authority=//p' | head -n 1)"
SIGNED_TEAM="$(printf '%s\n' "$DETAILS" | sed -n 's/^TeamIdentifier=//p' | head -n 1)"
case "$AUTHORITY" in
  "Developer ID Application:"*) ;;
  *) echo "release verification failed: app is not signed with Developer ID Application" >&2; exit 1 ;;
esac
test "$SIGNED_TEAM" = "$TEAM_ID" || {
  echo "release verification failed: signing team does not match APPLE_TEAM_ID" >&2; exit 1;
}
codesign --verify --strict --verbose=2 "$APP/Contents/Resources/permagent-audiocap"

spctl --assess --type execute --verbose=4 "$APP"
spctl --assess --type open --context context:primary-signature --verbose=4 "$DMG"
xcrun stapler validate "$APP"
xcrun stapler validate "$DMG"

HELPER_PROTOCOL="$("$APP/Contents/Resources/permagent-audiocap" --protocol)"
printf '%s\n' "$HELPER_PROTOCOL" | jq -e '.helper == "permagent-audiocap" and .protocol == 2' >/dev/null || {
  echo "release verification failed: bundled recorder helper protocol mismatch" >&2; exit 1;
}

printf '%s' "$PUBKEY_B64" | base64 -D > "$WORK/updater.pub"
# The updater transports both key and signature as base64-encoded minisign documents.
base64 -D -i "$SIGNATURE" -o "$WORK/updater.sig"
minisign -V -m "$ARCHIVE" -x "$WORK/updater.sig" -p "$WORK/updater.pub"
python3 "$(dirname "${BASH_SOURCE[0]}")/../../../.github/scripts/sherpa-onnx-version.py" \
  --library "$APP/Contents/Frameworks/libsherpa-onnx-c-api.dylib"
python3 "$(dirname "${BASH_SOURCE[0]}")/verify_distribution_payloads.py" \
  "$APP" "$DMG" "$ARCHIVE"
if [[ $# -eq 6 ]]; then
  python3 "$(dirname "${BASH_SOURCE[0]}")/verify_release_metadata.py" \
    --release-info "$5" --manifest "$6" --signature "$SIGNATURE" \
    --tag "$TAG" --version "$VERSION" --repository "${GITHUB_REPOSITORY:?missing release repository}"
fi

echo "macOS app signature, notarization, bundled UI/helper, and updater signature verified."

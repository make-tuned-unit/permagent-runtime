#!/bin/bash
# Assemble a standalone Apple silicon download without shipping desktop state.
set -euo pipefail
unset CDPATH
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C COPYFILE_DISABLE=1
fail() { printf 'package: %s\n' "$*" >&2; exit 1; }
base=permagent-macos-arm64
dev_record=
if [[ $# == 4 && $1 == --dev && -f $4 ]]; then
    # A distinct name keeps preview artifacts out of the release pipeline.
    base=permagent-dev-macos-arm64
    dev_record=$4
    set -- "$2" "$3"
fi
[[ $# == 2 || ( $# == 3 && -n $3 ) ]] || fail "usage: $0 BINARY OUTPUT_DIR [REQUIRED_APPLE_TEAM_ID]"
[[ -f $1 && -x $1 && ! -L $1 ]] || fail 'Expected a regular executable.'
src=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$src/../.." && pwd -P)
mkdir -p "$2"
out=$(cd "$2" && pwd -P)
stage=$(mktemp -d "$out/.package.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
dir=$stage/$base
bin=$dir/permagent
mkdir "$dir" "$stage/home"
cp "$1" "$bin"
chmod 755 "$bin"
[[ $(lipo -archs "$bin") == arm64 ]] || fail 'Expected a native arm64 binary.'
codesign --verify --strict "$bin"
details=$(codesign -dv --verbose=4 "$bin" 2>&1)
channel='Local preview. Developer ID and notarization have not been verified.'
profile=${PERMAGENT_BUILD_DESCRIPTION:-local build}
if [[ $# == 3 ]]; then
    grep -Fxq "TeamIdentifier=$3" <<< "$details" || fail 'Unexpected signing team.'
    grep -q '^Authority=Developer ID Application:' <<< "$details" || fail 'Developer ID signature required.'
    grep -Eq 'flags=.*[(,]runtime[,)]' <<< "$details" || fail 'Hardened runtime required.'
    channel="Developer ID Application (team $3)"
    profile='release, default features'
fi
otool -L "$bin" > "$stage/libs"
awk 'NR > 1 && $1 !~ /^\/(usr\/lib|System\/Library)\// {print; bad=1} END {exit (bad || NR < 2)}' "$stage/libs" ||
    fail 'Found a non-system dependency or unreadable dependency list.'
minos=$(otool -l "$bin" | awk '$1 == "minos" {print $2}')
[[ $minos =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] || fail 'Unknown macOS deployment target.'
version=$(awk '/^\[workspace.package\]/{pkg=1; next} /^\[/{pkg=0} pkg && /^version = /{gsub(/"/,"",$3); print $3}' "$repo/Cargo.toml")
actual=$(cd "$stage/home" && env -i PATH="$PATH" HOME="$PWD" PERMAGENT_PATH_ROOT="$PWD" PERMAGENT_DISABLE_KEYRING=1 "$bin" --version)
[[ -n $version && $actual == "permagent $version" ]] || fail "Expected permagent $version, got $actual"
digest=$(shasum -a 256 < "$bin" | cut -d' ' -f1)
if [[ -n $dev_record ]]; then
    grep -Fxq "Cargo artifact SHA-256: $digest" "$dev_record" || fail 'Binary differs from the Cargo artifact.'
    profile='Local development preview. Unoptimized Cargo dev profile for local testing only.'
    if grep -Fxq 'Signature=adhoc' <<< "$details"; then
        channel='Ad hoc signature. No Developer ID or notarization.'
    fi
fi
revision=$(git -C "$repo" rev-parse HEAD)
changes=$(git -C "$repo" status --porcelain --untracked-files=normal)
if [[ -n $changes ]]; then revision="$revision (modified checkout)"; fi
cp "$src"/{install.sh,README.md,demo.py,usage.py,propose.py,repair.py,repair_local.py,repair_line.py,sandbox_python.py,shipping.py,check_shipping.py} "$repo/LICENSE" "$dir/"
chmod 755 "$dir/install.sh" "$dir/demo.py"
cat > "$dir/BUILD.txt" <<INFO
Permagent Terminal $version
Platform: Apple silicon, macOS deployment target $minos
Signing: $channel
Build: $profile
Source: https://github.com/make-tuned-unit/permagent-runtime
Packaging revision: $revision
Binary SHA-256: $digest
INFO
if [[ -n $dev_record ]]; then
    cat "$dev_record" >> "$dir/BUILD.txt"
fi
(
    cd "$dir"
    shasum -a 256 permagent install.sh README.md LICENSE BUILD.txt demo.py usage.py propose.py repair.py repair_local.py repair_line.py sandbox_python.py shipping.py check_shipping.py > SHA256SUMS
    cd ..
    zip -q -X "$base.zip" "$base"/*
    shasum -a 256 "$base.zip" > "$base.zip.sha256"
    mv "$base.zip" "$base.zip.sha256" "$out/"
)
cat "$dir/BUILD.txt" "$out/$base.zip.sha256"

#!/bin/bash
# Build an Apple silicon development preview and publish only after smoke tests pass.
set -euo pipefail
unset CDPATH
fail() { printf 'preview: %s\n' "$*" >&2; exit 1; }
if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    printf 'Usage: %s [OUTPUT_DIR]\nBuild and test a local macOS arm64 preview offline. Default output: target/terminal-dev\n' "$0"
    exit 0
fi
[[ $# -le 1 && ${1:-default} != -* ]] || fail "usage: $0 [OUTPUT_DIR]"
[[ $(uname -sm) == 'Darwin arm64' && $EUID != 0 ]] || fail 'Use a native Apple silicon terminal without sudo.'
src=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$src/../.." && pwd -P)
dest=${1:-$repo/target/terminal-dev}
mkdir -p "$dest"
out=$(cd "$dest" && pwd -P)
stage=$(mktemp -d "$out/.dev-preview.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
cd "$repo"
"$src/test-install.sh"

# Keep Cargo's configured target directory and use its actual executable path.
# --message-format changes diagnostics only, so an existing matching build is reused.
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_INCREMENTAL=false
# Stripping this host proc-macro with debug=0 can misalign its Mach-O LINKEDIT.
# This override applies only to the build-time dylib, never to the CLI executable.
macro_config='profile.dev.package.sqlx-macros.strip="none"'
options=(-j 2 --locked --offline -p permagent-cli --bin permagent
         --no-default-features --features rustls-tls,disable-update)
cargo build --config "$macro_config" "${options[@]}" --message-format=json-render-diagnostics > "$stage/cargo.jsonl"
binary=$(/usr/bin/python3 -IB - "$stage" <<'PY'
import hashlib
import json
from pathlib import Path
import sys

stage = Path(sys.argv[1])
manifest = Path("crates/goose-cli/Cargo.toml").resolve()
with (stage / "cargo.jsonl").open() as stream:
    artifacts = [a for a in map(json.loads, stream)
                 if a["reason"] == "compiler-artifact" and a.get("executable")
                 and a["target"]["kind"] == ["bin"] and a["target"]["name"] == "permagent"
                 and Path(a["manifest_path"]).resolve() == manifest]
if len(artifacts) != 1:
    raise SystemExit("Expected exactly one Permagent CLI artifact from Cargo.")
artifact = artifacts[0]
features = sorted(artifact["features"])
if features != ["disable-update", "rustls-tls"]:
    raise SystemExit(f"Unexpected CLI features: {features}")
profile = artifact["profile"]
if (profile["test"] or not profile["debug_assertions"] or profile["opt_level"] != "0"
        or profile["debuginfo"] not in (None, 0)):
    raise SystemExit(f"Unexpected development profile: {profile}")
binary = Path(artifact["executable"])
digest = hashlib.sha256()
with binary.open("rb") as stream:
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(chunk)
(stage / "build.txt").write_text(
    f"Cargo artifact SHA-256: {digest.hexdigest()}\n"
    f"CLI features: {','.join(features)}\n"
    f"Cargo.lock SHA-256: {hashlib.sha256(Path('Cargo.lock').read_bytes()).hexdigest()}\n"
)
print(binary)
PY
)
{
    printf 'Toolchain: %s, %s\n' "$(rustc --version)" "$(cargo --version)"
    printf "Command: CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_INCREMENTAL=false cargo build --config '%s' %s\n" \
        "$macro_config" "${options[*]}"
} >> "$stage/build.txt"
"$src/package.sh" --dev "$binary" "$stage" "$stage/build.txt"
"$src/smoke.sh" --dev "$stage"
base=permagent-dev-macos-arm64.zip
mv "$stage/$base" "$stage/$base.sha256" "$out/"
printf '\nLocal development preview passed. Archive and checksum in %s\n' "$out"

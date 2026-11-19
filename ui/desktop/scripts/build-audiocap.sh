#!/usr/bin/env bash
# Build the meeting recorder's native helper (microphone + Core Audio process
# tap, protocol v2) and stage it for bundling. See src-tauri/audiocap/main.swift
# for the protocol and for why capture is a Swift binary rather than inline Rust.
#
# macOS only. On other platforms this is a deliberate no-op: the helper cannot
# exist there, `system_audio_available` returns false, and the meeting recorder
# offers what the platform has rather than a toggle that cannot work.
#
# NO STALE HELPER. Any helper already staged is removed before anything else
# happens: on the paths where this script does not build (not macOS, no swiftc)
# and before compiling, so a build that fails (compile, minimum-OS check,
# self-test, signing) leaves no helper at all rather than an old one. An old
# binary left in place would be bundled under a shell that speaks a newer
# protocol: the v1 helper ignores --sides, raises the Screen Recording prompt
# and prints file paths where the shell expects JSON. The binary is not tracked
# in git for the same reason.
#
# DEPLOYMENT TARGET. Built for macOS 13.0 explicitly. The microphone side works
# from 13.0; the system-audio side (process taps and their permission) needs
# 14.4 and is behind availability checks in the sources, so on 13.0 to 14.3 the
# helper records `--sides mic` and answers `--sides system|both` with exit 3.
# With no -target, swiftc builds for the SDK it runs on, and the installed
# helper came out `minos 26.0`: it would not launch on any older macOS. The
# built binary's minimum OS is checked below, so a wrong one fails the build.
#
# ARCHITECTURES. Every API used exists on both: arm64 and x86_64 slices are
# built and joined with lipo, and BOTH must build, so a universal app can never
# ship with a one-architecture helper by accident. To build one slice on
# purpose, say so: AUDIOCAP_ARCHS="arm64" (or "x86_64").
#
# SELF-TEST. The slice this machine can run is run with --self-test before the
# helper is staged (the logic, plus real Apple Lossless files
# written and read back in a temporary folder: no audio device, no permission, no network). A failing
# check fails the build.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_DIR="$ROOT/src-tauri/audiocap"
OUT="$SRC_DIR/permagent-audiocap"
MIN_MACOS="13.0"

if [[ "$(uname -s)" != "Darwin" ]]; then
  rm -f "$OUT"
  echo "[build-audiocap] not macOS — skipping the meeting recorder helper (any staged helper removed)"
  exit 0
fi

if ! command -v swiftc >/dev/null 2>&1; then
  # Not fatal: the app still builds and runs, just without native meeting
  # capture. Failing the whole desktop build over the capture helper on a
  # machine with no Swift toolchain would be a worse trade. But nothing old
  # may be left behind to be bundled in its place.
  rm -f "$OUT"
  echo "[build-audiocap] swiftc not found — skipping (no native meeting capture in this build; any staged helper removed)"
  exit 0
fi

shopt -s nullglob
SOURCES=("$SRC_DIR"/*.swift)
shopt -u nullglob
if [[ ${#SOURCES[@]} -eq 0 ]]; then
  echo "[build-audiocap] no Swift sources in $SRC_DIR" >&2
  exit 1
fi

# -swift-version 5: the sources are written for the Swift 5 language mode.
# Public frameworks only; nothing private is linked or opened at run time.
SWIFT_FLAGS=(
  -O
  -swift-version 5
  -framework AVFoundation
  -framework AudioToolbox
  -framework CoreAudio
  -framework CoreMedia
  -framework AppKit
)

# From here on either a new helper is staged or none is.
rm -f "$OUT"

HOST_ARCH="$(uname -m)"
ARCHS="${AUDIOCAP_ARCHS:-arm64 x86_64}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

SLICES=()
HOST_SLICE=""
for arch in $ARCHS; do
  case "$arch" in
    arm64|x86_64) ;;
    *) echo "[build-audiocap] unknown architecture: $arch" >&2; exit 1 ;;
  esac
  target="${arch}-apple-macos${MIN_MACOS}"
  echo "[build-audiocap] compiling ${#SOURCES[@]} files for $target"
  if ! swiftc "${SWIFT_FLAGS[@]}" -target "$target" -o "$WORK/permagent-audiocap.$arch" "${SOURCES[@]}"; then
    echo "[build-audiocap] the $arch slice failed to compile (to build without it on purpose, set AUDIOCAP_ARCHS)" >&2
    exit 1
  fi
  SLICES+=("$WORK/permagent-audiocap.$arch")
  if [[ "$arch" == "$HOST_ARCH" ]]; then
    HOST_SLICE="$WORK/permagent-audiocap.$arch"
  fi
done

if [[ ${#SLICES[@]} -eq 0 ]]; then
  echo "[build-audiocap] nothing was built" >&2
  exit 1
fi
if [[ ${#SLICES[@]} -gt 1 ]]; then
  lipo -create -output "$WORK/permagent-audiocap" "${SLICES[@]}"
else
  cp "${SLICES[0]}" "$WORK/permagent-audiocap"
fi

# Every slice must carry the intended minimum OS.
MINOS="$(otool -l "$WORK/permagent-audiocap" | awk '/LC_BUILD_VERSION/ {seen=1} seen && $1 == "minos" {print $2; seen=0}' | sort -u | tr '\n' ' ')"
if [[ "$MINOS" != "$MIN_MACOS " ]]; then
  echo "[build-audiocap] the helper's minimum OS is '${MINOS% }', expected $MIN_MACOS" >&2
  exit 1
fi

# The pure logic must pass before anything is staged.
if [[ -n "$HOST_SLICE" ]]; then
  echo "[build-audiocap] running --self-test ($HOST_ARCH)"
  if ! "$HOST_SLICE" --self-test; then
    echo "[build-audiocap] --self-test failed; nothing was staged" >&2
    exit 1
  fi
else
  echo "[build-audiocap] no $HOST_ARCH slice was built, so --self-test was not run here"
fi

mv -f "$WORK/permagent-audiocap" "$OUT"

# Ad-hoc sign so the binary is launchable from inside the bundle. A failure here
# is a failure of the build. The app's own signing pass must still re-sign the
# helper itself with the hardened runtime and the audio-input entitlement: a
# child process does not inherit the app's entitlements, and ad-hoc signing
# carries neither.
if ! codesign --force --sign - "$OUT"; then
  echo "[build-audiocap] ad-hoc signing failed" >&2
  rm -f "$OUT"
  exit 1
fi

echo "[build-audiocap] built $(du -h "$OUT" | cut -f1) (minos $MIN_MACOS; $(lipo -archs "$OUT")) → $OUT"

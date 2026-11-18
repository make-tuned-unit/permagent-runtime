#!/usr/bin/env bash
# Build the meeting recorder's native helper (microphone + Core Audio process
# tap, protocol v2) and stage it for bundling. See src-tauri/audiocap/main.swift
# for the protocol and for why capture is a Swift binary rather than inline Rust.
#
# macOS only. On other platforms this is a deliberate no-op: the helper cannot
# exist there, `system_audio_available` returns false, and the meeting recorder
# offers what the platform has rather than a toggle that cannot work.
#
# DEPLOYMENT TARGET. The helper is built for macOS 14.4 explicitly (process taps
# and their permission need 14.4). With no -target, swiftc builds for the SDK it
# runs on, and the installed helper came out `minos 26.0`: it would not launch
# on the macOS 14 and 15 machines the feature is meant for. The built binary's
# minimum OS is checked below, so a wrong one fails the build instead of shipping.
#
# ARCHITECTURES. Every API used exists on both: arm64 and x86_64 slices are
# built and joined with lipo. The slice for the machine doing the build must
# compile; if the other one cannot be built here it is left out with a warning.
# AUDIOCAP_ARCHS="arm64" (or "x86_64") builds one slice only.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_DIR="$ROOT/src-tauri/audiocap"
OUT="$SRC_DIR/permagent-audiocap"
MIN_MACOS="14.4"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "[build-audiocap] not macOS — skipping the meeting recorder helper"
  exit 0
fi

if ! command -v swiftc >/dev/null 2>&1; then
  # Not fatal: the app still builds and runs, just without native meeting
  # capture. Failing the whole desktop build over the capture helper on a
  # machine with no Swift toolchain would be a worse trade.
  echo "[build-audiocap] swiftc not found — skipping (no native meeting capture in this build)"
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

HOST_ARCH="$(uname -m)"
ARCHS="${AUDIOCAP_ARCHS:-arm64 x86_64}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

SLICES=()
for arch in $ARCHS; do
  case "$arch" in
    arm64|x86_64) ;;
    *) echo "[build-audiocap] unknown architecture: $arch" >&2; exit 1 ;;
  esac
  target="${arch}-apple-macos${MIN_MACOS}"
  echo "[build-audiocap] compiling ${#SOURCES[@]} files for $target"
  if swiftc "${SWIFT_FLAGS[@]}" -target "$target" -o "$WORK/permagent-audiocap.$arch" "${SOURCES[@]}"; then
    SLICES+=("$WORK/permagent-audiocap.$arch")
  elif [[ "$arch" == "$HOST_ARCH" ]]; then
    echo "[build-audiocap] the $arch slice failed to compile" >&2
    exit 1
  else
    echo "[build-audiocap] warning: the $arch slice could not be built here; shipping without it" >&2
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

mv -f "$WORK/permagent-audiocap" "$OUT"

# Ad-hoc sign so the binary is launchable from inside the bundle. The app's own
# signing pass must re-sign it with the hardened runtime and the audio-input
# entitlement (see the C1 hand-off notes): ad-hoc signing carries neither.
codesign --force --sign - "$OUT" >/dev/null 2>&1 || true

echo "[build-audiocap] built $(du -h "$OUT" | cut -f1) (minos $MIN_MACOS; $(lipo -archs "$OUT")) → $OUT"

#!/usr/bin/env bash
# One command: build the bundle, boot an ISOLATED hub on fixture data, shoot
# every surface in every theme, write <out>/index.html, stop the hub.
#
#   ui/command-center/scripts/glass-shots/run.sh <out-dir> [extra shots.mjs flags]
#   e.g.  run.sh ../../../../docs/design/glass-facelift-20261124/before
#         run.sh /tmp/after-$(git rev-parse --short HEAD) --only home,projects*
#   compare:  node contact.mjs <after-dir> <before-dir>   (writes compare.html)
#
# Flags (before the shots.mjs flags; they let several lanes run at once from
# separate worktrees without colliding):
#   --port N         hub port (default 3077; 3001 is refused). One port per lane:
#                    the daemon root, home, log and vite cache are all per port.
#   --out-dist DIR   where `vite build` writes the bundle (default
#                    ~/Developer/.permagent-glass-scratch/dist-<port>). Give each
#                    worktree its own, so builds never overwrite one another.
# Env: PERMAGENTD (daemon binary, default the 20261124 dogfood build),
#      GLASS_PORT (same as --port), SKIP_BUILD=1 (reuse the last bundle).
# Safety: refuses port 3001, uses env -i, a throwaway HOME and data root under
# ~/Developer/.permagent-glass-scratch/, never ~/.permagent.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"; CC="$(cd "$HERE/../.." && pwd)"
OUT="$(mkdir -p "${1:?out dir}" && cd "$1" && pwd)"; shift || true
PORT="${GLASS_PORT:-3077}"; OUT_DIST=""; PASS=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --port) PORT="${2:?--port needs a number}"; shift 2 ;;
    --out-dist) OUT_DIST="${2:?--out-dist needs a directory}"; shift 2 ;;
    *) PASS+=("$1"); shift ;;
  esac
done
[[ "$PORT" == "3001" ]] && { echo "refusing :3001"; exit 2; }
SCR="$HOME/Developer/.permagent-glass-scratch"; ROOT="$SCR/root-$PORT"; HOMEDIR="$SCR/home-$PORT"
BUILD="${OUT_DIST:-$SCR/dist-$PORT}"; mkdir -p "$BUILD"; BUILD="$(cd "$BUILD" && pwd)"
APP="${PERMAGENTD_APP:-$HOME/Developer/permagent-dogfood-builds/20261124-6d8768eaf/Permagent.app/Contents}"
DAEMON="${PERMAGENTD:-$APP/MacOS/permagentd}"
[[ -x "$DAEMON" ]] || { echo "daemon not found: $DAEMON (set PERMAGENTD)"; exit 2; }
if lsof -iTCP:"$PORT" -sTCP:LISTEN >/dev/null 2>&1; then echo "port $PORT busy; set GLASS_PORT"; exit 2; fi

if [[ -z "${SKIP_BUILD:-}" || ! -f "$BUILD/index.html" ]]; then
  (cd "$CC" && PERMAGENT_UI_CACHE_DIR="$SCR/vitecache-$PORT" npx vite build --outDir "$BUILD" --emptyOutDir >"$SCR/build-$PORT.log" 2>&1) || { tail -20 "$SCR/build-$PORT.log"; exit 1; }
fi
rm -rf "$ROOT" "$HOMEDIR"; mkdir -p "$ROOT" "$HOMEDIR"
env -i HOME="$HOMEDIR" PATH=/usr/bin:/bin PERMAGENT_PATH_ROOT="$ROOT" PERMAGENT_DISABLE_KEYRING=1 \
  PERMAGENT_UI_DIR="$BUILD" DYLD_FALLBACK_LIBRARY_PATH="$APP/Frameworks" RUST_LOG=warn \
  "$DAEMON" agent --host 127.0.0.1 --port "$PORT" >"$SCR/daemon-$PORT.log" 2>&1 &
DPID=$!; trap 'kill $DPID 2>/dev/null || true' EXIT
for _ in $(seq 1 90); do [[ -f "$ROOT/secrets/daemon_token.json" ]] && curl -fsS "http://127.0.0.1:$PORT/status" >/dev/null 2>&1 && break; sleep 1; done
TOK="$(python3 -c "import json;print(json.load(open('$ROOT/secrets/daemon_token.json'))['token'])")"
"$HERE/seed.sh" "$PORT" "$ROOT"
# Wizard surfaces stub /config/startup themselves; everything else needs setup done.
curl -fsS -X POST -H "Authorization: Bearer $TOK" -H 'Content-Type: application/json' \
  -d '{"key":"wizard_complete","value":true,"is_secret":false}' "http://127.0.0.1:$PORT/config/upsert" >/dev/null
# GLASS_SCRIPT=live.mjs runs the live-containers recorder (videos, states, idle proof) on the same isolated hub.
SCRIPT="${GLASS_SCRIPT:-shots.mjs}"
GLASS_SHA="$(git -C "$CC" rev-parse --short HEAD 2>/dev/null || true)" node "$HERE/$SCRIPT" --out "$OUT" --port "$PORT" --root "$ROOT" ${PASS[@]+"${PASS[@]}"}
[[ "$SCRIPT" == "shots.mjs" ]] && node "$HERE/contact.mjs" "$OUT" || true

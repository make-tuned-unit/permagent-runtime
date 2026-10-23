#!/usr/bin/env bash
set -euo pipefail

ROOT="${PERMAGENT_LAYA_HOME:-/Volumes/PermagentBuilds/permagent/local-models/laya}"
HERE="$(cd "$(dirname "$0")" && pwd)"
DEVICE="${PERMAGENT_LAYA_DEVICE:-mps}"
case "$DEVICE" in
  cpu|mps) ;;
  *) echo "PERMAGENT_LAYA_DEVICE must be cpu or mps (got: $DEVICE)" >&2; exit 2 ;;
esac
# Foreground launch only. This script does not daemonize or register an autostart service.
[[ -x "$ROOT/venv/bin/laya-serve" ]] || { echo "Laya environment missing; run scripts/local-laya/setup.sh" >&2; exit 2; }
[[ -f "$ROOT/manifest.json" ]] || { echo "Checkpoint manifest missing; run scripts/local-laya/setup.sh" >&2; exit 2; }

export PERMAGENT_LAYA_HOME="$ROOT"
export HF_HOME="$ROOT/cache/huggingface"
export HF_HUB_CACHE="$HF_HOME/hub"
export HF_HUB_OFFLINE=1
export TRANSFORMERS_OFFLINE=1
export LAYA_HOST=127.0.0.1
export LAYA_PORT="${LAYA_PORT:-8000}"
export LAYA_DEVICE="$DEVICE"
export LAYA_MODELS=english
export LAYA_DEFAULT_MODEL=english
export LAYA_PRELOAD=0
export LAYA_AUTO_TASK=0
export LAYA_MAX_LOADED=1
export LAYA_MAX_CONCURRENT=1
export LAYA_THREADS=2
export LAYA_EXTRA_MODELS="$("$ROOT/venv/bin/python" -c 'import json,os; print(json.dumps({"english":os.path.join(os.environ["PERMAGENT_LAYA_HOME"],"checkpoints","english")}))')"
export LAYA_SHA256_DIGESTS="$("$ROOT/venv/bin/python" - "$ROOT/manifest.json" <<'PY'
import json,sys
m=json.load(open(sys.argv[1]))
print(json.dumps({"english":{name:item["sha256"] for name,item in m["runtime_files"].items()}}))
PY
)"
"$ROOT/venv/bin/python" "$HERE/provision.py" --verify
exec "$ROOT/venv/bin/laya-serve"

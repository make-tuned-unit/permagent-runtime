#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
ROOT="${PERMAGENT_LAYA_HOME:-/Volumes/PermagentBuilds/permagent/local-models/laya}"
PYTHON_CANDIDATE="${PERMAGENT_LAYA_PYTHON:-/opt/homebrew/opt/python@3.12/bin/python3.12}"
mkdir -p "$ROOT/cache/uv" "$ROOT/cache/huggingface" "$ROOT/checkpoints" "$ROOT/logs"

export PERMAGENT_LAYA_HOME="$ROOT"
export UV_CACHE_DIR="$ROOT/cache/uv"
export HF_HOME="$ROOT/cache/huggingface"
export HF_HUB_CACHE="$HF_HOME/hub"

if [[ -x "$PYTHON_CANDIDATE" ]] && "$PYTHON_CANDIDATE" -c 'import platform,sys; assert sys.version_info[:2] == (3,12) and platform.mac_ver()[0]' >/dev/null 2>&1; then
  PYTHON="$PYTHON_CANDIDATE"
else
  PYTHON="$(uv python find 3.12)"
  echo "Using uv-managed Python 3.12 because the preferred interpreter is not accepted by uv: $PYTHON" >&2
fi

if [[ ! -x "$ROOT/venv/bin/python" ]]; then
  if [[ -e "$ROOT/venv" ]]; then
    STALE="$ROOT/venv.incomplete.$(date +%Y%m%d%H%M%S)"
    echo "Preserving incomplete virtual environment at $ROOT/venv as $STALE"
    mv "$ROOT/venv" "$STALE"
  fi
  uv venv --python "$PYTHON" "$ROOT/venv"
else
  "$ROOT/venv/bin/python" -c 'import sys; assert sys.version_info[:2] == (3,12), "existing Laya venv is not Python 3.12"'
  echo "Reusing existing Python 3.12 environment at $ROOT/venv"
fi
uv pip sync --python "$ROOT/venv/bin/python" "$HERE/requirements.lock" 2>&1 | tee "$ROOT/logs/package-install.log"
"$ROOT/venv/bin/python" -c 'import laya,torch,transformers; print("package import ok; torch", torch.__version__, "transformers", transformers.__version__)'
"$ROOT/venv/bin/python" "$HERE/provision.py" --fetch 2>&1 | tee "$ROOT/logs/checkpoint-provision.log"

LOCK_SHA="$(shasum -a 256 "$HERE/requirements.lock" | awk '{print $1}')"
"$ROOT/venv/bin/python" - "$ROOT/environment.json" "$LOCK_SHA" "$(uv --version)" "$ROOT/venv" <<'PY'
import json,platform,sys
from pathlib import Path
record={
    "schema_version":1,
    "lock_sha256":sys.argv[2],
    "uv_version":sys.argv[3],
    "venv":sys.argv[4],
    "python_executable":sys.executable,
    "python_version":platform.python_version(),
}
Path(sys.argv[1]).write_text(json.dumps(record,indent=2,sort_keys=True)+"\n")
PY
echo "Provisioned package environment and pinned checkpoint under $ROOT"

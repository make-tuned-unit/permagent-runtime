#!/usr/bin/env bash
set -euo pipefail

ROOT="${PERMAGENT_LAYA_HOME:-/Volumes/PermagentBuilds/permagent/local-models/laya}"
HERE="$(cd "$(dirname "$0")" && pwd)"
if [[ ! -x "$ROOT/venv/bin/python" ]]; then
  echo "Laya Python environment is not provisioned at $ROOT/venv"
  exit 1
fi
"$ROOT/venv/bin/python" - "$ROOT/environment.json" "$HERE/requirements.lock" <<'PY'
import hashlib,json,sys
from pathlib import Path
env=json.loads(Path(sys.argv[1]).read_text())
digest=hashlib.sha256(Path(sys.argv[2]).read_bytes()).hexdigest()
if env["lock_sha256"] != digest:
    raise SystemExit("requirements.lock differs from provisioned environment.json")
print("Python:", env["python_executable"])
print("Python version:", env["python_version"])
print("uv:", env["uv_version"])
print("Lock SHA-256:", digest)
PY
export PERMAGENT_LAYA_HOME="$ROOT"
"$ROOT/venv/bin/python" "$HERE/provision.py" --verify
if curl --silent --show-error --fail --max-time 2 "http://127.0.0.1:${LAYA_PORT:-8000}/health" > /tmp/permagent-laya-health.json 2>/dev/null; then
  echo "Loopback server health:"
  cat /tmp/permagent-laya-health.json
  echo
else
  echo "Loopback server is not running (no inference performed)."
fi

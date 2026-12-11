#!/bin/sh
# Fixed, local-only entry point for the bounded synthetic two-rank fixture.
set -eu

if [ "$#" -ne 0 ]; then
  echo "usage: $0 (no arguments accepted; workload and bounds are fixed)" >&2
  exit 2
fi

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(CDPATH= cd -- "$script_dir/../../.." && pwd)
mlx_launcher=$(command -v mlx.launch || true)
if [ -z "$mlx_launcher" ]; then
  echo "mlx.launch is required on PATH" >&2
  exit 127
fi
mlx_python=$("$mlx_launcher" --print-python)
cd "$repo_root"
exec "$mlx_launcher" \
  --hosts 127.0.0.1 \
  --repeat-hosts 2 \
  --backend ring \
  --starting-port 36720 \
  --cwd "$repo_root" \
  --python "$mlx_python" \
  -- docs/research/mesh-split-bench/split_transformer.py \
  --prompt-len 8 \
  --decode-tokens 8 \
  --repeats 5 \
  --batches 1 4

#!/usr/bin/env bash
# Build just the terminal client and propagate Cargo's exit status.
set -euo pipefail
cd "$(dirname "$0")"
exec cargo build --locked --release -p permagent-cli --bin permagent "$@"

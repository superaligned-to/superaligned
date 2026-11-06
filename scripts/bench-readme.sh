#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"
export CARGO_INCREMENTAL=0

if [ -z "${SKIP_BUILD:-}" ]; then
  cargo build --release --locked -p memory-cli -p memory-bench
fi

if [ ! -d apps/server/node_modules ]; then
  pnpm install --frozen-lockfile --ignore-scripts --filter ./apps/server
fi

exec python3 scripts/bench-readme.py "$@"

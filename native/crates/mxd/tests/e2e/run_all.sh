#!/bin/bash
# Runs the live end-to-end scenarios against the real multiplexd and the
# real mx-agent sidecar (claude-haiku-5-5, tiny prompts: a few cents per run).
# Build first: cargo build -p mxd (or --release with MXD_PROFILE=release) and
# (cd sidecar && bun run build).
set -u
cd "$(dirname "$0")"
rc=0
for s in live_pr.py live_basic.py live_flows.py live_parallel.py live_steer_race.py; do
  echo "==> $s"
  python3 "$s" || rc=1
done
echo "==> live_cloud.ts"
bun live_cloud.ts || rc=1
exit $rc

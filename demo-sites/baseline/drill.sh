#!/usr/bin/env bash
# The Order desk baseline drill: record the suite on 1.0, run it unchanged on 1.1, then score
# how each written-down change (CHANGES.md) was caught. Run from anywhere; needs Chrome or Edge.
#
#   demo-sites/baseline/drill.sh            # output in target/order-desk-drill
#   OUT=/tmp/drill CHANNEL=msedge demo-sites/baseline/drill.sh
#
# Ports 8110 and 8111 by default (P10, P11). Made-up data only.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT=${OUT:-target/order-desk-drill}
P10=${P10:-8110}
P11=${P11:-8111}
BIN=${CARGO_TARGET_DIR:-target}/release/examples
CHANNEL_ARGS=()
if [ -n "${CHANNEL:-}" ]; then CHANNEL_ARGS=(--channel "$CHANNEL"); fi

# start clean: the drill's own folder only
if [ -d "$OUT" ]; then rm -rf -- "$OUT"; fi
mkdir -p "$OUT"

cargo build --release --example demo_server --example order_desk_score
cargo build --release -p pneumatic-runner --example order_desk

"$BIN/demo_server" "127.0.0.1:$P10" --order-desk v1.0 & S10=$!
"$BIN/demo_server" "127.0.0.1:$P11" --order-desk v1.1 & S11=$!
trap 'kill $S10 $S11 2>/dev/null || true' EXIT
sleep 1

export PNEUMATIC_ORDER_DESK_DIR="$OUT" PNEUMATIC_SNAPSHOT_DIR="$OUT/screenshots"
COMMON=(--fingerprints "$OUT/fingerprints.json" --heal-approvals "$OUT/heal-approvals.json"
        --sources pneumatic_test/examples "${CHANNEL_ARGS[@]}")

echo "== pass 1: record on Order desk 1.0"
PNEUMATIC_ORDER_DESK=record "$BIN/order_desk" --base-url "http://127.0.0.1:$P10" \
  --self-heal --features-record "$OUT/features.json" --update-snapshots \
  --output "$OUT/v1.0" --json "$OUT/v1.0/results.json" "${COMMON[@]}"

echo "== pass 2: the same tests on Order desk 1.1 (failures expected)"
PNEUMATIC_ORDER_DESK=compare "$BIN/order_desk" --base-url "http://127.0.0.1:$P11" \
  --self-heal --redesign --features "$OUT/features.json" --heal-auto-accept 0.9 \
  --output "$OUT/v1.1" --json "$OUT/v1.1/results.json" "${COMMON[@]}" || true

echo "== score"
"$BIN/order_desk_score" demo-sites/baseline/changes.json "$OUT/v1.1" --grid-dir "$OUT/grid"

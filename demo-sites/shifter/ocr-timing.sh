#!/usr/bin/env bash
# The same timing run as ocr-timing.ps1, for Git Bash or WSL calling Windows builds. The OCR
# engine is Windows', so on Linux or macOS every test reports itself skipped.
#
#   demo-sites/shifter/ocr-timing.sh [rounds]
set -euo pipefail
cd "$(dirname "$0")/../.."
out=target/ocr-timing
port=${PORT:-8120}
rounds=${1:-15}
target=${CARGO_TARGET_DIR:-target}
rm -rf -- ./target/ocr-timing
mkdir -p "$out"
cargo build --release --example demo_server
cargo build --release -p pneumatic-runner --example ocr_shifter
"$target/release/examples/demo_server" "127.0.0.1:$port" &
server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
sleep 1
PNEUMATIC_SHIFTER_ROUNDS=$rounds "$target/release/examples/ocr_shifter" \
  --base-url "http://127.0.0.1:$port" --workers 1 --grep ocr_before_and_after --output "$out"
find "$out" -name ocr-shifter-report.md -print

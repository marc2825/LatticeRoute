#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
output=${AUDIT_OUT:-"$repo/audit/results"}
python=${AUDIT_PYTHON:-python3}
mkdir -p "$output"
output=$(cd -- "$output" && pwd)
work=$(mktemp -d "$output/market.XXXXXX")/data
cd "$repo"

cargo build --locked --release --target-dir "$repo/target" \
    -p latticeroute-cli -p rv_audit --bin latticeroute --bin rv_market
"$python" audit/market_experiment.py prepare "$work"
"$repo/target/release/rv_market" "$work/cases.json" > "$work/native.jsonl"
"$python" -m latticeroute.cli pack "$work/suite" "$work"/instances/*.json > "$work/suite-summary.json"
"$python" -m latticeroute.cli run "$work/suite" "$work/run" \
    --solver market-direct '["target/release/latticeroute","solve","--solver","market-direct"]' \
    --time-ms 2000 --jobs 1 > "$work/run-summary.json"
"$python" audit/market_experiment.py report "$work" > "$work/summary.json"
printf 'Market replay and benchmark results saved under %s\n' "$work"

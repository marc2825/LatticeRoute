#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
output=${AUDIT_OUT:-"$repo/audit/results"}/costs
mkdir -p "$output"
output=$(cd -- "$output" && pwd)
cd "$repo"

python3 audit/cost_experiment.py prepare "$output"
cargo build --locked --release --target-dir "$repo/target" -p rv_audit --features dual --bin rv_costs
for name in small scale_100 scale_1000 scale_10000 historical; do
    /usr/bin/time -f '%M' -o "$output/$name.rss" \
        "$repo/target/release/rv_costs" "$output/$name.json" > "$output/$name.jsonl"
done
python3 audit/cost_experiment.py report "$output" > "$output/summary.json"
printf 'Execution-cost results saved under %s\n' "$output"

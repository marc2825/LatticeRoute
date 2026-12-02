# Reproducing the benchmarks

Build the local wheel and release CLI from the [quick start](../README.md#quick-start). Run the commands here from the repository root on Linux with GNU time. The public audit uses deterministic synthetic exchange fixtures and selected Ethereum records. The phase reports describe measurements from the development version. [Fixture sources](snapshots/README.md) · [Publication scope](../docs/publication.md)

```bash
export PYTHONPATH="$PWD/audit:$PWD/audit/snapshots"
```

## RouteViz regression and dual comparisons

The native regressions reproduce the Split-FW input overspend and the missing PRIME allocations. Run the pinned baseline and the Rust dual solver through the same independent judge to compare them on a synthetic suite. The phase reports retain the earlier independent SciPy and CVXPY comparisons.

```bash
cargo test --locked -p latticeroute --all-features --test routeviz --test dual
work=$(mktemp -d)
.venv/bin/latticeroute-bench generate "$work/suite" --count 6 --standard --objective swap_exact --seed 42
.venv/bin/latticeroute-bench run "$work/suite" "$work/run" \
    --solver dual '["target/release/latticeroute","solve","--solver","dual"]' \
    --solver split-fw '["target/release/latticeroute","solve","--solver","routeviz-split-fw"]'
.venv/bin/latticeroute-bench compare "$work/run" dual "$work/run" split-fw
```

## Execution-cost optimization

```bash
audit/reproduce_costs.sh
```

This Rust and Python 3 experiment uses the saved historical market fixtures and three deterministic synthetic scales. It compares the cost-aware search, the same search with gas and fixed charges disabled and applied during replay, and the Phase 1 plan where its ordered swaps can be grouped into routes. The small cases also have exhaustive integer references. The records include failures, verified gross and net values, LP and execution charges, route and pool counts, upper bounds, and separate solve, plan and verification timings. Results go to `audit/results/costs/`. Set `AUDIT_OUT` to write them elsewhere.

- [Historical snapshot provenance and recapture](snapshots/README.md)
- [Phase 2 results](../docs/phase2.md)

## Solver subprocess experiments

The Phase 3 benchmark runner accepts generated cases and archived snapshots in the same versioned format. It records independently judged results, per-process timing and RSS, and paired comparisons. [Setup and reproduction](../docs/phase3.md) · [Recorded summary](recorded/phase3-summary.json)

## Mixed markets and concentrated liquidity

```bash
AUDIT_PYTHON="$PWD/.venv/bin/python" audit/reproduce_market.sh
```

Use the installed local wheel from the Phase 3 build instructions. The experiment applies the archived market delta, checks the replay against 32 QuoterV2 responses, and runs a paired comparison of the historical liquidity distribution and a flat-liquidity control. It saves in-process Rust timings and one-process-per-case results from `latticeroute-bench`. [Phase 4 verification](../docs/phase4.md) · [Recorded summary](recorded/phase4-summary.json)

## Mixed route search and snapshot reuse

```bash
cargo build --locked --release -p latticeroute-cli
.venv/bin/python audit/search_experiment.py audit/results/phase5
```

Use the current wheel and a fresh output directory. The experiment compares three solvers on archived markets and synthetic cases up to 10,000 pools. It also enumerates small split routes and exercises both the archived change and a one-pool change with a frozen market. The logs preserve timed solver runs, independent judgments, exact optima for the small cases, warm-cache statistics, and rollback results. [Phase 5 verification](../docs/phase5.md) · [Recorded summary](recorded/phase5-summary.json)

## Block following and mixed order books

```bash
cargo build --locked --release -p latticeroute-cli
.venv/bin/python audit/follow_experiment.py
.venv/bin/python audit/orderbook_experiment.py audit/results/phase6
```

Use the current wheel and a fresh output directory. The first script replays the eight archived Ethereum updates and verifies each full-state digest. The second independently reconstructs fills from a synthetic fixture in the Kraken depth format with rational arithmetic, tests a book update and its inverse, and exhaustively scores the small cases. Its suite uses the same independent judge, per-process deadline, peak RSS, solver time and separate verification time for all three solvers. The result files preserve pool and route counts, the settled amounts, fees, execution charges, upper bounds and failure statuses. Timings and the digest of the run log vary across runs. [Phase 6 verification](../docs/phase6.md) · [Recorded summary](recorded/phase6-summary.json)

The live acquisition check uses public HTTPS archive calls. `--capture` reads the two checkpoints and eight consecutive updates, comparing each update with a full read before emitting a replacement archive. Run it with `--rpc` if the default archive endpoint is unavailable. The fixed input data, hashes, and block selection are in the snapshot records. [Fixture provenance](snapshots/README.md#ethereum-block-stream)

```bash
.venv/bin/python audit/follow_experiment.py --capture > /tmp/ethereum-stream.json
cmp /tmp/ethereum-stream.json audit/snapshots/ethereum-stream-20240113.json
```

## Checkpoint recovery and sequenced order books

```bash
cargo build --locked --release -p latticeroute-cli
.venv/bin/python audit/reorg_experiment.py
.venv/bin/python audit/stream_experiment.py audit/results/phase7
```

Use the current local wheel and a fresh output directory. The fork experiment restores inverse history and checks convergence to the archived canonical market. The source provides real fork identifiers and canonical states and marks the simulated orphan market explicitly. The book experiment compares two synthetic subscriptions with overlapping sequences, drops a captured frame to exercise recovery, and checks integer fills against exact rational arithmetic. It records warm and cold runs at four quote budgets and subprocess comparisons at 10 ms and 2,000 ms. [Phase 7 verification](../docs/phase7.md) · [Recorded summary](recorded/phase7-summary.json)

To repeat the read-only acquisition, run the commands below with Node.js 24 or a compatible runtime that includes `WebSocket`. A fresh book capture contains new time-dependent values. The fork capture needs an archive RPC supporting historical block-hash calls. [Capture provenance](snapshots/README.md#observed-ethereum-fork)

```bash
node audit/snapshots/capture_okx.mjs ETH-USDT > /tmp/okx-eth.json
node audit/snapshots/capture_okx.mjs SOL-USDT > /tmp/okx-sol.json
.venv/bin/python audit/reorg_experiment.py --capture > /tmp/ethereum-fork.json
```

## Prediction settlement and live market replay

```bash
cargo build --locked --release -p latticeroute-cli
.venv/bin/python audit/phase8_experiment.py audit/results/phase8
.venv/bin/python audit/live_replay.py replay
```

Use the current wheel and a fresh output directory. The prediction experiment compares integer lot enumeration and a one-lot policy over the same bounded plan family, then checks both against the independent judge. The routing comparison gives two successive searches a combined quote budget and compares them with a cold search under the same cap. The log contains per-process deadlines, independently verified scores, execution charges, and separate search and judge timings. [Phase 8 verification](../docs/phase8.md) · [Recorded summary](recorded/phase8-summary.json)

The following read-only commands reproduce a historical block range with per-block deltas and check the start and end of the published recording at two RPCs. The follower can also record from the current tip in `--poll` mode. Begin the log with a full checkpoint and keep both branches' records when a reorganization occurs. [Fixture provenance](snapshots/README.md#ethereum-live-recording)

```bash
.venv/bin/python audit/snapshots/follow_eth.py 26542765 --to-block 26542801 \
    --batch 1 --verify-every 6 --record-deltas > /tmp/ethereum-live.jsonl
.venv/bin/python audit/live_replay.py pack /tmp/ethereum-live.jsonl /tmp/ethereum-live.json.gz \
    --provider https://eth.drpc.org
.venv/bin/python audit/live_replay.py verify-rpc \
    --rpc https://eth.drpc.org --rpc https://ethereum-rpc.publicnode.com
```

## Complete-set proposals, cooperative deadlines, and resubscription

```bash
cargo build --locked --release -p latticeroute-cli
.venv/bin/python audit/phase9_experiment.py audit/results/phase9
.venv/bin/python audit/snapshots/follow_okx.py --max-future-ms 1500
```

Use the current wheel and a fresh output directory. The prediction benchmark independently enumerates whole-lot quantities for each synthetic case. The deadline benchmark checks every returned candidate with the common judge and preserves the number of no-candidate results and hard process timeouts. The reconnect replay validates both exchange timestamp skew and the receive clock. [Phase 9 verification](../docs/phase9.md) · [Recorded summary](recorded/phase9-summary.json)

The first command below normalizes the synthetic prediction books offline. Pass `--capture MARKET_ID ...` to fetch fee-free binary books from Polymarket instead. Its batch `POST /books` is a market-data query. The other commands use public data. The OKX recorder sends subscriptions and heartbeats, and `--test-disconnect-after N` closes the first connection after `N` book updates to exercise automatic resubscription. Fresh captures will have different data. [Fixture provenance](snapshots/README.md#polymarket-binary-order-books)

```bash
python3 audit/snapshots/prediction_books.py > /tmp/synthetic-prediction-books.json
node audit/snapshots/follow_okx.mjs --seconds 14 --test-disconnect-after 16 > /tmp/okx-reconnect.jsonl
.venv/bin/python audit/live_replay.py verify-rpc audit/snapshots/ethereum-live-phase9-20261202.json.gz \
    --rpc https://ethereum-rpc.publicnode.com --rpc https://eth.drpc.org
```

## Cold deadlines, price-sensitive fee scenarios, and RPC comparison

Use the current local wheel and CLI. If you have a Phase 9 binary, pass it with `--baseline-cli` to compare the same inputs and deadlines. Each input runs in a fresh solver process. The experiment also runs the independent complete-set enumerator for all fee scenarios. [Phase 10 verification](../docs/phase10.md) · [Recorded summary](recorded/phase10-summary.json)

```bash
export PYTHONPATH="$PWD/audit:$PWD/audit/snapshots"
cargo build --locked --release -p latticeroute-cli
.venv/bin/python audit/phase10_experiment.py audit/results/phase10

fixture=audit/snapshots/ethereum-live-phase10-20261203.json.gz
.venv/bin/python audit/live_replay.py replay "$fixture"
.venv/bin/python audit/live_replay.py verify-rpc "$fixture" \
    --rpc https://ethereum-rpc.publicnode.com
.venv/bin/python audit/live_replay.py observe-rpc --samples 24 --interval 20 \
    --rpc https://ethereum-rpc.publicnode.com --rpc https://eth.drpc.org
```

Add `--rpc` to verify both archived blocks with another provider. Full-state verification reads pool state one request at a time per provider. Public endpoints may throttle or reject historical reads.

For a fresh public book observation, record 65 seconds with one injected disconnect and replay the compressed JSON Lines at the two future-clock tolerances. The market messages and timings depend on capture time. [OKX public feed](https://www.okx.com/docs-v5/en/)

```bash
mkdir -p audit/results
node audit/snapshots/follow_okx.mjs --seconds 65 --test-disconnect-after 16 \
    | gzip -n > audit/results/phase10-okx.jsonl.gz
.venv/bin/python audit/snapshots/follow_okx.py audit/results/phase10-okx.jsonl.gz --max-future-ms 250
.venv/bin/python audit/snapshots/follow_okx.py audit/results/phase10-okx.jsonl.gz --max-future-ms 1500
```

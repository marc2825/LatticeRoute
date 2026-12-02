# LatticeRoute

LatticeRoute is a Rust library for trade routing and arbitrage over market snapshots. It replays ordered integer swaps and scores candidates using the resulting balances.

## Quick start

The verification workflow uses Rust 1.95.0 and CPython 3.10 and 3.12 on Linux. The Rust library builds from this checkout with the vendored RouteViz dependency. Build and run the integer replay example with Cargo.

```bash
cargo test --locked --workspace --all-features
cargo run --locked --example replay
```

To solve and independently judge a synthetic instance with the CLI, first build the local Python wheel and the CLI. The wheel also exposes the same solver and judge through `latticeroute.solve` and `latticeroute.judge`. [Python and benchmark setup](docs/phase3.md#インストールとapi)

```bash
python3 -m venv .venv
.venv/bin/python -m pip install maturin==1.10.2
.venv/bin/maturin build --locked --release --compatibility linux -i .venv/bin/python
.venv/bin/python -m pip install --no-deps target/wheels/latticeroute-*.whl
cargo build --locked --release -p latticeroute-cli

demo=$(mktemp -d)
.venv/bin/latticeroute-bench generate "$demo/suite" --count 1 --objective swap_exact --seed 42
case_file="$demo/suite/instances/0000.json"
target/release/latticeroute solve --solver hybrid --input "$case_file" > "$demo/submission.json"
target/release/latticeroute judge "$case_file" "$demo/submission.json"
```

## Library and tools

Call `evaluate(&problem, &plan)` to obtain the settled output or signed arbitrage profit, updated reserves and balances, fee totals by token, and the number of distinct pools used. The optional `routeviz-baseline` feature exposes six routing algorithms and an arbitrage scan through the same evaluator.

With the optional `dual` feature, `solve_dual` computes a numerical upper estimate for the continuous relaxation. `solve` also builds and verifies an integer plan when possible. The timings distinguish the dual calculation, plan construction, and verification.

```bash
cargo run --locked --features dual --example optimize
```

The `costs` module applies gas, fixed charges and execution limits to ordered routes. `evaluate_costed` verifies and scores a plan. `solve_exact` enumerates small instances with a node budget, and the `dual` feature adds `solve_hybrid` for larger markets.

The Rust `protocol` module, `latticeroute` CLI, and local Python package share the same versioned problem and submission format. `latticeroute-bench` runs built-in and external solvers under per-case deadlines and saves independently verified results for paired comparison.

The `market` module replays mixed routes through constant-product pools, concentrated-liquidity pools, and aggregated limit-order books, with the same execution cost and wallet checks. Revision-checked snapshots support reserve, tick, and order-book depth updates. Archived Ethereum states and synthetic exchange books provide reproducible test data.

The `prediction` problem kind independently replays swaps, complete-set splits and merges, and resolved redemptions on one wallet. It accounts for collateral, per-outcome outstanding claims, rounding, and prefunded execution costs. `prediction-complete-set` scans price levels when each outcome has one fee-free, common-lot book. Rust, Python, and the CLI share the format with subprocess solvers.

`market-search` proposes split routes and funded arbitrage for mixed markets. `market-adaptive` uses the direct or constant-product solver where applicable. The Rust and Python market search sessions reuse valid quotes across snapshot deltas and retain a previously verified candidate across consecutive solves of the same request and revision. Open `web/dist/index.html` in a browser to inspect swap and route judgment files locally.

Rust `MarketSearch::solve_until`, Python `MarketSearch.solve_for`, and the CLI's `--time-limit-ms` run mixed search in stages. A cooperative deadline returns the best candidate verified before the cutoff, if one exists. Add `--timings` to the CLI command to record input, setup, search, replay, and output times on stderr.

Python's `latticeroute.follow.MarketTracker` follows parent-linked market revisions from a `BlockSource` and can recover from chain reorganizations within its retained history. It saves and restores the market and inverse updates in a local checkpoint. The read-only Ethereum adapter under `audit/snapshots/` supports backup RPCs and optional full-state verification. Python's `latticeroute.depth.DepthFeed` validates sequence-linked order-book updates, disables access after a gap, and resumes with a full snapshot.

- [Problem and trade plan format](docs/format.md)
- [Audit and benchmark reproduction](audit/README.md)
- [Phase 0 verification](docs/phase0.md)
- [Phase 1 optimization and verification](docs/phase1.md)
- [Phase 2 execution costs and comparison](docs/phase2.md)
- [Phase 3 Python API, CLI, and reproducible solver experiments](docs/phase3.md)
- [Phase 4 concentrated liquidity and historical market replay](docs/phase4.md)
- [Phase 5 mixed routing, snapshot reuse, and the local visualizer](docs/phase5.md)
- [Phase 6 block following and mixed order-book routing](docs/phase6.md)
- [Phase 7 checkpoint recovery and sequenced order books](docs/phase7.md)
- [Phase 8 prediction settlement, retained candidates, and live replay](docs/phase8.md)
- [Phase 9 complete-set proposals, deadlines, and feed recovery](docs/phase9.md)
- [Phase 10 cold-start profiling, fee scenarios, and RPC comparison](docs/phase10.md)
- [Development roadmap](ROADMAP.md)
- [Source and license records](PROVENANCE.md)
- [Contributing](CONTRIBUTING.md)
- [Publication review](docs/publication.md)

LatticeRoute uses the MIT license. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

# LatticeRoute

English | [日本語](README.ja.md)

[![Verification](https://github.com/marc2825/LatticeRoute/actions/workflows/ci.yml/badge.svg)](https://github.com/marc2825/LatticeRoute/actions/workflows/ci.yml)

LatticeRoute is a Rust library for trade routing and arbitrage over market snapshots. A solver proposes an ordered plan of integer swaps. An independent evaluator replays the plan on the snapshot and scores it from the resulting balances. A plan that overspends, leaves an intermediate balance, misses a minimum output, or overflows a 256-bit amount is rejected without a score.

LatticeRoute is research software for offline experiments. Its adapters read public market data, but it holds no keys, signs no transactions, and submits no orders. Scores describe the supplied snapshot and cost model, not live execution.

## Features

- Integer replay for constant-product pools, concentrated-liquidity pools with Uniswap v3 arithmetic, aggregated limit-order books, and single-condition prediction-market complete sets.
- Execution costs, including gas, fixed charges, prefunded fees, and limits on routes, pools, and hops.
- Solvers for exhaustive search on small instances, cost-aware beam search, mixed-market search with cooperative deadlines and warm starts, and a dual decomposition upper estimate.
- Six routing algorithms and an arbitrage scan from the vendored RouteViz as baselines, scored by the same evaluator.
- One versioned JSON protocol for the Rust API, the `latticeroute` CLI, the Python package, and subprocess solvers in any language.
- A benchmark runner with per-case deadlines, peak RSS, and paired comparison of independently judged results.
- Revision-checked snapshot deltas, Ethereum block following with reorganization rollback, and sequence-checked order-book feeds.
- A local browser view for inspecting routes and judgments.

Each model was checked against an independent reference, such as Uniswap QuoterV2 responses, SciPy and CVXPY, exact rational arithmetic, or exhaustive integer enumeration. [Verification and limitations](docs/verification.md)

## Quick start

The verification workflow uses Rust 1.95.0 and CPython 3.10 and 3.12 on Linux. The Rust library builds from this checkout with the vendored RouteViz dependency.

```bash
cargo test --locked --workspace --all-features
cargo run --locked --example replay
cargo run --locked --features dual --example optimize
```

To solve and independently judge a synthetic instance, build the local Python wheel and the CLI. [Python guide](docs/python.md#installation)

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

The judgment has status `verified` with a signed score and the integer evaluation, `rejected` with a reason, or `no_candidate`.

## Usage

### Rust

Call `evaluate(&problem, &plan)` to obtain the settled output or signed arbitrage profit, updated reserves and balances, fee totals by token, and the number of distinct pools used. The crate documentation has a complete example. Run `cargo doc --open` to view it.

- `costs` applies gas, fixed charges, and route limits to ordered routes. `evaluate_costed` scores a plan, and `solve_exact` enumerates small instances with a node budget.
- `market` replays mixed routes through constant-product pools, concentrated-liquidity pools, and order books, with the same execution cost and wallet checks. `MarketSearch` reuses valid quotes across snapshot deltas and keeps the last verified candidate for the same request and revision. `MarketSearch::solve_until` returns the best candidate verified before a cooperative deadline.
- `prediction` replays swaps, complete-set splits and merges, and resolved redemptions on one wallet, with collateral and outstanding-claim accounting.
- `protocol` defines the versioned instance and submission types, the built-in solvers, and `judge`.
- The `dual` feature adds `dual::solve_dual`, a numerical upper estimate for the continuous relaxation, and `dual::solve`, which also builds and verifies an integer plan when possible. It also enables `costs::solve_hybrid` for larger cost-aware markets. The `routeviz-baseline` feature adds the RouteViz baselines.

### CLI

```bash
target/release/latticeroute solvers
target/release/latticeroute solve --solver market-search --time-limit-ms 12 --timings --input instance.json > submission.json
target/release/latticeroute judge instance.json submission.json
target/release/latticeroute bound instance.json
target/release/latticeroute market-diff before.json after.json > delta.json
target/release/latticeroute market-apply before.json delta.json > applied.json
```

`--timings` writes input, setup, search, replay, and output times to stderr as JSON.

### Python

```python
import latticeroute

instance = latticeroute.generate(42, tokens=12, objective="swap_exact")
submission = latticeroute.solve(instance, "hybrid")
verdict = latticeroute.judge(instance, submission)
bound = latticeroute.upper_bound(instance)
```

`latticeroute.MarketSearch` keeps a market session across revisions, and `solve_for` runs it with a deadline. `latticeroute.follow.MarketTracker` follows parent-linked revisions from a `BlockSource`, rolls back reorganizations within its retained history, and saves checkpoints. `latticeroute.depth.DepthFeed` applies sequence-linked order-book updates, disables the book after a gap, and resumes from a full snapshot. [Python guide](docs/python.md)

### Built-in solvers

The CLI and the Python package include every solver. In the Rust crate, the `dual` and `routeviz-baseline` features enable the solvers marked below.

| Solver | Problem kind | Approach |
| --- | --- | --- |
| `exact` | `costed` | Exhaustive search over routes and integer amounts for small instances, with a node limit |
| `hybrid` (`dual`) | `costed` | Dual-guided candidate routes, cost pruning, and beam search |
| `gross-first` (`dual`) | `costed` | `hybrid` with costs ignored while building candidates, as a comparison |
| `dual` (`dual`) | `standard` | Integer plan from the dual decomposition |
| `routeviz-dijkstra`, `routeviz-bellman-ford`, `routeviz-amount-aware`, `routeviz-split-dp`, `routeviz-split-fw`, `routeviz-prime` (`routeviz-baseline`) | `standard` swap | RouteViz routing baselines |
| `routeviz-arbitrage-scan` (`routeviz-baseline`) | `standard` arbitrage | RouteViz arbitrage scan |
| `market-direct` | `market` | The best single pool |
| `market-search` | `market` | Split routes and funded arbitrage across mixed pools, with an optional deadline |
| `market-adaptive` | `market` | Direct search, `hybrid` on constant-product markets, or mixed search, depending on the request and market |
| `prediction-complete-set` | `prediction` | Buy-and-merge or split-and-sell over fee-free books with a common lot |

### External solvers and benchmarks

A subprocess solver reads one instance from stdin and writes one submission to stdout. The submission carries the protocol version and the proposed plan, never a score. [Protocol](docs/format.md#protocol-v1) · [Example solver](examples/solvers/direct.py)

`latticeroute-bench` generates suites, runs built-in and external solvers under per-case deadlines, and compares the independently judged scores of paired runs. [Benchmark guide](docs/benchmarks.md)

### Visualizer

Open `web/dist/index.html` in a browser to inspect a bundled example, or load an instance, submission, and judgment. Files are processed locally in the browser.

## Documentation

| Document | Contents |
| --- | --- |
| [Problem and trade plan format](docs/format.md) | Market, objective, plan, cost, protocol, snapshot, and prediction formats |
| [Python package](docs/python.md) | Installation, solving and judging, market sessions, block following, and order-book feeds |
| [Benchmarks and external solvers](docs/benchmarks.md) | Suites, independent evaluation seeds, solver processes, and result files |
| [Verification and limitations](docs/verification.md) | Independent references, recorded measurements by phase, limitations, and open work |
| [Audit and benchmark reproduction](audit/README.md) | Commands for the public regressions, experiments, and read-only captures |
| [Market fixtures](audit/snapshots/README.md) | Sources, block hashes, and checksums of the bundled data |
| [Source and license records](PROVENANCE.md) | Upstream revisions, licenses, data sources, and papers |
| [Publication scope](docs/publication.md) | What the public snapshot includes and how it was reviewed |
| [Contributing](CONTRIBUTING.md) · [Security policy](SECURITY.md) | Development checks, issue reports, and vulnerability reports |

## Repository layout

| Path | Contents |
| --- | --- |
| `src/` | The `latticeroute` library |
| `crates/latticeroute-cli/` | The `latticeroute` command |
| `bindings/python/`, `python/latticeroute/` | The Python extension module, package, and benchmark runner |
| `tests/`, `python/tests/` | Rust and Python regression tests |
| `examples/` | Rust examples and a standard-library Python solver |
| `audit/` | Experiment scripts, read-only data adapters, fixtures, and recorded summaries |
| `vendor/routeviz/` | RouteViz source at the pinned upstream revision |
| `web/dist/` | The local visualizer |

## License

LatticeRoute is released under the MIT license. The vendored RouteViz source keeps its own MIT license. See [LICENSE](LICENSE), [NOTICE](NOTICE), and [PROVENANCE.md](PROVENANCE.md).

# Verification and limitations

LatticeRoute was developed in phases. Each phase added a model or solver and checked it against an independent reference before the next one started. This page summarizes those checks. The commands to rerun them are in the [reproduction guide](../audit/README.md).

The measurements were taken on the development version between December 1 and 3, 2026. Most used Linux x86-64 on an Intel Core i7-12700F with Rust 1.95.0 and CPython 3.12.3. The exchange order-book checks used captured public Kraken, OKX, and Polymarket data that is not redistributed. The public suite runs the same code paths on synthetic books, so its numbers differ from the recorded ones. [Publication scope](publication.md)

## Independent references

| Component | Reference | Recorded result |
| --- | --- | --- |
| Constant-product replay | A separate Python integer replay of the RouteViz audit outputs | 8,530 scored results from 900 swap and 400 arbitrage problems matched. Split-FW input overspends and PRIME missing allocations are kept as regressions. |
| Dual decomposition | SciPy L-BFGS-B and CVXPY with Clarabel | All 26 reference problems matched within the larger of an absolute `5e-8`, normalized by the largest settlement-token reserve, and a relative `2e-5` |
| Cost-aware exhaustive search | An independent Python integer enumeration | All 33 small cases matched, including 32 optima and one infeasible case |
| Concentrated liquidity | Uniswap QuoterV2 responses at the same block hashes | All 32 quotes matched in output amount and post-swap square-root price |
| Snapshot deltas | Full state reads of later Ethereum blocks | The delta from block 19,000,100 to 19,000,400 and eight consecutive block updates reproduced the full states |
| Order-book fills | Exact rational arithmetic on captured books | 16 Kraken ETH/USD fills and 12 OKX fills matched |
| Prediction settlement | An independent integer settlement reference | 44 solver attempts on 22 split, merge, trade, and redemption cases matched |
| Complete-set solver | Whole-lot enumeration over the same plan family | 28 cases matched without fees, and 80 fee scenarios matched with a price-dependent fee model |
| Mixed-market search | Exhaustive integer allocation over small markets | The search reached the optimum in 18 cases with two-pool split routes and 12 cases split between two venues |
| Live replay | Recorded full-state digests and public RPC rereads | 36, 61, and 71 consecutive Ethereum mainnet transitions replayed offline with matching digests. The first and last states of the first two recordings also matched at two public RPCs. |

The CLI, the Python package, and the Rust API share one judge, and the regression tests check that they return the same judgments for the same documents. Invalid proposals, including overspent input, unsettled balances, self-reported scores, crashes, timeouts, and oversized output, receive no score.

## Development phases

The recorded summaries keep the per-case measurements, timings, peak RSS, and failure counts of each phase.

| Phase | Scope | Recorded summary |
| --- | --- | --- |
| 0 | Evaluator, plan format, and RouteViz baselines | — |
| 1 | Dual decomposition for constant-product markets | [phase1-summary.json](../audit/recorded/phase1-summary.json) |
| 2 | Execution costs, exhaustive search, and the hybrid heuristic | [phase2-summary.json](../audit/recorded/phase2-summary.json) |
| 3 | Python package, CLI, protocol, and the benchmark runner | [phase3-summary.json](../audit/recorded/phase3-summary.json) |
| 4 | Concentrated liquidity and historical Ethereum snapshots | [phase4-summary.json](../audit/recorded/phase4-summary.json) |
| 5 | Mixed-market search, snapshot reuse, and the visualizer | [phase5-summary.json](../audit/recorded/phase5-summary.json) |
| 6 | Block following and order books in mixed routes | [phase6-summary.json](../audit/recorded/phase6-summary.json) |
| 7 | Checkpoint recovery and sequenced order-book feeds | [phase7-summary.json](../audit/recorded/phase7-summary.json) |
| 8 | Prediction settlement, retained candidates, and live recording | [phase8-summary.json](../audit/recorded/phase8-summary.json) |
| 9 | Complete-set solver, cooperative deadlines, and resubscription | [phase9-summary.json](../audit/recorded/phase9-summary.json) |
| 10 | Cold-start timing, fee scenarios, and RPC comparison | [phase10-summary.json](../audit/recorded/phase10-summary.json) |

## Limitations

- Search solvers are heuristics with quote and beam limits. An exact optimum is known only when the exhaustive solver finishes on a small instance. The reported integer upper bounds come from reserves or custody and can be loose. The dual value is a floating-point estimate, not a certificate.
- Concentrated-liquidity replay supports exact-input swaps within the captured tick window. A swap that needs an uncaptured word is rejected.
- Gas units are model inputs per transaction, route, pool, and swap, not measurements from executed transactions.
- Reorganization recovery was checked with a simulated orphan branch next to an observed fork. No reorganization occurred during the live recordings, so recovery time with real orphan-branch state is not measured.
- Prediction markets are limited to one condition with a complete set of outcomes. The price-dependent fees are scenario assumptions. Shared books and collateral and on-chain supply and escrow have not been checked against live data.
- For large inputs, JSON parsing dominates the start of a process with a short deadline.

## Open work

- Measure recovery from reorganizations with real state on both branches, and compare data sources and resubscription timing over long periods and across venues.
- Validate prediction-market fees, shared liquidity, and collateral against on-chain data before adding multiple conditions or partial outcome sets.
- Shorten cold starts through preloading and state reuse, and tune the stage budgets and quote limits under external deadlines.

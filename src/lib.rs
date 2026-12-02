//! Integer replay and optimization over a snapshot of two-token markets.
//!
//! A [`Problem`] pairs a market snapshot with one objective. A solver proposes an ordered
//! [`TradePlan`], and [`evaluate`] replays it with 256-bit integer arithmetic. A plan that
//! overspends, misses a minimum output, leaves an intermediate balance or overflows an amount is
//! rejected without a score.
//!
//! ```
//! use latticeroute::{
//!     Amount, ConstantProductPool, InputLimit, Market, Objective, PoolId, Problem, Score, Swap,
//!     TokenId, TradePlan, evaluate,
//! };
//!
//! let problem = Problem {
//!     market: Market {
//!         token_count: 2,
//!         pools: vec![ConstantProductPool {
//!             tokens: [TokenId(0), TokenId(1)],
//!             reserves: [Amount::from(1_000), Amount::from(1_000)],
//!             fee_bps: 30,
//!         }],
//!     },
//!     objective: Objective::Swap {
//!         token_in: TokenId(0),
//!         token_out: TokenId(1),
//!         input: InputLimit::Exact(Amount::from(100)),
//!     },
//! };
//! let plan = TradePlan {
//!     swaps: vec![Swap {
//!         pool: PoolId(0),
//!         token_in: TokenId(0),
//!         amount_in: Amount::from(100),
//!         min_amount_out: Amount::from(90),
//!     }],
//! };
//! let evaluation = evaluate(&problem, &plan)?;
//! assert_eq!(evaluation.score, Score::Output(Amount::from(90)));
//! # Ok::<(), latticeroute::EvaluationError>(())
//! ```
//!
//! The other modules use the same replay rules.
//!
//! - [`costs`] adds gas, fixed charges and route limits, with exact and heuristic search.
//! - [`market`] mixes constant-product pools, [`clmm`] concentrated liquidity and [`orderbook`]
//!   aggregated books, and applies revision-checked snapshot deltas.
//! - [`prediction`] settles single-condition complete sets alongside swaps.
//! - [`protocol`] defines the versioned JSON format shared by the CLI, the Python package and
//!   subprocess solvers, and its independent `judge`.
//! - The `dual` feature adds the dual decomposition solver, and `routeviz-baseline` adds the
//!   vendored RouteViz algorithms as baselines.
//!
//! The data format is documented in `docs/format.md` in the repository.

mod evaluation;
mod model;

pub mod clmm;
pub mod costs;
pub mod market;
pub mod orderbook;
pub mod prediction;
pub mod protocol;

#[cfg(feature = "routeviz-baseline")]
pub mod baseline;

#[cfg(feature = "dual")]
pub mod dual;

pub use evaluation::{
    BalanceChange, Evaluation, EvaluationError, Score, SwapError, VerifiedPlan, evaluate,
};
pub use model::{
    Amount, ConstantProductPool, FEE_DENOMINATOR, InputLimit, Market, Objective, PoolId, Problem,
    ProblemError, Swap, TokenId, TradePlan,
};

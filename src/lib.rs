//! Integer replay and optimization over a snapshot of two-token markets.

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

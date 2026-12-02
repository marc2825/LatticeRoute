//! Evaluation and search for sequential routes with execution costs.

use std::{cmp::Ordering, collections::HashSet};

use ruint::aliases::{U384, U512};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::evaluation::Replay;
use crate::{
    Amount, BalanceChange, Evaluation, EvaluationError, Objective, PoolId, Problem, ProblemError,
    Score, TokenId, TradePlan,
};

mod exact;
pub(crate) mod routes;

#[cfg(feature = "dual")]
mod hybrid;

pub use exact::{ExactResult, ExactStatus, solve_exact};
#[cfg(feature = "dual")]
pub use hybrid::{HybridOptions, HybridResult, HybridStatus, HybridTimings, solve_hybrid};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CostedProblem {
    pub problem: Problem,
    #[serde(default)]
    pub charges: ExecutionCharges,
    pub limits: RouteLimits,
    #[serde(default)]
    pub fee_funding: FeeFunding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteLimits {
    pub max_routes: usize,
    pub max_pools: usize,
    pub max_hops_per_route: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FeeFunding {
    /// Costs are prefunded independently of the wallet used for swaps.
    Separate { budget: Amount },
    /// Reserve all costs from arbitrage capital before the first swap.
    FromCapital,
}

impl Default for FeeFunding {
    fn default() -> Self {
        Self::Separate {
            budget: Amount::MAX,
        }
    }
}

/// Fees are denominated in base units of the settlement token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExecutionCharges {
    pub fixed_transaction: Amount,
    pub fixed_per_pool: Amount,
    pub fixed_per_route: Amount,
    pub gas: Option<GasSchedule>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GasSchedule {
    #[serde(default)]
    pub base_units: u64,
    #[serde(default)]
    pub per_pool_units: u64,
    #[serde(default)]
    pub per_route_units: u64,
    #[serde(default)]
    pub per_swap_units: u64,
    pub price_numerator: Amount,
    pub price_denominator: Amount,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutePlan {
    /// Each route consumes one initial amount and passes the full output between hops.
    pub routes: Vec<TradePlan>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CostBreakdown {
    pub gas_units: Amount,
    pub gas: Amount,
    pub fixed: Amount,
    pub total: Amount,
}

/// A signed amount with space for a trade loss and an additional execution charge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NetValue {
    negative: bool,
    magnitude: U384,
}

impl NetValue {
    pub fn is_negative(self) -> bool {
        self.negative
    }

    pub fn magnitude(self) -> U384 {
        self.magnitude
    }

    pub(crate) fn difference(credit: U384, debit: U384) -> Self {
        if let Some(magnitude) = credit.checked_sub(debit) {
            Self {
                negative: false,
                magnitude,
            }
        } else {
            Self {
                negative: true,
                magnitude: debit - credit,
            }
        }
    }

    pub(crate) fn from_gross(gross: Score, cost: Amount) -> Self {
        let cost = U384::from(cost);
        match gross {
            Score::Output(output) | Score::Profit(BalanceChange::Gain(output)) => {
                Self::difference(U384::from(output), cost)
            }
            Score::Profit(BalanceChange::Loss(loss)) => {
                Self::difference(U384::ZERO, U384::from(loss) + cost)
            }
            Score::Profit(BalanceChange::Unchanged) => Self::difference(U384::ZERO, cost),
        }
    }
}

impl Ord for NetValue {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.negative, other.negative) {
            (true, true) => other.magnitude.cmp(&self.magnitude),
            (false, false) => self.magnitude.cmp(&other.magnitude),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
        }
    }
}

impl PartialOrd for NetValue {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CostedEvaluation {
    pub gross: Evaluation,
    pub charges: CostBreakdown,
    pub net: NetValue,
    pub routes_used: usize,
    pub capital_for_trading: Amount,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VerifiedRoutePlan {
    pub plan: RoutePlan,
    pub evaluation: CostedEvaluation,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CostError {
    #[error(transparent)]
    InvalidProblem(#[from] ProblemError),
    #[error(transparent)]
    Execution(Box<EvaluationError>),
    #[error("gas price denominator must be positive")]
    ZeroGasDenominator,
    #[error("fees reserved from trading capital require a same-token arbitrage objective")]
    SameTokenFeeFunding,
    #[error("execution costs exceed the amount type")]
    CostOverflow,
    #[error("execution costs {required} exceed the prefunded fee balance {available}")]
    InsufficientFeeFunds { required: Amount, available: Amount },
    #[error("route count {used} exceeds limit {limit}")]
    TooManyRoutes { used: usize, limit: usize },
    #[error("distinct pool count {used} exceeds limit {limit}")]
    TooManyPools { used: usize, limit: usize },
    #[error("route {route} has {used} hops, exceeding limit {limit}")]
    TooManyHops {
        route: usize,
        used: usize,
        limit: usize,
    },
    #[error("route {0} is empty")]
    EmptyRoute(usize),
    #[error("route {route} revisits pool {pool:?}")]
    RepeatedPool { route: usize, pool: PoolId },
    #[error("route {route} revisits token {token:?} before settlement")]
    RepeatedToken { route: usize, token: TokenId },
    #[error("route {route} hop {hop} uses {actual:?}, expected {expected:?}")]
    RouteToken {
        route: usize,
        hop: usize,
        actual: TokenId,
        expected: TokenId,
    },
    #[error("route {route} hop {hop} spends {actual}, previous hop produced {expected}")]
    RouteAmount {
        route: usize,
        hop: usize,
        actual: Amount,
        expected: Amount,
    },
    #[error("route {route} settles in {actual:?}, expected {expected:?}")]
    SettlementToken {
        route: usize,
        actual: TokenId,
        expected: TokenId,
    },
    #[error("route {0} reaches the settlement token before its final hop")]
    EarlySettlement(usize),
    #[error("hybrid search widths and the route candidate limit must be positive")]
    InvalidSearchOptions,
}

impl From<EvaluationError> for CostError {
    fn from(reason: EvaluationError) -> Self {
        Self::Execution(Box::new(reason))
    }
}

impl CostedProblem {
    pub fn validate(&self) -> Result<(), CostError> {
        self.problem.validate()?;
        validate_execution(self.problem.objective, self.charges, self.fee_funding)
    }

    fn trading_capital(&self, costs: CostBreakdown) -> Result<Amount, CostError> {
        self.fee_funding
            .trading_capital(self.problem.objective.funding().1, costs)
    }
}

pub(crate) fn validate_execution(
    objective: Objective,
    charges: ExecutionCharges,
    funding: FeeFunding,
) -> Result<(), CostError> {
    if charges
        .gas
        .is_some_and(|gas| gas.price_denominator.is_zero())
    {
        return Err(CostError::ZeroGasDenominator);
    }
    if funding == FeeFunding::FromCapital && !matches!(objective, Objective::Arbitrage { .. }) {
        return Err(CostError::SameTokenFeeFunding);
    }
    Ok(())
}

impl FeeFunding {
    pub(crate) fn trading_capital(
        self,
        capital: Amount,
        costs: CostBreakdown,
    ) -> Result<Amount, CostError> {
        let available = match self {
            FeeFunding::Separate { budget } => budget,
            FeeFunding::FromCapital => capital,
        };
        let balance =
            available
                .checked_sub(costs.total)
                .ok_or(CostError::InsufficientFeeFunds {
                    required: costs.total,
                    available,
                })?;
        Ok(match self {
            FeeFunding::Separate { .. } => capital,
            FeeFunding::FromCapital => balance,
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub(crate) routes: usize,
    pub(crate) pools: usize,
    pub(crate) swaps: usize,
}

impl ExecutionCharges {
    pub(crate) fn calculate(self, counts: Counts) -> Result<CostBreakdown, CostError> {
        self.calculate_with_gas(counts, 0)
    }

    pub(crate) fn calculate_with_gas(
        self,
        counts: Counts,
        extra_units: u128,
    ) -> Result<CostBreakdown, CostError> {
        if counts.routes == 0 {
            return Ok(CostBreakdown::default());
        }
        let routes = U512::from(counts.routes);
        let pools = U512::from(counts.pools);
        let swaps = U512::from(counts.swaps);
        let fixed = U512::from(self.fixed_transaction)
            + pools * U512::from(self.fixed_per_pool)
            + routes * U512::from(self.fixed_per_route);
        let (units, gas) = if let Some(gas) = self.gas {
            let units = U512::from(gas.base_units)
                + pools * U512::from(gas.per_pool_units)
                + routes * U512::from(gas.per_route_units)
                + swaps * U512::from(gas.per_swap_units)
                + U512::from(extra_units);
            let price_denominator = U512::from(gas.price_denominator);
            let charge = (units * U512::from(gas.price_numerator)).div_ceil(price_denominator);
            (units, charge)
        } else {
            (U512::ZERO, U512::ZERO)
        };
        let total = fixed + gas;
        if total > U512::from(Amount::MAX) {
            return Err(CostError::CostOverflow);
        }
        Ok(CostBreakdown {
            gas_units: Amount::from(units),
            gas: Amount::from(gas),
            fixed: Amount::from(fixed),
            total: Amount::from(total),
        })
    }
}

/// Evaluate a complete plan using ordered integer replay and prefunded costs.
pub fn evaluate_costed(
    problem: &CostedProblem,
    plan: &RoutePlan,
) -> Result<CostedEvaluation, CostError> {
    problem.validate()?;
    let prefix = replay_routes(problem, plan)?;
    let capital_for_trading = problem.trading_capital(prefix.costs)?;
    let gross = prefix.state.finish()?;
    Ok(CostedEvaluation {
        net: NetValue::from_gross(gross.score, prefix.costs.total),
        gross,
        charges: prefix.costs,
        routes_used: plan.routes.len(),
        capital_for_trading,
    })
}

/// A conservative integer upper bound derived from reserves, fees and the pool limit.
pub fn conservation_upper_bound(problem: &CostedProblem) -> Result<NetValue, CostError> {
    problem.validate()?;
    Ok(routes::conservation_bound(problem))
}

struct Prefix<'a> {
    state: Replay<'a>,
    #[cfg(feature = "dual")]
    pools: HashSet<PoolId>,
    #[cfg(feature = "dual")]
    counts: Counts,
    costs: CostBreakdown,
    /// Cash reserved before the first trade has to leave the entire prefix funded.
    #[cfg(feature = "dual")]
    funded_floor: Amount,
}

fn replay_routes<'a>(
    problem: &'a CostedProblem,
    plan: &RoutePlan,
) -> Result<Prefix<'a>, CostError> {
    let (pools, counts) = route_counts(problem.limits, plan)?;
    #[cfg(not(feature = "dual"))]
    let _ = pools;
    let costs = problem.charges.calculate(counts)?;
    let reserve = problem.trading_capital(costs)?;
    let mut state = Replay::with_funding(&problem.problem, reserve);
    #[cfg(feature = "dual")]
    let mut funded_floor = reserve;
    apply_routes(problem.problem.objective, plan, |swap| {
        let applied = state.apply(swap)?;
        #[cfg(feature = "dual")]
        {
            funded_floor = funded_floor.min(state.balance(problem.problem.objective.funding().0));
        }
        Ok(applied)
    })?;
    Ok(Prefix {
        state,
        #[cfg(feature = "dual")]
        pools,
        #[cfg(feature = "dual")]
        counts,
        costs,
        #[cfg(feature = "dual")]
        funded_floor,
    })
}

pub(crate) fn route_counts(
    limits: RouteLimits,
    plan: &RoutePlan,
) -> Result<(HashSet<PoolId>, Counts), CostError> {
    let routes = plan.routes.len();
    if routes > limits.max_routes {
        return Err(CostError::TooManyRoutes {
            used: routes,
            limit: limits.max_routes,
        });
    }
    let mut pools = HashSet::new();
    let mut swaps = 0;
    for (index, route) in plan.routes.iter().enumerate() {
        let hops = route.swaps.len();
        if hops == 0 {
            return Err(CostError::EmptyRoute(index));
        }
        if hops > limits.max_hops_per_route {
            return Err(CostError::TooManyHops {
                route: index,
                used: hops,
                limit: limits.max_hops_per_route,
            });
        }
        let mut visited = HashSet::new();
        for swap in &route.swaps {
            if !visited.insert(swap.pool) {
                return Err(CostError::RepeatedPool {
                    route: index,
                    pool: swap.pool,
                });
            }
            pools.insert(swap.pool);
        }
        swaps += hops;
    }
    if pools.len() > limits.max_pools {
        return Err(CostError::TooManyPools {
            used: pools.len(),
            limit: limits.max_pools,
        });
    }
    let counts = Counts {
        routes,
        pools: pools.len(),
        swaps,
    };
    Ok((pools, counts))
}

pub(crate) fn apply_routes(
    objective: Objective,
    plan: &RoutePlan,
    mut apply: impl FnMut(crate::Swap) -> Result<(TokenId, Amount), crate::SwapError>,
) -> Result<(), CostError> {
    let (source, _) = objective.funding();
    let target = objective.settlement_token();
    let mut step = 0;
    for (index, route) in plan.routes.iter().enumerate() {
        let mut seen = HashSet::from([source]);
        let mut token = source;
        let mut previous_output = None;
        for (hop, swap) in route.swaps.iter().enumerate() {
            if swap.token_in != token {
                return Err(CostError::RouteToken {
                    route: index,
                    hop,
                    actual: swap.token_in,
                    expected: token,
                });
            }
            if let Some(expected) = previous_output
                && swap.amount_in != expected
            {
                return Err(CostError::RouteAmount {
                    route: index,
                    hop,
                    actual: swap.amount_in,
                    expected,
                });
            }
            (token, previous_output) = apply(*swap)
                .map(|(token, output)| (token, Some(output)))
                .map_err(|reason| EvaluationError::InvalidSwap {
                    index: step,
                    reason,
                })?;
            if hop + 1 < route.swaps.len() {
                if token == target {
                    return Err(CostError::EarlySettlement(index));
                }
                if !seen.insert(token) {
                    return Err(CostError::RepeatedToken {
                        route: index,
                        token,
                    });
                }
            }
            step += 1;
        }
        if token != target {
            return Err(CostError::SettlementToken {
                route: index,
                actual: token,
                expected: target,
            });
        }
    }
    Ok(())
}

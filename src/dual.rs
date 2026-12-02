//! Dual decomposition for two-token constant-product markets.
//!
//! Based on CFMMRouter.jl (MIT) and Diamandis, Resnick, Chitra, and Angeris.
//! See PROVENANCE.md and licenses/CFMMRouter.jl-MIT.txt.

mod plan;

use std::{
    cell::RefCell,
    collections::VecDeque,
    time::{Duration, Instant},
};

use rcompat_lbfgsb::{
    ArithmeticProfile, Bounds, OptimControl, OptimEvent, TerminationReason,
    optim_lbfgsb_with_gradient_observed,
};
use serde::Serialize;
use thiserror::Error;

use crate::{
    BalanceChange, FEE_DENOMINATOR, Objective, PoolId, Problem, ProblemError, Score, TokenId,
    VerifiedPlan, evaluate,
};

pub use plan::PlanError;

const MIN_PRICE: f64 = 1e-12;

#[derive(Clone, Copy, Debug)]
pub struct DualOptions {
    pub iteration_limit: usize,
    /// Projected gradient tolerance in the normalized problem.
    pub gradient_tolerance: f64,
}

impl Default for DualOptions {
    fn default() -> Self {
        Self {
            iteration_limit: 500,
            gradient_tolerance: 1e-9,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DualStatus {
    Converged,
    ObjectiveTolerance,
    IterationLimit,
    Stalled,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct NumericalUpperBound {
    /// Floating-point estimate of a continuous upper bound, in base units.
    pub estimate: f64,
    pub token: TokenId,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct ContinuousSwap {
    pub pool: PoolId,
    pub token_in: TokenId,
    pub token_out: TokenId,
    pub amount_in: f64,
    pub amount_out: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct DualSolution {
    pub bound: NumericalUpperBound,
    pub status: DualStatus,
    pub iterations: usize,
    pub projected_gradient_max: f64,
    /// Units of the settlement token per base unit of each token.
    pub prices: Vec<f64>,
    pub trades: Vec<ContinuousSwap>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NumericalGap {
    Bracket {
        absolute: f64,
        relative: Option<f64>,
    },
    BoundBelowVerified {
        difference: f64,
    },
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DualTimings {
    pub dual_solve: Duration,
    pub build_plan: Duration,
    pub verify: Duration,
    pub total: Duration,
}

#[derive(Debug)]
pub struct DualRun {
    pub dual: DualSolution,
    pub verified: Result<VerifiedPlan, PlanError>,
    pub gap: Option<NumericalGap>,
    pub timings: DualTimings,
}

#[derive(Debug, Error)]
pub enum DualError {
    #[error(transparent)]
    InvalidProblem(#[from] ProblemError),
    #[error("the iteration limit and gradient tolerance must be finite and positive")]
    InvalidOptions,
    #[error("the dual calculation did not produce a finite point")]
    NonFinite,
}

/// Compute a numerical upper estimate and continuous pool trades.
pub fn solve_dual(problem: &Problem, options: DualOptions) -> Result<DualSolution, DualError> {
    problem.validate()?;
    if options.iteration_limit == 0
        || !options.gradient_tolerance.is_finite()
        || options.gradient_tolerance <= 0.0
    {
        return Err(DualError::InvalidOptions);
    }

    let market = NormalizedMarket::new(problem);
    let target_token = problem.objective.settlement_token();
    let target = target_token.index();
    let (funded, capital) = problem.objective.funding();
    let budget = match problem.objective {
        Objective::Swap { .. } => f64::from(capital) / market.units[funded.index()],
        Objective::Arbitrage { .. } => 0.0,
    };
    let mut lower = vec![MIN_PRICE; market.units.len()];
    let mut upper = vec![f64::INFINITY; market.units.len()];
    lower[target] = 1.0;
    upper[target] = 1.0;

    let (prices, status, iterations) =
        minimize(&market, funded.index(), budget, &lower, &upper, options);
    let (value, gradient) = market.value_gradient(&prices, funded.index(), budget);
    let estimate = value * market.units[target];
    if !estimate.is_finite() || gradient.iter().any(|g| !g.is_finite()) {
        return Err(DualError::NonFinite);
    }
    let projected_gradient_max = projected_gradient(&prices, &gradient, &lower, &upper);
    let prices_base: Vec<_> = prices
        .iter()
        .zip(&market.units)
        .map(|(&price, &unit)| price * market.units[target] / unit)
        .collect();
    let trades: Vec<_> = market
        .pools
        .iter()
        .enumerate()
        .filter_map(|(index, pool)| {
            let (from, amount_in, amount_out, _) = pool.best_response(&prices)?;
            let to = 1 - from;
            Some(ContinuousSwap {
                pool: PoolId(index as u32),
                token_in: TokenId(pool.tokens[from] as u32),
                token_out: TokenId(pool.tokens[to] as u32),
                amount_in: amount_in * market.units[pool.tokens[from]],
                amount_out: amount_out * market.units[pool.tokens[to]],
            })
        })
        .collect();
    if prices_base.iter().any(|p| !p.is_finite())
        || trades
            .iter()
            .any(|t| !t.amount_in.is_finite() || !t.amount_out.is_finite())
    {
        return Err(DualError::NonFinite);
    }
    Ok(DualSolution {
        bound: NumericalUpperBound {
            estimate,
            token: target_token,
        },
        status,
        iterations,
        projected_gradient_max,
        prices: prices_base,
        trades,
    })
}

/// Build an ordered integer plan and evaluate it independently of the dual.
pub fn solve(problem: &Problem, options: DualOptions) -> Result<DualRun, DualError> {
    let start = Instant::now();
    let dual = solve_dual(problem, options)?;
    let dual_solve = start.elapsed();
    let start_plan = Instant::now();
    let plan = plan::build(problem, &dual.trades);
    let build_plan = start_plan.elapsed();
    let mut verify = Duration::ZERO;
    let verified = plan.and_then(|plan| {
        let start_verify = Instant::now();
        let evaluation = evaluate(problem, &plan);
        verify = start_verify.elapsed();
        Ok(VerifiedPlan {
            plan,
            evaluation: evaluation?,
        })
    });
    let gap = verified.as_ref().ok().map(|verified| {
        let value = match verified.evaluation.score {
            Score::Output(amount) | Score::Profit(BalanceChange::Gain(amount)) => f64::from(amount),
            Score::Profit(BalanceChange::Unchanged) => 0.0,
            Score::Profit(BalanceChange::Loss(amount)) => -f64::from(amount),
        };
        let bound = dual.bound.estimate;
        let difference = bound - value;
        if difference < 0.0 {
            NumericalGap::BoundBelowVerified {
                difference: -difference,
            }
        } else {
            NumericalGap::Bracket {
                absolute: difference,
                relative: (bound > 0.0).then(|| difference / bound),
            }
        }
    });
    Ok(DualRun {
        dual,
        verified,
        gap,
        timings: DualTimings {
            dual_solve,
            build_plan,
            verify,
            total: start.elapsed(),
        },
    })
}

fn minimize(
    market: &NormalizedMarket,
    source: usize,
    budget: f64,
    lower: &[f64],
    upper: &[f64],
    options: DualOptions,
) -> (Vec<f64>, DualStatus, usize) {
    let mut best_prices = lower.iter().map(|p| p.max(1.0)).collect::<Vec<_>>();
    let (mut best_value, _) = market.value_gradient(&best_prices, source, budget);
    let Ok(bounds) = Bounds::new(lower.to_vec(), upper.to_vec()) else {
        return (best_prices, DualStatus::Stalled, 0);
    };
    let scale = if budget > 0.0 { budget.max(1e-25) } else { 1.0 };
    let mut iterations = 0;
    let mut start = best_prices.clone();
    if budget > 0.0 {
        // A downward perturbation gives the line search a direction outside
        // the no-trade band when balanced prices leave the objective linear.
        start[source] = (0.95 * start[source]).clamp(lower[source], upper[source]);
    }
    let mut stop = DualStatus::Stalled;
    // Restart from the best in-box point after a line search stall or an
    // objective-change stop with a non-negligible projected gradient.
    for _ in 0..8 {
        let previous_value = best_value;
        let n = start.len();
        let mut reason = None;
        let last_gradient = RefCell::new((Vec::new(), Vec::new()));
        let result = optim_lbfgsb_with_gradient_observed(
            start,
            bounds.clone(),
            |point| {
                let (value, gradient) = market.value_gradient(point, source, budget);
                if value.is_finite()
                    && value <= best_value
                    && gradient.iter().all(|g| g.is_finite())
                    && point
                        .iter()
                        .zip(lower)
                        .zip(upper)
                        .all(|((&p, &lo), &hi)| p.is_finite() && p >= lo && p <= hi)
                {
                    best_value = value;
                    best_prices.copy_from_slice(point);
                }
                last_gradient.replace((point.to_vec(), gradient));
                value
            },
            |point| {
                let cached = last_gradient.borrow();
                if cached.0 == point {
                    cached.1.clone()
                } else {
                    market.value_gradient(point, source, budget).1
                }
            },
            OptimControl {
                // The R-compatible implementation permits maxit + 1 iterations.
                maxit: options.iteration_limit - iterations - 1,
                fnscale: scale,
                pgtol: options.gradient_tolerance,
                factr: 10.0,
                lmm: 17,
                ..OptimControl::default_for_dimension(n)
            },
            ArithmeticProfile::legacy(),
            |event| {
                if let OptimEvent::Finished {
                    iterations,
                    reason: why,
                    ..
                } = event
                {
                    reason = Some((iterations, why));
                }
            },
        );
        if result.is_err() {
            return (best_prices, DualStatus::Stalled, iterations);
        }
        let Some((accepted, reason)) = reason else {
            break;
        };
        iterations += accepted;
        let (_, gradient) = market.value_gradient(&best_prices, source, budget);
        let residual = projected_gradient(&best_prices, &gradient, lower, upper);
        if residual <= options.gradient_tolerance * scale {
            return (best_prices, DualStatus::Converged, iterations);
        }
        if iterations >= options.iteration_limit || reason == TerminationReason::IterationLimit {
            return (best_prices, DualStatus::IterationLimit, iterations);
        }
        stop = if reason == TerminationReason::RelativeReduction {
            DualStatus::ObjectiveTolerance
        } else {
            DualStatus::Stalled
        };
        if previous_value - best_value <= f64::EPSILON * best_value.abs() {
            break;
        }
        start = best_prices.clone();
    }
    (best_prices, stop, iterations)
}

fn projected_gradient(prices: &[f64], gradient: &[f64], lower: &[f64], upper: &[f64]) -> f64 {
    prices
        .iter()
        .zip(gradient)
        .zip(lower.iter().zip(upper))
        .map(|((&p, &g), (&lo, &hi))| {
            if g >= 0.0 {
                g.min(p - lo)
            } else {
                (-g).min(hi - p)
            }
        })
        .fold(0.0, f64::max)
}

struct NormalizedMarket {
    units: Vec<f64>,
    pools: Vec<NormalizedPool>,
}

impl NormalizedMarket {
    fn new(problem: &Problem) -> Self {
        let mut units = vec![1.0_f64; problem.market.token_count as usize];
        for pool in &problem.market.pools {
            for (&token, &reserve) in pool.tokens.iter().zip(&pool.reserves) {
                units[token.index()] = units[token.index()].max(f64::from(reserve));
            }
        }
        let (funded, capital) = problem.objective.funding();
        if matches!(problem.objective, Objective::Swap { .. }) {
            units[funded.index()] = units[funded.index()].max(f64::from(capital));
        }
        align_units(problem, &mut units);
        let pools = problem
            .market
            .pools
            .iter()
            .map(|pool| {
                let tokens = pool.tokens.map(TokenId::index);
                NormalizedPool {
                    tokens,
                    reserves: [
                        f64::from(pool.reserves[0]) / units[tokens[0]],
                        f64::from(pool.reserves[1]) / units[tokens[1]],
                    ],
                    gamma: f64::from(FEE_DENOMINATOR - pool.fee_bps) / f64::from(FEE_DENOMINATOR),
                }
            })
            .collect();
        Self { units, pools }
    }

    fn value_gradient(&self, prices: &[f64], source: usize, budget: f64) -> (f64, Vec<f64>) {
        let mut value = budget * prices[source];
        let mut compensation = 0.0;
        let mut gradient = vec![0.0; prices.len()];
        gradient[source] = budget;
        for pool in &self.pools {
            if let Some((from, input, output, support)) = pool.best_response(prices) {
                // Compensated summation keeps small pool contributions in the bound.
                let term = support - compensation;
                let next = value + term;
                compensation = (next - value) - term;
                value = next;
                gradient[pool.tokens[from]] -= input;
                gradient[pool.tokens[1 - from]] += output;
            }
        }
        (value, gradient)
    }
}

fn align_units(problem: &Problem, units: &mut [f64]) {
    let mut neighbors = vec![Vec::new(); units.len()];
    for pool in &problem.market.pools {
        let [a, b] = pool.tokens.map(TokenId::index);
        let [x, y] = pool.reserves.map(f64::from);
        let depth = (x / units[a]).min(y / units[b]);
        neighbors[a].push((b, y / x, depth));
        neighbors[b].push((a, x / y, depth));
    }
    // Express reserves in roughly comparable units before starting at unit
    // prices. The deepest parallel pool supplies each adjacent price hint.
    let target = problem.objective.settlement_token().index();
    let mut queue = VecDeque::from([target]);
    let mut visited = vec![false; units.len()];
    visited[target] = true;
    while let Some(from) = queue.pop_front() {
        neighbors[from].sort_by(|a, b| b.2.total_cmp(&a.2));
        for &(to, reserve_ratio, _) in &neighbors[from] {
            if !visited[to] {
                units[to] = (units[from] * reserve_ratio).clamp(units[to] * 1e-6, units[to] * 1e6);
                visited[to] = true;
                queue.push_back(to);
            }
        }
    }
}

struct NormalizedPool {
    tokens: [usize; 2],
    reserves: [f64; 2],
    gamma: f64,
}

impl NormalizedPool {
    fn best_response(&self, prices: &[f64]) -> Option<(usize, f64, f64, f64)> {
        let a = prices[self.tokens[0]] * self.reserves[0];
        let b = prices[self.tokens[1]] * self.reserves[1];
        let from = if a / self.gamma < b {
            0
        } else if b / self.gamma < a {
            1
        } else {
            return None;
        };
        let values = [a, b];
        let cost = values[from] / self.gamma;
        let receive = values[1 - from];
        let sqrt_cost = cost.sqrt();
        let sqrt_receive = receive.sqrt();
        // Rationalize the square-root difference to preserve small trades.
        let difference = (receive - cost) / (sqrt_receive + sqrt_cost);
        let input = self.reserves[from] / self.gamma * (difference / sqrt_cost);
        let output = self.reserves[1 - from] * (difference / sqrt_receive);
        Some((from, input, output, difference * difference))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Amount, ConstantProductPool, Market};

    #[test]
    fn small_pool_response_stays_positive_near_a_tie() {
        let pool = NormalizedPool {
            tokens: [0, 1],
            reserves: [1.0, 1.0],
            gamma: 1.0,
        };
        let (side, input, output, support) = pool.best_response(&[1.0, 1.0_f64.next_up()]).unwrap();
        assert_eq!(side, 0);
        assert!(input > 0.0 && output > 0.0 && support > 0.0);
        assert!(pool.best_response(&[1.0, 1.0]).is_none());
    }

    #[test]
    fn cfmmrouter_rs_portfolio_case_respects_dual_bounds_and_reaches_reference_value() {
        // Audit experiment B, token order [DAI, ETH, USDC].
        let problem = Problem {
            market: Market {
                token_count: 3,
                pools: [
                    (1, 2, 100, 200_000, 30),
                    (1, 0, 50, 145_000, 30),
                    (2, 0, 100_000, 100_000, 10),
                ]
                .into_iter()
                .map(|(i, j, x, y, fee_bps)| ConstantProductPool {
                    tokens: [TokenId(i), TokenId(j)],
                    reserves: [Amount::from(x), Amount::from(y)],
                    fee_bps,
                })
                .collect(),
            },
            objective: Objective::Arbitrage {
                token: TokenId(2),
                capital: Amount::ZERO,
            },
        };
        let market = NormalizedMarket::new(&problem);
        let unit = 200_000.0;
        let lower: Vec<_> = [0.99, 2_000.0, 1.0]
            .into_iter()
            .zip(&market.units)
            .map(|(weight, scale)| weight * scale / unit)
            .collect();
        let (prices, _, _) = minimize(
            &market,
            0,
            0.0,
            &lower,
            &[f64::INFINITY; 3],
            DualOptions::default(),
        );
        let (bound, gradient) = market.value_gradient(&prices, 0, 0.0);
        assert!(prices.iter().zip(&lower).all(|(&p, &lo)| p >= lo));
        assert!(prices[1] > lower[1]);
        assert!(gradient.iter().all(|&g| g > -1e-6));
        assert!(
            (bound * unit - 1589.50107745).abs() < 0.01,
            "{bound:?} {prices:?}"
        );
    }
}

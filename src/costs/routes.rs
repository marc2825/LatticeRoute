use std::collections::VecDeque;

use crate::evaluation::{Replay, constant_product_out};
use crate::{Amount, InputLimit, Objective, PoolId, Problem, Swap, TokenId, TradePlan};
use ruint::aliases::U384;

#[cfg(feature = "dual")]
use super::{CostBreakdown, FeeFunding, Prefix};
use super::{CostedProblem, Counts, NetValue};
#[cfg(feature = "dual")]
use crate::{BalanceChange, Score};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hop {
    pub pool: PoolId,
    pub from: TokenId,
    pub to: TokenId,
    pub input_side: usize,
}

pub(super) fn adjacency(problem: &Problem) -> Vec<Vec<Hop>> {
    graph(
        problem.market.token_count,
        problem.market.pools.iter().map(|pool| pool.tokens),
    )
}

pub(crate) fn graph(token_count: u32, pools: impl Iterator<Item = [TokenId; 2]>) -> Vec<Vec<Hop>> {
    let mut edges = vec![Vec::new(); token_count as usize];
    for (index, tokens) in pools.enumerate() {
        for side in 0..2 {
            let from = tokens[side];
            edges[from.index()].push(Hop {
                pool: PoolId(index as u32),
                from,
                to: tokens[1 - side],
                input_side: side,
            });
        }
    }
    edges
}

pub(crate) fn can_extend(path: &[Hop], hop: Hop) -> bool {
    path.iter()
        .all(|edge| edge.pool != hop.pool && edge.to != hop.to)
}

pub(crate) fn distances(target: TokenId, adjacency: &[Vec<Hop>]) -> Vec<usize> {
    let mut distance = vec![usize::MAX; adjacency.len()];
    let mut queue = VecDeque::from([target]);
    distance[target.index()] = 0;
    while let Some(token) = queue.pop_front() {
        for hop in &adjacency[token.index()] {
            if distance[hop.to.index()] == usize::MAX {
                distance[hop.to.index()] = distance[token.index()] + 1;
                queue.push_back(hop.to);
            }
        }
    }
    distance
}

pub(super) fn quote_hop(
    problem: &Problem,
    state: &Replay<'_>,
    hop: Hop,
    amount: Amount,
) -> Option<Amount> {
    let reserves = state.reserves(hop.pool);
    let [input, output] = [reserves[hop.input_side], reserves[1 - hop.input_side]];
    input.checked_add(amount)?;
    let fee = problem.market.pools[hop.pool.index()].fee_bps;
    let result = constant_product_out(input, output, amount, fee);
    (!result.is_zero()).then_some(result)
}

#[derive(Clone, Copy)]
#[cfg(feature = "dual")]
pub(super) struct RouteFunds {
    pub available: Amount,
    pub costs: CostBreakdown,
    start: Amount,
}

#[cfg(feature = "dual")]
pub(super) fn route_funds(
    problem: &CostedProblem,
    prefix: &Prefix<'_>,
    shape: &[Hop],
) -> Option<RouteFunds> {
    let counts = Counts {
        routes: prefix.counts.routes + 1,
        pools: prefix.counts.pools
            + shape
                .iter()
                .filter(|h| !prefix.pools.contains(&h.pool))
                .count(),
        swaps: prefix.counts.swaps + shape.len(),
    };
    if counts.pools > problem.limits.max_pools || counts.routes > problem.limits.max_routes {
        return None;
    }
    let costs = problem.charges.calculate(counts).ok()?;
    let start = problem.trading_capital(costs).ok()?;
    let source = problem.problem.objective.funding().0;
    let mut available = prefix.state.balance(source);
    if problem.fee_funding == FeeFunding::FromCapital {
        // Repricing the full plan reserves the new fee delta before the first hop.
        // Every prior step must still have the cash it needed at that time.
        let delta = costs.total - prefix.costs.total;
        if delta > prefix.funded_floor {
            return None;
        }
        available -= delta;
    }
    Some(RouteFunds {
        available,
        costs,
        start,
    })
}

#[cfg(feature = "dual")]
pub(super) struct Trial {
    pub route: TradePlan,
    pub net: NetValue,
    pub complete: bool,
}

pub(super) fn quote_route(
    problem: &Problem,
    state: &Replay<'_>,
    shape: &[Hop],
    input: Amount,
) -> Option<(TradePlan, Amount)> {
    let mut amount = input;
    let mut swaps = Vec::with_capacity(shape.len());
    for &hop in shape {
        let output = quote_hop(problem, state, hop, amount)?;
        swaps.push(Swap {
            pool: hop.pool,
            token_in: hop.from,
            amount_in: amount,
            min_amount_out: output,
        });
        amount = output;
    }
    Some((TradePlan { swaps }, amount))
}

#[cfg(feature = "dual")]
pub(super) fn try_route(
    problem: &CostedProblem,
    prefix: &Prefix<'_>,
    shape: &[Hop],
    funds: RouteFunds,
    input: Amount,
) -> Option<Trial> {
    if input.is_zero() || input > funds.available {
        return None;
    }
    let (route, amount) = quote_route(&problem.problem, &prefix.state, shape, input)?;
    let remaining = funds.available - input;
    let target = problem.problem.objective.settlement_token();
    let (gross, complete) = match problem.problem.objective {
        Objective::Swap { input: limit, .. } => {
            let total = prefix.state.balance(target).checked_add(amount)?;
            (
                Score::Output(total),
                !matches!(limit, InputLimit::Exact(_)) || remaining.is_zero(),
            )
        }
        Objective::Arbitrage { .. } => {
            let ending = remaining.checked_add(amount)?;
            let change = if ending > funds.start {
                BalanceChange::Gain(ending - funds.start)
            } else if ending < funds.start {
                BalanceChange::Loss(funds.start - ending)
            } else {
                BalanceChange::Unchanged
            };
            (Score::Profit(change), true)
        }
    };
    Some(Trial {
        route,
        net: NetValue::from_gross(gross, funds.costs.total),
        complete,
    })
}

pub(super) fn empty_is_complete(problem: &CostedProblem) -> bool {
    !matches!(problem.problem.objective, Objective::Swap { input: InputLimit::Exact(amount), .. } if !amount.is_zero())
}

pub(super) fn minimum_counts(problem: &CostedProblem) -> Counts {
    let hops = if matches!(problem.problem.objective, Objective::Arbitrage { .. }) {
        2
    } else {
        1
    };
    Counts {
        routes: 1,
        pools: hops,
        swaps: hops,
    }
}

/// Conservation bounds the total amount obtainable from the settlement reserves.
pub(super) fn conservation_bound(problem: &CostedProblem) -> NetValue {
    let counts = minimum_counts(problem);
    if counts.pools > problem.limits.max_pools
        || counts.swaps > problem.limits.max_hops_per_route
        || problem.limits.max_routes == 0
        || problem.problem.objective.funding().1.is_zero()
    {
        return NetValue::default();
    }
    let Ok(costs) = problem.charges.calculate(counts) else {
        return NetValue::default();
    };
    if problem.trading_capital(costs).is_err() {
        return NetValue::default();
    }
    let target = problem.problem.objective.settlement_token();
    let mut reserves: Vec<_> = problem
        .problem
        .market
        .pools
        .iter()
        .filter_map(|pool| {
            pool.tokens
                .iter()
                .position(|&token| token == target)
                .map(|i| pool.reserves[i])
        })
        .collect();
    let cap = problem.limits.max_pools;
    if cap < reserves.len() {
        reserves.select_nth_unstable_by(cap, |a, b| b.cmp(a));
        reserves.truncate(cap);
    }
    let reserves = reserves.into_iter().map(U384::from).sum::<U384>();
    NetValue::difference(
        reserves
            .min(U384::from(Amount::MAX))
            .saturating_sub(U384::from(costs.total)),
        U384::ZERO,
    )
}

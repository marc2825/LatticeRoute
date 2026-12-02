use std::collections::HashSet;

use serde::Serialize;

use crate::evaluation::Replay;
use crate::{Amount, InputLimit, Objective, TokenId};

use super::routes::{
    Hop, adjacency, can_extend, conservation_bound, empty_is_complete, quote_route,
};
use super::{
    CostBreakdown, CostError, CostedProblem, Counts, NetValue, RoutePlan, VerifiedRoutePlan,
    evaluate_costed,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExactStatus {
    Optimal,
    Infeasible,
    SearchLimit,
}

#[derive(Debug, Serialize)]
pub struct ExactResult {
    pub status: ExactStatus,
    pub best: Option<VerifiedRoutePlan>,
    /// The optimum after exhaustion, or a conservation upper bound at the search limit.
    pub upper_bound: Option<NetValue>,
    pub nodes: u64,
}

/// Enumerate bounded simple routes, their execution order, and all integer sizes.
///
/// Reserve this search for small amounts and markets. At the node limit a
/// verified incumbent and a conservative integer bound may still be returned.
pub fn solve_exact(problem: &CostedProblem, max_nodes: u64) -> Result<ExactResult, CostError> {
    problem.validate()?;
    let mut best = empty_is_complete(problem).then(|| (NetValue::default(), RoutePlan::default()));
    let ceiling = conservation_bound(problem);
    let mut budget = Budget {
        used: 0,
        max: max_nodes,
    };
    if best.as_ref().is_some_and(|(score, _)| *score == ceiling) {
        return finish(problem, best, ceiling, ExactStatus::Optimal, budget);
    }
    let Some(shapes) = catalog(problem, &mut budget) else {
        return finish(problem, best, ceiling, ExactStatus::SearchLimit, budget);
    };
    if shapes.is_empty() {
        let status = if best.is_some() {
            ExactStatus::Optimal
        } else {
            ExactStatus::Infeasible
        };
        return finish(problem, best, ceiling, status, budget);
    }
    let mut order = vec![0];
    while let Some(&last) = order.last() {
        if last == shapes.len() {
            order.pop();
            if let Some(parent) = order.last_mut() {
                *parent += 1;
            }
            continue;
        }
        if !budget.take() {
            return finish(problem, best, ceiling, ExactStatus::SearchLimit, budget);
        }
        let sequence: Vec<_> = order
            .iter()
            .map(|&index| shapes[index].as_slice())
            .collect();
        let Some((costs, capital)) = fund_sequence(problem, &sequence) else {
            *order.last_mut().unwrap() += 1;
            continue;
        };
        if !search_sizes(problem, &sequence, costs, capital, &mut budget, &mut best) {
            return finish(problem, best, ceiling, ExactStatus::SearchLimit, budget);
        }
        if best.as_ref().is_some_and(|(score, _)| *score == ceiling) {
            return finish(problem, best, ceiling, ExactStatus::Optimal, budget);
        }
        if order.len() < problem.limits.max_routes {
            order.push(0);
        } else {
            *order.last_mut().unwrap() += 1;
        }
    }
    let status = if best.is_some() {
        ExactStatus::Optimal
    } else {
        ExactStatus::Infeasible
    };
    finish(problem, best, ceiling, status, budget)
}

fn fund_sequence(problem: &CostedProblem, sequence: &[&[Hop]]) -> Option<(CostBreakdown, Amount)> {
    let pools: HashSet<_> = sequence
        .iter()
        .flat_map(|shape| shape.iter().map(|hop| hop.pool))
        .collect();
    if pools.len() > problem.limits.max_pools {
        return None;
    }
    let counts = Counts {
        routes: sequence.len(),
        pools: pools.len(),
        swaps: sequence.iter().map(|shape| shape.len()).sum(),
    };
    let costs = problem.charges.calculate(counts).ok()?;
    let capital = problem.trading_capital(costs).ok()?;
    Some((costs, capital))
}

fn search_sizes(
    problem: &CostedProblem,
    sequence: &[&[Hop]],
    costs: CostBreakdown,
    capital: Amount,
    budget: &mut Budget,
    best: &mut Option<(NetValue, RoutePlan)>,
) -> bool {
    let (source, _) = problem.problem.objective.funding();
    let exact = matches!(
        problem.problem.objective,
        Objective::Swap {
            input: InputLimit::Exact(_),
            ..
        }
    );
    let state = Replay::with_funding(&problem.problem, capital);
    let mut frames = vec![Frame::new(state, source, exact && sequence.len() == 1)];
    let mut prefix = Vec::new();
    while !frames.is_empty() {
        let depth = frames.len() - 1;
        let frame = &mut frames[depth];
        let Some(input) = frame.next() else {
            frames.pop();
            prefix.pop();
            continue;
        };
        if !budget.take() {
            return false;
        }
        let Some((route, _)) = quote_route(&problem.problem, &frame.state, sequence[depth], input)
        else {
            continue;
        };
        let mut state = frame.state.clone();
        if route.swaps.iter().any(|&step| state.apply(step).is_err()) {
            continue;
        }
        if depth + 1 == sequence.len() {
            // Actual starting capital reflects every fee, even fees for subsequent routes.
            let Ok(gross) = state.finish() else {
                continue;
            };
            let score = NetValue::from_gross(gross.score, costs.total);
            if best.as_ref().is_none_or(|(value, _)| score > *value) {
                let mut routes = prefix.clone();
                routes.push(route);
                *best = Some((score, RoutePlan { routes }));
            }
        } else {
            prefix.push(route);
            frames.push(Frame::new(
                state,
                source,
                exact && depth + 2 == sequence.len(),
            ));
        }
    }
    true
}

fn finish(
    problem: &CostedProblem,
    best: Option<(NetValue, RoutePlan)>,
    ceiling: NetValue,
    status: ExactStatus,
    budget: Budget,
) -> Result<ExactResult, CostError> {
    let best = best
        .map(|(_, plan)| {
            let evaluation = evaluate_costed(problem, &plan)?;
            Ok::<_, CostError>(VerifiedRoutePlan { plan, evaluation })
        })
        .transpose()?;
    let upper_bound = match status {
        ExactStatus::Optimal => best.as_ref().map(|candidate| candidate.evaluation.net),
        ExactStatus::SearchLimit => Some(ceiling),
        ExactStatus::Infeasible => None,
    };
    Ok(ExactResult {
        status,
        best,
        upper_bound,
        nodes: budget.used,
    })
}

struct Budget {
    used: u64,
    max: u64,
}

impl Budget {
    fn take(&mut self) -> bool {
        if self.used == self.max {
            return false;
        }
        self.used += 1;
        true
    }
}

fn catalog(problem: &CostedProblem, budget: &mut Budget) -> Option<Vec<Vec<Hop>>> {
    let max_hops = problem
        .limits
        .max_hops_per_route
        .min(problem.limits.max_pools);
    if max_hops == 0
        || problem.limits.max_routes == 0
        || problem.problem.objective.funding().1.is_zero()
    {
        return Some(Vec::new());
    }
    let edges = adjacency(&problem.problem);
    let (source, _) = problem.problem.objective.funding();
    let target = problem.problem.objective.settlement_token();
    let mut result = Vec::new();
    let mut path = Vec::new();
    let mut stack = vec![(source, 0)];
    while let Some((token, index)) = stack.last_mut() {
        let Some(&hop) = edges[token.index()].get(*index) else {
            stack.pop();
            path.pop();
            continue;
        };
        *index += 1;
        if !budget.take() {
            return None;
        }
        if (hop.to == source && source != target) || !can_extend(&path, hop) {
            continue;
        }
        if hop.to == target {
            let mut shape = path.clone();
            shape.push(hop);
            result.push(shape);
        } else if path.len() + 1 < max_hops {
            path.push(hop);
            stack.push((hop.to, 0));
        }
    }
    Some(result)
}

struct Frame<'a> {
    state: Replay<'a>,
    available: Amount,
    cursor: Option<Amount>,
}

impl<'a> Frame<'a> {
    fn new(state: Replay<'a>, source: TokenId, spend_all: bool) -> Self {
        let available = state.balance(source);
        let cursor =
            (!available.is_zero()).then_some(if spend_all { available } else { Amount::ONE });
        Self {
            state,
            available,
            cursor,
        }
    }

    fn next(&mut self) -> Option<Amount> {
        let input = self.cursor.take()?;
        if input < self.available {
            self.cursor = Some(input + Amount::ONE);
        }
        Some(input)
    }
}

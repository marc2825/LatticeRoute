use std::collections::VecDeque;

use ruint::aliases::U384;
use thiserror::Error;

use crate::evaluation::Replay;
use crate::{
    Amount, EvaluationError, InputLimit, Objective, Problem, ProblemError, Swap, SwapError,
    TokenId, TradePlan,
};

use super::ContinuousSwap;

#[derive(Debug, Error)]
pub enum PlanError {
    #[error("the continuous trades contain no usable path between the requested tokens")]
    NoPath,
    #[error(transparent)]
    InvalidProblem(#[from] ProblemError),
    #[error(transparent)]
    InvalidPlan(#[from] EvaluationError),
}

pub(super) fn build(problem: &Problem, trades: &[ContinuousSwap]) -> Result<TradePlan, PlanError> {
    match problem.objective {
        Objective::Swap {
            token_in,
            token_out,
            input,
        } => build_swap(problem, token_in, token_out, input, trades),
        Objective::Arbitrage { token, capital } => build_cycle(problem, token, capital, trades),
    }
}

fn build_swap(
    problem: &Problem,
    source: TokenId,
    target: TokenId,
    input: InputLimit,
    trades: &[ContinuousSwap],
) -> Result<TradePlan, PlanError> {
    if input.amount().is_zero() {
        return Ok(TradePlan::default());
    }
    let active = trades
        .iter()
        .filter(|t| t.token_in != target && t.token_out != source);
    let mut graph = FlowGraph::new(problem, active);
    let remaining_hops = graph.distances(target, true);
    if remaining_hops[source.index()] == usize::MAX {
        return match input {
            InputLimit::AtMost(_) => Ok(TradePlan::default()),
            InputLimit::Exact(_) => Err(PlanError::NoPath),
        };
    }
    let mut order = graph.topological_order(source, &remaining_hops);
    if order.is_none() {
        // A shortest-path orientation keeps a route while removing cyclic dependencies.
        graph = FlowGraph::new(
            problem,
            graph.trades.iter().copied().filter(|t| {
                remaining_hops[t.token_out.index()] < remaining_hops[t.token_in.index()]
            }),
        );
        order = graph.topological_order(source, &remaining_hops);
    }
    let mut state = Replay::new(problem)?;
    let mut plan = TradePlan::default();
    for token in order.ok_or(PlanError::NoPath)? {
        if token == target {
            continue;
        }
        let edges = graph.outgoing[token.index()]
            .iter()
            .map(|&e| graph.trades[e])
            .filter(|t| remaining_hops[t.token_out.index()] != usize::MAX);
        allocate(&mut state, &mut plan, token, edges)?;
    }
    Ok(plan)
}

fn allocate<'a>(
    state: &mut Replay<'_>,
    plan: &mut TradePlan,
    token: TokenId,
    edges: impl Iterator<Item = &'a ContinuousSwap> + Clone,
) -> Result<(), EvaluationError> {
    let available = state.balance(token);
    if available.is_zero() {
        return Ok(());
    }
    let Some((main_index, main)) = edges
        .clone()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.amount_in.total_cmp(&b.amount_in))
    else {
        return Ok(()); // Settlement checks catch unreachable inventory.
    };
    let sum: f64 = edges.clone().map(|t| t.amount_in).sum();
    let mut remaining = available;
    for (index, trade) in edges.enumerate() {
        if index == main_index {
            continue;
        }
        let amount_in = proportional_amount(available, trade.amount_in / sum).min(remaining);
        if amount_in.is_zero() {
            continue;
        }
        match append(state, plan, trade, amount_in) {
            Ok(_) => remaining -= amount_in,
            Err(SwapError::ZeroOutput) => {}
            Err(reason) => {
                return Err(EvaluationError::InvalidSwap {
                    index: plan.swaps.len(),
                    reason,
                });
            }
        }
    }
    if !remaining.is_zero() {
        append(state, plan, main, remaining).map_err(|reason| EvaluationError::InvalidSwap {
            index: plan.swaps.len(),
            reason,
        })?;
    }
    Ok(())
}

fn proportional_amount(amount: Amount, fraction: f64) -> Amount {
    const SCALE: u64 = 1 << 52;
    let weight = (fraction * SCALE as f64).floor() as u64;
    Amount::from(U384::from(amount) * U384::from(weight) / U384::from(SCALE))
}

fn build_cycle(
    problem: &Problem,
    entry: TokenId,
    capital: Amount,
    trades: &[ContinuousSwap],
) -> Result<TradePlan, PlanError> {
    let graph = FlowGraph::new(problem, trades.iter());
    let distance = graph.distances(entry, true);
    let mut starts: Vec<_> = graph.outgoing[entry.index()]
        .iter()
        .map(|&e| graph.trades[e])
        .filter(|trade| distance[trade.token_out.index()] != usize::MAX)
        .collect();
    starts.sort_unstable_by(|a, b| {
        b.amount_in
            .total_cmp(&a.amount_in)
            .then_with(|| a.pool.0.cmp(&b.pool.0))
    });
    let mut best_plan = TradePlan::default();
    let mut best_balance = capital;

    // Try a small set of funded cycles from the continuous support.
    for first in starts.into_iter().take(16) {
        let mut cycle = vec![first];
        let mut current = first.token_out;
        while current != entry {
            let next = graph.outgoing[current.index()]
                .iter()
                .map(|&e| graph.trades[e])
                .filter(|t| distance[t.token_out.index()] < distance[current.index()])
                .max_by(|a, b| a.amount_in.total_cmp(&b.amount_in))
                .ok_or(PlanError::NoPath)?;
            cycle.push(next);
            current = next.token_out;
        }
        let mut size = Amount::try_from(first.amount_in.floor())
            .unwrap_or(Amount::MAX)
            .min(capital);
        for _ in 0..8 {
            if size.is_zero() {
                break;
            }
            let mut state = Replay::new(problem)?;
            let mut plan = TradePlan::default();
            let mut amount = size;
            let replay: Result<(), SwapError> = cycle.iter().try_for_each(|trade| {
                amount = append(&mut state, &mut plan, trade, amount)?;
                Ok(())
            });
            if replay.is_ok() && state.balance(entry) > best_balance {
                best_balance = state.balance(entry);
                best_plan = plan;
            }
            size >>= 1;
        }
    }
    Ok(best_plan)
}

fn append(
    state: &mut Replay<'_>,
    plan: &mut TradePlan,
    trade: &ContinuousSwap,
    amount_in: Amount,
) -> Result<Amount, SwapError> {
    let swap = Swap {
        pool: trade.pool,
        token_in: trade.token_in,
        amount_in,
        min_amount_out: Amount::ZERO,
    };
    let (_, amount_out) = state.apply(swap)?;
    plan.swaps.push(Swap {
        min_amount_out: amount_out,
        ..swap
    });
    Ok(amount_out)
}

struct FlowGraph<'a> {
    trades: Vec<&'a ContinuousSwap>,
    outgoing: Vec<Vec<usize>>,
    incoming: Vec<Vec<usize>>,
}

impl<'a> FlowGraph<'a> {
    fn new(problem: &Problem, trades: impl Iterator<Item = &'a ContinuousSwap>) -> Self {
        let token_count = problem.market.token_count as usize;
        let mut graph = Self {
            trades: Vec::new(),
            outgoing: vec![Vec::new(); token_count],
            incoming: vec![Vec::new(); token_count],
        };
        for trade in trades.filter(|t| t.amount_in.is_finite() && t.amount_in > 0.0) {
            let index = graph.trades.len();
            graph.trades.push(trade);
            graph.outgoing[trade.token_in.index()].push(index);
            graph.incoming[trade.token_out.index()].push(index);
        }
        graph
    }

    fn distances(&self, start: TokenId, reverse: bool) -> Vec<usize> {
        let mut distance = vec![usize::MAX; self.incoming.len()];
        distance[start.index()] = 0;
        let edges = if reverse {
            &self.incoming
        } else {
            &self.outgoing
        };
        let mut queue = VecDeque::from([start]);
        while let Some(token) = queue.pop_front() {
            for &index in &edges[token.index()] {
                let trade = self.trades[index];
                let next = if reverse {
                    trade.token_in
                } else {
                    trade.token_out
                };
                if distance[next.index()] == usize::MAX {
                    distance[next.index()] = distance[token.index()] + 1;
                    queue.push_back(next);
                }
            }
        }
        distance
    }

    fn topological_order(&self, start: TokenId, to_target: &[usize]) -> Option<Vec<TokenId>> {
        let from_start = self.distances(start, false);
        let active = |token: TokenId| {
            from_start[token.index()] != usize::MAX && to_target[token.index()] != usize::MAX
        };
        let mut incoming = vec![0_usize; self.incoming.len()];
        for trade in &self.trades {
            if active(trade.token_in) && active(trade.token_out) {
                incoming[trade.token_out.index()] += 1;
            }
        }
        let mut queue = VecDeque::from([start]);
        let mut result = Vec::new();
        while let Some(token) = queue.pop_front() {
            result.push(token);
            for &edge in &self.outgoing[token.index()] {
                let to = self.trades[edge].token_out;
                if active(to) {
                    incoming[to.index()] -= 1;
                    if incoming[to.index()] == 0 {
                        queue.push_back(to);
                    }
                }
            }
        }
        let count = (0..incoming.len())
            .filter(|&i| active(TokenId(i as u32)))
            .count();
        (count == result.len()).then_some(result)
    }
}

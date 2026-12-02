use std::time::{Duration, Instant};

use serde::Serialize;

use crate::dual::{self, DualOptions, DualSolution, DualStatus, NumericalUpperBound};
use crate::{Amount, Objective, TokenId};

use super::routes::{
    Hop, Trial, adjacency, can_extend, conservation_bound, distances, empty_is_complete,
    minimum_counts, quote_hop, route_funds, try_route,
};
use super::{
    CostError, CostedProblem, Counts, NetValue, Prefix, RoutePlan, VerifiedRoutePlan,
    evaluate_costed, replay_routes,
};

#[derive(Clone, Copy, Debug)]
pub struct HybridOptions {
    pub dual: DualOptions,
    pub path_beam_width: usize,
    pub route_candidates: usize,
    pub plan_beam_width: usize,
    /// Combined limit for extending paths and evaluating integer allocations.
    pub node_limit: u64,
}

impl Default for HybridOptions {
    fn default() -> Self {
        Self {
            dual: DualOptions::default(),
            path_beam_width: 32,
            route_candidates: 24,
            plan_beam_width: 12,
            node_limit: 40_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HybridStatus {
    CandidateFound,
    NoCandidate,
    SearchLimit,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct HybridTimings {
    pub dual_solve: Duration,
    pub search_and_build: Duration,
    pub verify: Duration,
    pub total: Duration,
}

#[derive(Debug, Serialize)]
pub struct HybridResult {
    pub status: HybridStatus,
    pub best: Option<VerifiedRoutePlan>,
    pub integer_upper_bound: NetValue,
    pub gross_dual: Option<NumericalUpperBound>,
    pub net_dual_estimate: Option<NumericalUpperBound>,
    pub dual_status: Option<DualStatus>,
    pub dual_error: Option<String>,
    pub route_candidates: usize,
    pub nodes: u64,
    pub timings: HybridTimings,
}

pub fn solve_hybrid(
    problem: &CostedProblem,
    options: HybridOptions,
) -> Result<HybridResult, CostError> {
    let start = Instant::now();
    problem.validate()?;
    if options.path_beam_width == 0 || options.route_candidates == 0 || options.plan_beam_width == 0
    {
        return Err(CostError::InvalidSearchOptions);
    }
    let dual_start = Instant::now();
    let dual = dual::solve_dual(&problem.problem, options.dual);
    let dual_solve = dual_start.elapsed();

    let search_start = Instant::now();
    let integer_upper_bound = conservation_bound(problem);
    let mut best = empty_is_complete(problem).then(RankedPlan::default);
    let hints = Hints::new(problem, dual.as_ref().ok());
    let mut nodes = 0;
    let mut limit = false;
    let mut candidate_count = 0;
    if best.as_ref().is_none_or(|b| b.net < integer_upper_bound) {
        let empty = RoutePlan::default();
        let prefix = replay_routes(problem, &empty)?;
        let route_limit = options.node_limit / 2;
        let (routes, path_limit) =
            generate(problem, &prefix, &hints, options, route_limit, &mut nodes);
        candidate_count = routes.len();
        let plan_limit = search_plans(problem, &hints, &routes, options, &mut nodes, &mut best)?;
        limit = path_limit || plan_limit;
    }
    let search_and_build = search_start.elapsed();

    let verify_start = Instant::now();
    let best = best
        .map(|best| {
            let evaluation = evaluate_costed(problem, &best.plan)?;
            debug_assert_eq!(evaluation.net, best.net);
            Ok::<_, CostError>(VerifiedRoutePlan {
                plan: best.plan,
                evaluation,
            })
        })
        .transpose()?;
    let verify = verify_start.elapsed();
    let status = if limit {
        HybridStatus::SearchLimit
    } else if best.is_some() {
        HybridStatus::CandidateFound
    } else {
        HybridStatus::NoCandidate
    };
    let gross_dual = dual.as_ref().ok().map(|d| d.bound);
    let net_dual_estimate = gross_dual
        .zip(problem.charges.calculate(minimum_counts(problem)).ok())
        .map(|(mut bound, costs)| {
            bound.estimate = (bound.estimate - f64::from(costs.total)).max(0.0);
            bound
        });
    Ok(HybridResult {
        status,
        best,
        integer_upper_bound,
        gross_dual,
        net_dual_estimate,
        dual_status: dual.as_ref().ok().map(|d| d.status),
        dual_error: dual.err().map(|e| e.to_string()),
        route_candidates: candidate_count,
        nodes,
        timings: HybridTimings {
            dual_solve,
            search_and_build,
            verify,
            total: start.elapsed(),
        },
    })
}

struct Hints {
    prices: Vec<f64>,
    inputs: Vec<Option<(TokenId, f64)>>,
}

impl Hints {
    fn new(problem: &CostedProblem, dual: Option<&DualSolution>) -> Self {
        let mut inputs = vec![None; problem.problem.market.pools.len()];
        let prices = if let Some(dual) = dual {
            for trade in &dual.trades {
                inputs[trade.pool.index()] = Some((trade.token_in, trade.amount_in));
            }
            dual.prices.clone()
        } else {
            vec![1.0; problem.problem.market.token_count as usize]
        };
        Self { prices, inputs }
    }

    fn input(&self, hop: Hop) -> f64 {
        match self.inputs[hop.pool.index()] {
            Some((from, size)) if from == hop.from => size,
            _ => 0.0,
        }
    }
}

struct RankedPath {
    hops: Vec<Hop>,
    out: Amount,
    rank: f64,
    flow_value: f64,
}

fn generate(
    problem: &CostedProblem,
    prefix: &Prefix<'_>,
    hints: &Hints,
    options: HybridOptions,
    budget: u64,
    nodes: &mut u64,
) -> (Vec<Vec<Hop>>, bool) {
    let market = &problem.problem;
    let (source, capital) = market.objective.funding();
    let target = market.objective.settlement_token();
    let max_hops = problem
        .limits
        .max_hops_per_route
        .min(problem.limits.max_pools)
        .min(market.market.token_count as usize);
    if max_hops == 0 || problem.limits.max_routes == 0 || capital.is_zero() {
        return (Vec::new(), false);
    }
    let adjacency = adjacency(market);
    let distance = distances(target, &adjacency);
    let probe = (capital >> 2usize).max(Amount::ONE);
    let max_hint = f64::from(probe) * hints.prices[source.index()];
    let mut beam = vec![RankedPath {
        hops: Vec::new(),
        out: probe,
        rank: 0.0,
        flow_value: 0.0,
    }];
    let mut complete = Vec::new();
    let mut limited = false;
    'layers: for depth in 0..max_hops {
        let mut next = Vec::new();
        for path in beam {
            let token = path.hops.last().map_or(source, |hop| hop.to);
            for &hop in &adjacency[token.index()] {
                if *nodes == budget {
                    limited = true;
                    break 'layers;
                }
                *nodes += 1;
                if (hop.to == source && source != target)
                    || distance[hop.to.index()] > max_hops - depth - 1
                    || !can_extend(&path.hops, hop)
                {
                    continue;
                }
                let out = quote_hop(market, &prefix.state, hop, path.out).unwrap_or(Amount::ZERO);
                let usage = Counts {
                    routes: 1,
                    pools: depth + 1,
                    swaps: depth + 1,
                };
                let Ok(costs) = problem.charges.calculate(usage) else {
                    continue;
                };
                if problem.trading_capital(costs).is_err() {
                    continue;
                }
                let flow_value = path
                    .flow_value
                    .max(hints.input(hop) * hints.prices[token.index()]);
                let rank = f64::from(out) * hints.prices[hop.to.index()] - f64::from(costs.total)
                    + 0.10 * flow_value.min(max_hint);
                if hop.to == target {
                    retain_path(
                        &mut complete,
                        &path,
                        hop,
                        out,
                        rank,
                        flow_value,
                        options.route_candidates,
                    );
                } else {
                    retain_path(
                        &mut next,
                        &path,
                        hop,
                        out,
                        rank,
                        flow_value,
                        options.path_beam_width,
                    );
                }
            }
        }
        if next.is_empty() {
            break;
        }
        beam = next;
    }
    (complete.into_iter().map(|p| p.hops).collect(), limited)
}

fn retain_path(
    paths: &mut Vec<RankedPath>,
    previous: &RankedPath,
    hop: Hop,
    out: Amount,
    rank: f64,
    flow_value: f64,
    width: usize,
) {
    let index = paths.partition_point(|p| p.rank.total_cmp(&rank).is_ge());
    if index < width {
        if paths.len() == width {
            paths.pop();
        }
        let mut hops = previous.hops.clone();
        hops.push(hop);
        paths.insert(
            index,
            RankedPath {
                hops,
                out,
                rank,
                flow_value,
            },
        );
    }
}

#[derive(Default)]
struct RankedPlan {
    plan: RoutePlan,
    net: NetValue,
    rank: f64,
}

fn search_plans(
    problem: &CostedProblem,
    hints: &Hints,
    routes: &[Vec<Hop>],
    options: HybridOptions,
    nodes: &mut u64,
    best: &mut Option<RankedPlan>,
) -> Result<bool, CostError> {
    let mut beam = vec![RankedPlan::default()];
    let source = problem.problem.objective.funding().0;
    let swap = matches!(problem.problem.objective, Objective::Swap { .. });
    for depth in 0..problem.limits.max_routes {
        let mut next = Vec::new();
        for candidate in beam {
            let prefix = replay_routes(problem, &candidate.plan)?;
            for route in routes {
                let Some(funds) = route_funds(problem, &prefix, route) else {
                    continue;
                };
                let available = funds.available;
                if available.is_zero() {
                    continue;
                }
                let mut sizes = candidate_sizes(available, hints.input(route[0]));
                let mut visited = Vec::new();
                let mut local_best = None::<(NetValue, Amount)>;
                let mut step = available >> 3usize;
                // After sampling fractions and the dual size, refine the best
                // funded amount for each route.
                for _ in 0..6 {
                    sizes.sort_unstable();
                    sizes.dedup();
                    for input in sizes.drain(..) {
                        if input.is_zero() || visited.contains(&input) {
                            continue;
                        }
                        visited.push(input);
                        if *nodes == options.node_limit {
                            return Ok(true);
                        }
                        *nodes += 1;
                        if let Some(trial) = try_route(problem, &prefix, route, funds, input) {
                            if local_best.is_none_or(|(net, _)| trial.net > net) {
                                local_best = Some((trial.net, input));
                            }
                            let has_funds = input < available || !swap;
                            let can_continue = has_funds && depth + 1 < problem.limits.max_routes;
                            let signed_net = f64::from(trial.net.magnitude())
                                * if trial.net.is_negative() { -1.0 } else { 1.0 };
                            // In a partial swap, value the input reserved for later routes.
                            let rank = if swap {
                                signed_net
                                    + f64::from(available - input) * hints.prices[source.index()]
                            } else {
                                signed_net
                            };
                            retain_trial(
                                &mut next,
                                best,
                                &candidate.plan,
                                trial,
                                rank,
                                can_continue,
                                options.plan_beam_width,
                            );
                        }
                    }
                    let Some((_, size)) = local_best else {
                        break;
                    };
                    if step.is_zero() {
                        break;
                    }
                    sizes.push(size.saturating_sub(step));
                    sizes.push(size.saturating_add(step).min(available));
                    step >>= 1;
                }
            }
        }
        if next.is_empty() {
            break;
        }
        beam = next;
    }
    Ok(false)
}

fn candidate_sizes(available: Amount, hint: f64) -> Vec<Amount> {
    if available <= Amount::from(128) {
        return (1..=available.to::<u64>()).map(Amount::from).collect();
    }
    let half = available >> 1usize;
    let mut sizes = vec![
        available,
        available - (available >> 2usize),
        half,
        Amount::ONE,
    ];
    for shift in 2..=10 {
        sizes.push(available >> shift);
    }
    if hint > 0.0 {
        let size = Amount::try_from(hint.floor())
            .unwrap_or(Amount::MAX)
            .min(available);
        sizes.extend([size, size - (size >> 2usize)]);
    }
    sizes
}

fn retain_trial(
    beam: &mut Vec<RankedPlan>,
    best: &mut Option<RankedPlan>,
    prefix: &RoutePlan,
    trial: Trial,
    rank: f64,
    can_continue: bool,
    width: usize,
) {
    let better = trial.complete && best.as_ref().is_none_or(|b| trial.net > b.net);
    let index = beam.partition_point(|p| p.rank.total_cmp(&rank).is_ge());
    let keep = can_continue && index < width;
    if !better && !keep {
        return;
    }
    let mut plan = prefix.clone();
    plan.routes.push(trial.route);
    if better {
        *best = Some(RankedPlan {
            plan: plan.clone(),
            net: trial.net,
            rank,
        });
    }
    if keep {
        if beam.len() == width {
            beam.pop();
        }
        beam.insert(
            index,
            RankedPlan {
                plan,
                net: trial.net,
                rank,
            },
        );
    }
}

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use ruint::aliases::{U384, U512};
use serde::Serialize;

use crate::costs::routes::{Hop, can_extend, distances, graph};
use crate::costs::{Counts, FeeFunding, NetValue, RoutePlan};
use crate::{
    Amount, BalanceChange, InputLimit, Objective, PoolId, Score, Swap, TokenId, TradePlan,
};

use super::{
    MarketDelta, MarketError, MarketEvaluation, MarketPool, MarketProblem, MarketRequest,
    MarketSnapshot, MarketState, MarketStep, PoolState, SnapshotError,
};

const QUOTES_PER_POOL: usize = 128;
const FIRST_DIRECT_POOLS: u64 = 32;

#[derive(Clone, Copy, Debug)]
pub struct MarketSearchOptions {
    /// Maximum number of attempted hop quotes, including cache hits and the timed direct scan.
    pub max_quotes: u64,
    pub path_limit: usize,
    pub beam_width: usize,
    /// Use the exact-input direct solver or constant-product hybrid when the market permits it.
    pub adaptive: bool,
}

impl Default for MarketSearchOptions {
    fn default() -> Self {
        Self {
            max_quotes: 12_000,
            path_limit: 24,
            beam_width: 8,
            adaptive: false,
        }
    }
}

impl MarketSearchOptions {
    fn validate(self) -> Result<(), MarketError> {
        if self.beam_width == 0 || self.path_limit == 0 {
            return Err(MarketError::SearchOptions);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStrategy {
    Mixed,
    Direct,
    ConstantProductHybrid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatus {
    CandidateFound,
    NoCandidate,
    QuoteLimit,
    TimeLimit,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct SearchStats {
    pub quote_requests: u64,
    pub cache_hits: u64,
    pub candidate_paths: usize,
    pub warm_attempted: bool,
    pub warm_feasible: bool,
    pub incumbent_reused: bool,
}

#[derive(Debug, Serialize)]
pub struct VerifiedMarketPlan {
    pub plan: RoutePlan,
    pub evaluation: MarketEvaluation,
}

#[derive(Debug, Serialize)]
pub struct MarketSearchRun {
    pub status: SearchStatus,
    pub strategy: SearchStrategy,
    pub best: Option<VerifiedMarketPlan>,
    pub stats: SearchStats,
    pub search_and_build: Duration,
    pub verify: Duration,
}

#[derive(Debug, Serialize)]
pub struct VerifiedMarketCandidate {
    pub plan: RoutePlan,
    pub score: NetValue,
}

#[derive(Debug, Serialize)]
pub struct TimedMarketSearchRun {
    pub status: SearchStatus,
    pub best: Option<VerifiedMarketCandidate>,
    pub stats: SearchStats,
    pub stages: u8,
    pub setup: Duration,
    pub search_and_build: Duration,
    pub verify: Duration,
}

impl TimedMarketSearchRun {
    fn empty(status: SearchStatus) -> Self {
        Self {
            status,
            best: None,
            stats: SearchStats::default(),
            stages: 0,
            setup: Duration::ZERO,
            search_and_build: Duration::ZERO,
            verify: Duration::ZERO,
        }
    }
}

/// An in-process solver that keeps the graph, unchanged pool quotes, and the last verified plan.
pub struct MarketSearch {
    snapshot: MarketSnapshot,
    workspace: Workspace,
}

impl MarketSearch {
    pub fn new(snapshot: MarketSnapshot) -> Self {
        let workspace = Workspace::new(snapshot.market());
        Self {
            snapshot,
            workspace,
        }
    }

    pub fn snapshot(&self) -> &MarketSnapshot {
        &self.snapshot
    }

    /// Advance atomically and return an inverse delta suitable for a rollback at this revision.
    pub fn apply(&mut self, delta: &MarketDelta) -> Result<MarketDelta, SnapshotError> {
        let undo = self.snapshot.apply_with_undo(delta)?;
        for update in &delta.updates {
            self.workspace.cache[update.pool.index()].clear();
        }
        if let Some(previous) = &mut self.workspace.warm {
            previous.current = false;
        }
        Ok(undo)
    }

    pub fn solve(
        &mut self,
        request: MarketRequest,
        options: MarketSearchOptions,
    ) -> Result<MarketSearchRun, MarketError> {
        request.validate(self.snapshot.market())?;
        self.workspace
            .solve(self.snapshot.market(), request, options, None)
    }

    /// Cooperatively stop the mixed search and return the best verified candidate so far.
    pub fn solve_until(
        &mut self,
        request: MarketRequest,
        options: MarketSearchOptions,
        deadline: Instant,
    ) -> Result<TimedMarketSearchRun, MarketError> {
        let started = Instant::now();
        request.validate(self.snapshot.market())?;
        let setup = started.elapsed();
        let mut run =
            self.workspace
                .solve_until(self.snapshot.market(), request, options, deadline)?;
        run.setup = setup;
        Ok(run)
    }
}

impl MarketProblem {
    pub fn solve_search(
        &self,
        options: MarketSearchOptions,
    ) -> Result<MarketSearchRun, MarketError> {
        self.validate()?;
        Workspace::new(&self.market).solve(&self.market, self.request(), options, None)
    }

    pub fn solve_search_until(
        &self,
        options: MarketSearchOptions,
        deadline: Instant,
    ) -> Result<TimedMarketSearchRun, MarketError> {
        let started = Instant::now();
        self.validate()?;
        if expired(deadline) {
            options.validate()?;
            let mut run = TimedMarketSearchRun::empty(SearchStatus::TimeLimit);
            run.setup = started.elapsed();
            return Ok(run);
        }
        let mut workspace = Workspace::new(&self.market);
        let setup = started.elapsed();
        let mut run = workspace.solve_until(&self.market, self.request(), options, deadline)?;
        run.setup = setup;
        Ok(run)
    }
}

type QuoteCache = HashMap<(usize, Amount), Option<MarketStep>>;

struct PreviousPlan {
    request: MarketRequest,
    plan: RoutePlan,
    score: NetValue,
    current: bool,
}

struct Workspace {
    graph: Vec<Vec<Hop>>,
    cache: Vec<QuoteCache>,
    warm: Option<PreviousPlan>,
    #[cfg(feature = "dual")]
    constant_product_only: bool,
}

impl Workspace {
    fn new(market: &MarketState) -> Self {
        Self {
            graph: graph(
                market.token_count,
                market.pools.iter().map(MarketPool::tokens),
            ),
            cache: (0..market.pools.len()).map(|_| HashMap::new()).collect(),
            warm: None,
            #[cfg(feature = "dual")]
            constant_product_only: market
                .pools
                .iter()
                .all(|p| matches!(p, MarketPool::ConstantProduct(_))),
        }
    }

    fn solve(
        &mut self,
        market: &MarketState,
        request: MarketRequest,
        options: MarketSearchOptions,
        deadline: Option<Instant>,
    ) -> Result<MarketSearchRun, MarketError> {
        options.validate()?;
        let expired = || deadline.is_some_and(expired);
        let started = Instant::now();
        let mut stats = SearchStats::default();
        let mut expected = None;
        let mut limited = false;
        let (strategy, candidate) = if options.adaptive
            && request.limits.max_routes <= 1
            && request.limits.max_hops_per_route <= 1
            && matches!(
                request.objective,
                Objective::Swap {
                    input: InputLimit::Exact(_),
                    ..
                }
            ) {
            (SearchStrategy::Direct, request.direct(market))
        } else if let Some(plan) = self.hybrid(market, request, options)? {
            (SearchStrategy::ConstantProductHybrid, Some(plan))
        } else {
            let mut search = Search {
                market,
                graph: &self.graph,
                cache: &mut self.cache,
                request,
                options,
                deadline,
                stats,
            };
            let warm = self
                .warm
                .as_ref()
                .filter(|previous| previous.request.objective == request.objective)
                .map(|previous| &previous.plan);
            let trial = search.run(warm);
            stats = search.stats;
            limited = stats.quote_requests >= options.max_quotes;
            let plan = trial.map(|trial| {
                expected = Some(trial.net);
                trial.plan
            });
            (SearchStrategy::Mixed, plan)
        };
        let search_and_build = started.elapsed();
        let checking = Instant::now();
        let mut best = candidate
            .filter(|_| !expired())
            .map(|plan| {
                let evaluation = request.evaluate(market, &plan)?;
                if expected.is_some_and(|net| evaluation.net != net) {
                    return Err(MarketError::SearchScore);
                }
                Ok(VerifiedMarketPlan { plan, evaluation })
            })
            .transpose()?;
        if expired() {
            best = None;
        }
        if deadline.is_none()
            && let Some(previous) = self.current_plan(request)
            && best
                .as_ref()
                .is_none_or(|candidate| candidate.evaluation.net < previous.score)
        {
            let evaluation = request.evaluate(market, &previous.plan)?;
            if evaluation.net != previous.score {
                return Err(MarketError::SearchScore);
            }
            best = Some(VerifiedMarketPlan {
                plan: previous.plan.clone(),
                evaluation,
            });
            stats.incumbent_reused = true;
        }
        let verify = checking.elapsed();
        if deadline.is_none()
            || best.as_ref().is_some_and(|candidate| {
                self.current_plan(request)
                    .is_none_or(|previous| candidate.evaluation.net > previous.score)
            })
        {
            self.warm = best.as_ref().map(|best| PreviousPlan {
                request,
                plan: best.plan.clone(),
                score: best.evaluation.net,
                current: true,
            });
        }
        let status = if expired() {
            SearchStatus::TimeLimit
        } else if limited {
            SearchStatus::QuoteLimit
        } else if best.is_some() {
            SearchStatus::CandidateFound
        } else {
            SearchStatus::NoCandidate
        };
        Ok(MarketSearchRun {
            status,
            strategy,
            best,
            stats,
            search_and_build,
            verify,
        })
    }

    fn current_plan(&self, request: MarketRequest) -> Option<&PreviousPlan> {
        self.warm
            .as_ref()
            .filter(|previous| previous.current && previous.request == request)
    }

    fn solve_until(
        &mut self,
        market: &MarketState,
        request: MarketRequest,
        options: MarketSearchOptions,
        deadline: Instant,
    ) -> Result<TimedMarketSearchRun, MarketError> {
        options.validate()?;
        let old_score = self.current_plan(request).map(|plan| plan.score);
        let mut run = TimedMarketSearchRun::empty(SearchStatus::NoCandidate);
        if old_score.is_none() && options.max_quotes != 0 && !expired(deadline) {
            let started = Instant::now();
            let pool_limit = FIRST_DIRECT_POOLS.min(options.max_quotes) as usize;
            let (plan, quotes) = request.scan_direct(market, pool_limit, Some(deadline));
            run.stats.quote_requests = quotes;
            run.search_and_build = started.elapsed();
            if let Some(plan) = plan.filter(|_| !expired(deadline)) {
                let checking = Instant::now();
                let evaluation = request.evaluate(market, &plan)?;
                run.verify = checking.elapsed();
                if !expired(deadline) {
                    run.best = Some(VerifiedMarketCandidate {
                        plan,
                        score: evaluation.net,
                    });
                }
            }
        }
        for cap in [128, 2048, u64::MAX] {
            let max_quotes = cap.min(options.max_quotes - run.stats.quote_requests);
            if max_quotes == 0 || expired(deadline) {
                break;
            }
            let stage = self.solve(
                market,
                request,
                MarketSearchOptions {
                    max_quotes,
                    adaptive: false,
                    ..options
                },
                Some(deadline),
            )?;
            run.stages += 1;
            run.stats.quote_requests += stage.stats.quote_requests;
            run.stats.cache_hits += stage.stats.cache_hits;
            run.stats.candidate_paths = run.stats.candidate_paths.max(stage.stats.candidate_paths);
            run.stats.warm_attempted |= stage.stats.warm_attempted;
            run.stats.warm_feasible |= stage.stats.warm_feasible;
            run.search_and_build += stage.search_and_build;
            run.verify += stage.verify;
        }
        if let Some(previous) = self.current_plan(request)
            && run
                .best
                .as_ref()
                .is_none_or(|seed| previous.score >= seed.score)
        {
            run.best = Some(VerifiedMarketCandidate {
                plan: previous.plan.clone(),
                score: previous.score,
            });
            run.stats.incumbent_reused = old_score == Some(previous.score);
        } else if let Some(seed) = &run.best {
            self.warm = Some(PreviousPlan {
                request,
                plan: seed.plan.clone(),
                score: seed.score,
                current: true,
            });
        }
        run.status = if expired(deadline) {
            SearchStatus::TimeLimit
        } else if run.stats.quote_requests == options.max_quotes {
            SearchStatus::QuoteLimit
        } else if run.best.is_some() {
            SearchStatus::CandidateFound
        } else {
            SearchStatus::NoCandidate
        };
        Ok(run)
    }

    #[cfg(feature = "dual")]
    fn hybrid(
        &self,
        market: &MarketState,
        request: MarketRequest,
        options: MarketSearchOptions,
    ) -> Result<Option<RoutePlan>, MarketError> {
        use crate::costs::{CostedProblem, HybridOptions, solve_hybrid};
        use crate::{Market, Problem};

        if !options.adaptive || !self.constant_product_only {
            return Ok(None);
        }
        let pools = market
            .pools
            .iter()
            .map(|entry| {
                let MarketPool::ConstantProduct(pool) = entry else {
                    unreachable!("constant-product market")
                };
                pool.clone()
            })
            .collect();
        let problem = CostedProblem {
            problem: Problem {
                market: Market {
                    token_count: market.token_count,
                    pools,
                },
                objective: request.objective,
            },
            charges: request.charges,
            limits: request.limits,
            fee_funding: request.fee_funding,
        };
        let options = HybridOptions {
            node_limit: options.max_quotes,
            plan_beam_width: options.beam_width,
            route_candidates: options.path_limit,
            ..Default::default()
        };
        let hybrid = solve_hybrid(&problem, options)?.best;
        let direct = request
            .direct(market)
            .map(|plan| request.evaluate(market, &plan).map(|e| (plan, e.net)))
            .transpose()?;
        Ok(match (hybrid, direct) {
            (Some(hybrid), Some((plan, net))) if net > hybrid.evaluation.net => Some(plan),
            (Some(hybrid), _) => Some(hybrid.plan),
            (None, direct) => direct.map(|(plan, _)| plan),
        })
    }

    #[cfg(not(feature = "dual"))]
    fn hybrid(
        &self,
        _: &MarketState,
        _: MarketRequest,
        _: MarketSearchOptions,
    ) -> Result<Option<RoutePlan>, MarketError> {
        Ok(None)
    }
}

struct Search<'a> {
    market: &'a MarketState,
    graph: &'a [Vec<Hop>],
    cache: &'a mut [QuoteCache],
    request: MarketRequest,
    options: MarketSearchOptions,
    deadline: Option<Instant>,
    stats: SearchStats,
}

fn expired(deadline: Instant) -> bool {
    Instant::now() >= deadline
}

#[derive(Clone, Copy)]
struct Allocation {
    path: usize,
    amount: Amount,
}

#[derive(Clone)]
struct Trial {
    plan: RoutePlan,
    allocations: Vec<Allocation>,
    source_left: Amount,
    spent: Amount,
    output: Amount,
    charges: Amount,
    net: NetValue,
    complete: bool,
}

struct PathQuote {
    hops: Vec<Hop>,
    output: Amount,
    input: Amount,
}

impl Search<'_> {
    fn stopped(&self) -> bool {
        self.stats.quote_requests >= self.options.max_quotes || self.deadline.is_some_and(expired)
    }

    fn run(&mut self, warm: Option<&RoutePlan>) -> Option<Trial> {
        let (source, budget) = self.request.objective.funding();
        let target = self.request.objective.settlement_token();
        let exact = matches!(
            self.request.objective,
            Objective::Swap {
                input: InputLimit::Exact(_),
                ..
            }
        );
        let empty = Trial {
            plan: RoutePlan::default(),
            allocations: vec![],
            source_left: budget,
            spent: Amount::ZERO,
            output: Amount::ZERO,
            charges: Amount::ZERO,
            net: NetValue::default(),
            complete: !exact || budget.is_zero(),
        };
        let mut best = empty.complete.then(|| empty.clone());
        let mut paths = Vec::new();
        if let Some(plan) = warm.filter(|plan| !plan.routes.is_empty()) {
            let allocation = self.recover(plan, &mut paths);
            self.stats.warm_attempted = true;
            if let Some(trial) = self
                .try_plan(&paths, &allocation)
                .filter(|trial| trial.complete)
            {
                self.stats.warm_feasible = true;
                if best.as_ref().is_none_or(|old| trial.net > old.net) {
                    best = Some(trial);
                }
            }
        }
        let depth = self
            .request
            .limits
            .max_hops_per_route
            .min(self.request.limits.max_pools)
            .min(self.graph.len());
        if !budget.is_zero() && depth > 0 && self.request.limits.max_routes > 0 && !self.stopped() {
            self.discover(source, target, budget, depth, &mut paths);
        }
        self.stats.candidate_paths = paths.len();

        let mut beam = vec![empty];
        for step in 0..self.request.limits.max_routes {
            let mut next = Vec::new();
            for prefix in &beam {
                for path in 0..paths.len() {
                    if self.stopped() {
                        return best;
                    }
                    let mut allocation = prefix.allocations.clone();
                    allocation.push(Allocation {
                        path,
                        amount: Amount::ZERO,
                    });
                    let Some(charges) = self.charges(&paths, &allocation) else {
                        continue;
                    };
                    let mut available = prefix.source_left;
                    if self.request.fee_funding == FeeFunding::FromCapital {
                        let Some(room) = available.checked_sub(charges - prefix.charges) else {
                            continue;
                        };
                        available = room;
                    }
                    let last = step + 1 == self.request.limits.max_routes;
                    let sizes = if last && exact {
                        vec![available]
                    } else {
                        let mut values = candidate_sizes(available);
                        let first = paths[path][0];
                        let book = &self.market.pools[first.pool.index()];
                        if matches!(book, MarketPool::OrderBook(_)) {
                            for size in values.clone() {
                                if let Some(adjusted) = book.book_amount(first.input_side, size)
                                    && !values.contains(&adjusted)
                                {
                                    values.push(adjusted);
                                }
                            }
                        }
                        values
                    };
                    for amount in sizes {
                        if self.stopped() {
                            return best;
                        }
                        if amount.is_zero() {
                            continue;
                        }
                        allocation.last_mut().expect("new route").amount = amount;
                        let Some(trial) = self.try_plan(&paths, &allocation) else {
                            continue;
                        };
                        if trial.complete && best.as_ref().is_none_or(|b| trial.net > b.net) {
                            best = Some(trial.clone());
                        }
                        if !last && (source == target || !trial.source_left.is_zero()) {
                            let rank = if source != target {
                                let projected = U512::from(trial.output) * U512::from(budget)
                                    / U512::from(trial.spent);
                                NetValue::difference(
                                    U384::saturating_from(projected),
                                    U384::from(trial.charges),
                                )
                            } else {
                                trial.net
                            };
                            retain(&mut next, rank, trial, self.options.beam_width);
                        }
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            beam = next.into_iter().map(|(_, trial)| trial).collect();
        }
        best
    }

    fn recover(&self, previous: &RoutePlan, paths: &mut Vec<Vec<Hop>>) -> Vec<Allocation> {
        previous
            .routes
            .iter()
            .filter_map(|route| {
                let amount = route.swaps.first()?.amount_in;
                let hops: Vec<Hop> = route
                    .swaps
                    .iter()
                    .map(|swap| {
                        self.graph[swap.token_in.index()]
                            .iter()
                            .find(|hop| hop.pool == swap.pool)
                            .copied()
                    })
                    .collect::<Option<_>>()?;
                let path = add_path(paths, hops);
                Some(Allocation { path, amount })
            })
            .collect()
    }

    fn discover(
        &mut self,
        source: TokenId,
        target: TokenId,
        budget: Amount,
        depth: usize,
        paths: &mut Vec<Vec<Hop>>,
    ) {
        let distance = distances(target, self.graph);
        let per_probe = (self.options.max_quotes / 9).max(1);
        let slots = self.options.path_limit.div_ceil(3);
        let probes = [
            budget,
            (budget >> 2usize).max(Amount::ONE),
            (budget >> 4usize).max(Amount::ONE),
        ];
        let mut previous = Amount::ZERO;
        for input in probes {
            if input == previous {
                continue;
            }
            previous = input;
            let cutoff = self
                .stats
                .quote_requests
                .saturating_add(per_probe)
                .min(self.options.max_quotes);
            let mut frontier = vec![PathQuote {
                hops: vec![],
                output: input,
                input,
            }];
            let mut completed = Vec::new();
            'layers: for layer in 0..depth {
                let mut next = BTreeMap::<u32, Vec<(Amount, PathQuote)>>::new();
                for candidate in frontier {
                    let token = candidate.hops.last().map_or(source, |hop| hop.to);
                    for &hop in &self.graph[token.index()] {
                        if self.stats.quote_requests >= cutoff || self.deadline.is_some_and(expired)
                        {
                            break 'layers;
                        }
                        if (hop.to == source && source != target)
                            || distance[hop.to.index()] > depth - layer - 1
                            || !can_extend(&candidate.hops, hop)
                        {
                            continue;
                        }
                        let amount = if layer == 0 {
                            self.market.pools[hop.pool.index()]
                                .book_amount(hop.input_side, candidate.output)
                                .unwrap_or(candidate.output)
                        } else {
                            candidate.output
                        };
                        let Some(step) = self.quote(hop, amount, None) else {
                            continue;
                        };
                        let mut hops = candidate.hops.clone();
                        hops.push(hop);
                        let output = step.amount_out;
                        let first_input = if layer == 0 { amount } else { candidate.input };
                        let path = PathQuote {
                            hops,
                            output,
                            input: first_input,
                        };
                        if hop.to == target {
                            let Some(charges) = self.charges_one(path.hops.len()) else {
                                continue;
                            };
                            let debit = U384::from(charges)
                                + if source == target {
                                    U384::from(first_input)
                                } else {
                                    U384::ZERO
                                };
                            let rank = NetValue::difference(U384::from(output), debit);
                            retain(&mut completed, rank, path, slots);
                        } else {
                            retain(
                                next.entry(hop.to.0).or_default(),
                                output,
                                path,
                                self.options.beam_width,
                            );
                        }
                    }
                }
                if next.is_empty() {
                    break;
                }
                frontier = next.into_values().flatten().map(|(_, path)| path).collect();
            }
            for (_, path) in completed {
                add_path(paths, path.hops);
            }
        }
        paths.truncate(self.options.path_limit);
    }

    fn charges_one(&self, hops: usize) -> Option<Amount> {
        let charges = self
            .request
            .charges
            .calculate(Counts {
                routes: 1,
                pools: hops,
                swaps: hops,
            })
            .ok()?;
        self.request
            .fee_funding
            .trading_capital(self.request.objective.funding().1, charges)
            .ok()?;
        Some(charges.total)
    }

    fn charges(&self, paths: &[Vec<Hop>], allocations: &[Allocation]) -> Option<Amount> {
        if allocations.len() > self.request.limits.max_routes {
            return None;
        }
        let mut pools = HashSet::new();
        let mut swaps = 0;
        for allocation in allocations {
            let path = &paths[allocation.path];
            if path.len() > self.request.limits.max_hops_per_route {
                return None;
            }
            pools.extend(path.iter().map(|hop| hop.pool));
            swaps += path.len();
        }
        if pools.len() > self.request.limits.max_pools {
            return None;
        }
        let counts = Counts {
            routes: allocations.len(),
            pools: pools.len(),
            swaps,
        };
        let charges = self.request.charges.calculate(counts).ok()?;
        self.request
            .fee_funding
            .trading_capital(self.request.objective.funding().1, charges)
            .ok()?;
        Some(charges.total)
    }

    fn try_plan(&mut self, paths: &[Vec<Hop>], allocations: &[Allocation]) -> Option<Trial> {
        let charges = self.charges(paths, allocations)?;
        let (source, capital) = self.request.objective.funding();
        let arbitrage = source == self.request.objective.settlement_token();
        let funded = if self.request.fee_funding == FeeFunding::FromCapital {
            capital - charges
        } else {
            capital
        };
        let mut carry = funded;
        let mut output = Amount::ZERO;
        let mut states = Vec::<(PoolId, PoolState)>::new();
        let mut plan = RoutePlan::default();
        for allocation in allocations {
            let mut amount = allocation.amount;
            if amount.is_zero() {
                return None;
            }
            carry = carry.checked_sub(amount)?;
            let hops = &paths[allocation.path];
            let mut swaps = Vec::with_capacity(hops.len());
            for &hop in hops {
                let index = states.iter().position(|(pool, _)| *pool == hop.pool);
                let update = self.quote(hop, amount, index.map(|i| states[i].1))?;
                swaps.push(Swap {
                    pool: hop.pool,
                    token_in: hop.from,
                    amount_in: amount,
                    min_amount_out: update.amount_out,
                });
                if let Some(index) = index {
                    states[index].1 = update.state;
                } else {
                    states.push((hop.pool, update.state));
                }
                amount = update.amount_out;
            }
            if arbitrage {
                carry = carry.checked_add(amount)?;
            } else {
                output = output.checked_add(amount)?;
            }
            plan.routes.push(TradePlan { swaps });
        }
        let (gross, spent, complete) = match self.request.objective {
            Objective::Swap { input, .. } => (
                Score::Output(output),
                funded - carry,
                !matches!(input, InputLimit::Exact(_)) || carry.is_zero(),
            ),
            Objective::Arbitrage { .. } => {
                let change = match carry.cmp(&funded) {
                    std::cmp::Ordering::Less => BalanceChange::Loss(funded - carry),
                    std::cmp::Ordering::Equal => BalanceChange::Unchanged,
                    std::cmp::Ordering::Greater => BalanceChange::Gain(carry - funded),
                };
                (Score::Profit(change), Amount::ZERO, true)
            }
        };
        Some(Trial {
            plan,
            allocations: allocations.to_vec(),
            net: NetValue::from_gross(gross, charges),
            source_left: carry,
            spent,
            output,
            complete,
            charges,
        })
    }

    fn quote(&mut self, hop: Hop, amount: Amount, state: Option<PoolState>) -> Option<MarketStep> {
        if self.stopped() {
            return None;
        }
        self.stats.quote_requests += 1;
        let pool = &self.market.pools[hop.pool.index()];
        let run = |state| {
            pool.quote(state, hop.input_side, amount)
                .ok()
                .filter(|step| !step.amount_out.is_zero())
        };
        if let Some(state) = state {
            return run(state);
        }
        let cache = &mut self.cache[hop.pool.index()];
        let key = (hop.input_side, amount);
        if let Some(value) = cache.get(&key) {
            self.stats.cache_hits += 1;
            return *value;
        }
        let value = run(pool.state());
        if cache.len() < QUOTES_PER_POOL {
            cache.insert(key, value);
        }
        value
    }
}

fn candidate_sizes(amount: Amount) -> Vec<Amount> {
    if amount <= Amount::from(16) {
        return (1..=amount.to::<u64>()).rev().map(Amount::from).collect();
    }
    let mut sizes = vec![
        amount,
        amount - (amount >> 2usize),
        amount >> 1usize,
        amount >> 2usize,
        amount >> 3usize,
        amount >> 4usize,
        Amount::ONE,
    ];
    sizes.dedup();
    sizes
}

fn retain<K: Ord, T>(beam: &mut Vec<(K, T)>, rank: K, value: T, limit: usize) {
    let index = beam.partition_point(|(score, _)| score >= &rank);
    if index < limit {
        beam.insert(index, (rank, value));
        beam.truncate(limit);
    }
}

fn add_path(paths: &mut Vec<Vec<Hop>>, hops: Vec<Hop>) -> usize {
    if let Some(index) = paths.iter().position(|p| *p == hops) {
        return index;
    }
    let index = paths.len();
    paths.push(hops);
    index
}

use std::time::{Duration, Instant};

use latticeroute::clmm::{ConcentratedPool, ConcentratedState, TickWindow, sqrt_price_at_tick};
use latticeroute::costs::{ExecutionCharges, FeeFunding, NetValue, RouteLimits, RoutePlan};
use latticeroute::market::{
    MarketPool, MarketProblem, MarketSearch, MarketSearchOptions, MarketSnapshot, MarketState,
    SearchStatus, SearchStrategy,
};
use latticeroute::{
    Amount, ConstantProductPool, InputLimit, Objective, PoolId, Score, Swap, TokenId, TradePlan,
};
use ruint::aliases::U128;

fn pair(tokens: [u32; 2], reserves: [u64; 2]) -> MarketPool {
    MarketPool::ConstantProduct(ConstantProductPool {
        tokens: tokens.map(TokenId),
        reserves: reserves.map(Amount::from),
        fee_bps: 0,
    })
}

fn concentrated(tokens: [u32; 2], liquidity: u64) -> MarketPool {
    MarketPool::Concentrated(ConcentratedPool {
        tokens: tokens.map(TokenId),
        fee_ppm: 0,
        tick_spacing: 200,
        state: ConcentratedState {
            sqrt_price_x96: sqrt_price_at_tick(0).unwrap(),
            tick: 0,
            liquidity: U128::from(liquidity),
            balances: [Amount::from(liquidity * 2); 2],
        },
        window: TickWindow {
            first_word: -1,
            last_word: 0,
            ticks: vec![],
        },
    })
}

fn split() -> MarketProblem {
    MarketProblem {
        market: MarketState {
            token_count: 2,
            pools: vec![pair([0, 1], [10, 10]), concentrated([0, 1], 10)],
        },
        objective: Objective::Swap {
            token_in: TokenId(0),
            token_out: TokenId(1),
            input: InputLimit::Exact(Amount::from(12)),
        },
        limits: RouteLimits {
            max_routes: 2,
            max_pools: 2,
            max_hops_per_route: 1,
        },
        charges: Default::default(),
        fee_funding: Default::default(),
    }
}

fn direct_route(pool: u32, amount: u64) -> TradePlan {
    TradePlan {
        swaps: vec![Swap {
            pool: PoolId(pool),
            token_in: TokenId(0),
            amount_in: Amount::from(amount),
            min_amount_out: Amount::ZERO,
        }],
    }
}

#[test]
fn mixed_split_reaches_the_best_independently_enumerated_small_plan() {
    let problem = split();
    let direct = problem
        .evaluate(&problem.solve_direct().unwrap().unwrap())
        .unwrap();
    let mut exact = direct.net;
    for first in 0..2 {
        for second in 0..2 {
            for amount in 1..12 {
                let plan = RoutePlan {
                    routes: vec![
                        direct_route(first, amount),
                        direct_route(second, 12 - amount),
                    ],
                };
                if let Ok(verdict) = problem.evaluate(&plan) {
                    exact = exact.max(verdict.net);
                }
            }
        }
    }
    let outcome = problem
        .solve_search(MarketSearchOptions::default())
        .unwrap();
    let found = outcome.best.unwrap();
    assert_eq!(found.plan.routes.len(), 2);
    assert_eq!(found.evaluation.net, exact);
    assert!(found.evaluation.net > direct.net);
    assert_eq!(problem.evaluate(&found.plan).unwrap(), found.evaluation);
}

#[test]
fn mixed_paths_and_funded_arbitrage_use_updated_amounts_at_each_hop() {
    let mut problem = split();
    problem.market = MarketState {
        token_count: 3,
        pools: vec![pair([0, 2], [1000, 2000]), concentrated([1, 2], 1000)],
    };
    problem.limits.max_hops_per_route = 2;
    let result = problem
        .solve_search(MarketSearchOptions::default())
        .unwrap()
        .best
        .unwrap();
    assert_eq!(result.plan.routes[0].swaps.len(), 2);
    assert!(matches!(result.evaluation.gross.score, Score::Output(value) if !value.is_zero()));
    problem.market = MarketState {
        token_count: 2,
        pools: vec![pair([0, 1], [1000, 2000]), concentrated([0, 1], 1000)],
    };
    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: Amount::from(100),
    };
    problem.charges = ExecutionCharges {
        fixed_transaction: Amount::from(8),
        ..Default::default()
    };
    problem.fee_funding = FeeFunding::FromCapital;
    let result = problem
        .solve_search(MarketSearchOptions::default())
        .unwrap()
        .best
        .unwrap();
    assert!(result.evaluation.net > NetValue::default());
    assert_eq!(result.evaluation.capital_for_trading, Amount::from(92));
    assert_eq!(problem.evaluate(&result.plan).unwrap(), result.evaluation);
    problem.charges.fixed_transaction = Amount::from(100);
    let empty = problem
        .solve_search(MarketSearchOptions::default())
        .unwrap()
        .best
        .unwrap();
    assert!(empty.plan.routes.is_empty());
}

#[test]
fn warm_session_invalidates_changed_quotes_and_can_roll_back() {
    let before = split();
    let mut after = before.clone();
    after.market.pools[0] = pair([0, 1], [80, 12]);
    let first = MarketSnapshot::new("base".into(), before.market.clone()).unwrap();
    let second = MarketSnapshot::new("fork-a".into(), after.market.clone()).unwrap();
    let delta = first.diff(&second).unwrap();
    let mut search = MarketSearch::new(first.clone());
    let original = search
        .solve(before.request(), Default::default())
        .unwrap()
        .best
        .unwrap()
        .evaluation
        .net;
    let undo = search.apply(&delta).unwrap();
    assert!(search.apply(&delta).is_err());
    assert_eq!(search.snapshot(), &second);
    let warm = search.solve(after.request(), Default::default()).unwrap();
    let cold = after.solve_search(Default::default()).unwrap();
    assert!(warm.stats.warm_attempted);
    assert!(warm.stats.cache_hits > 0);
    let warm = warm.best.unwrap();
    assert_ne!(warm.evaluation.net, original);
    assert_eq!(warm.evaluation.net, cold.best.unwrap().evaluation.net);
    assert_eq!(after.evaluate(&warm.plan).unwrap(), warm.evaluation);

    search.apply(&undo).unwrap();
    assert_eq!(search.snapshot(), &first);
    let restored = search.solve(before.request(), Default::default()).unwrap();
    assert_eq!(restored.best.unwrap().evaluation.net, original);
    let alternative = MarketSnapshot::new("fork-b".into(), after.market.clone()).unwrap();
    search.apply(&first.diff(&alternative).unwrap()).unwrap();
    assert_eq!(search.snapshot(), &alternative);
}

#[test]
fn controlled_budget_and_adaptive_specialization_preserve_verdicts() {
    let mut problem = split();
    let options = MarketSearchOptions {
        max_quotes: 1,
        ..Default::default()
    };
    let limited = problem.solve_search(options).unwrap();
    assert_eq!(limited.status, SearchStatus::QuoteLimit);
    assert_eq!(limited.stats.quote_requests, 1);
    assert!(limited.best.is_none());
    problem.limits.max_routes = 1;
    let fast = problem
        .solve_search(MarketSearchOptions {
            adaptive: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(fast.strategy, SearchStrategy::Direct);
    assert_eq!(
        fast.best.unwrap().evaluation,
        problem
            .evaluate(&problem.solve_direct().unwrap().unwrap())
            .unwrap()
    );
}

#[test]
fn a_verified_incumbent_survives_a_tight_budget_only_for_the_same_revision_and_request() {
    let problem = split();
    let first = MarketSnapshot::new("first".into(), problem.market.clone()).unwrap();
    let mut session = MarketSearch::new(first.clone());
    let request = problem.request();
    let verified = session
        .solve(request, Default::default())
        .unwrap()
        .best
        .unwrap();
    let limited = MarketSearchOptions {
        max_quotes: 0,
        ..Default::default()
    };
    let retained = session.solve(request, limited).unwrap();
    assert_eq!(retained.status, SearchStatus::QuoteLimit);
    assert_eq!(retained.stats.quote_requests, 0);
    assert!(retained.stats.incumbent_reused);
    assert_eq!(retained.best.unwrap().evaluation, verified.evaluation);
    let revised_limits = latticeroute::market::MarketRequest {
        limits: RouteLimits {
            max_routes: 1,
            ..request.limits
        },
        ..request
    };
    let changed = session.solve(revised_limits, limited).unwrap();
    assert!(changed.best.is_none());
    assert!(!changed.stats.incumbent_reused);

    session.solve(request, Default::default()).unwrap();
    let mut market = problem.market.clone();
    market.pools[0] = pair([0, 1], [80, 12]);
    let next = MarketSnapshot::new("next".into(), market).unwrap();
    session.apply(&first.diff(&next).unwrap()).unwrap();
    let changed = session.solve(request, limited).unwrap();
    assert!(changed.best.is_none());
    assert!(!changed.stats.incumbent_reused);
}

#[test]
fn expired_search_returns_only_a_candidate_already_verified_for_this_request() {
    let problem = split();
    let snapshot = MarketSnapshot::new("before".into(), problem.market.clone()).unwrap();
    let mut search = MarketSearch::new(snapshot.clone());
    let request = problem.request();
    let run = search
        .solve_until(request, Default::default(), Instant::now())
        .unwrap();
    assert_eq!(run.status, SearchStatus::TimeLimit);
    assert!(run.best.is_none());
    let previous = search
        .solve(request, Default::default())
        .unwrap()
        .best
        .unwrap();
    let run = search
        .solve_until(request, Default::default(), Instant::now())
        .unwrap();
    assert_eq!(run.status, SearchStatus::TimeLimit);
    assert_eq!(run.stages, 0);
    assert_eq!(run.verify, Duration::ZERO);
    assert!(run.stats.incumbent_reused);
    let best = run.best.unwrap();
    assert_eq!(best.plan, previous.plan);
    assert_eq!(best.score, previous.evaluation.net);

    let next = MarketSnapshot::new("after".into(), problem.market.clone()).unwrap();
    search.apply(&snapshot.diff(&next).unwrap()).unwrap();
    let stale = search
        .solve_until(request, Default::default(), Instant::now())
        .unwrap();
    assert!(stale.best.is_none());
}

#[test]
fn timed_stages_share_one_quote_budget_and_report_independently_verified_scores() {
    let problem = split();
    let options = MarketSearchOptions {
        max_quotes: 200,
        ..Default::default()
    };
    let run = problem
        .solve_search_until(options, Instant::now() + Duration::from_secs(5))
        .unwrap();
    assert!(run.stages > 0);
    assert!(run.stats.quote_requests <= options.max_quotes);
    let best = run.best.unwrap();
    assert_eq!(problem.evaluate(&best.plan).unwrap().net, best.score);
}

#[test]
fn timed_cold_search_can_verify_a_direct_plan_with_one_quote() {
    let problem = split();
    let options = MarketSearchOptions {
        max_quotes: 1,
        ..Default::default()
    };
    let run = problem
        .solve_search_until(options, Instant::now() + Duration::from_secs(5))
        .unwrap();
    assert_eq!(run.status, SearchStatus::QuoteLimit);
    assert_eq!(run.stats.quote_requests, 1);
    assert_eq!(run.stages, 0);
    let best = run.best.unwrap();
    assert_eq!(best.plan.routes, [direct_route(0, 12)]);
    assert_eq!(problem.evaluate(&best.plan).unwrap().net, best.score);
}

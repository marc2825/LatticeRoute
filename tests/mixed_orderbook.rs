use latticeroute::costs::{ExecutionCharges, FeeFunding, RouteLimits, RoutePlan};
use latticeroute::market::{
    DepthChange, MarketPool, MarketProblem, MarketSearch, MarketSnapshot, MarketState,
    OrderBookPool, PoolChange, SnapshotError,
};
use latticeroute::orderbook::{OrderBook, PriceLevel};
use latticeroute::{
    Amount, ConstantProductPool, InputLimit, Objective, PoolId, Score, Swap, TokenId, TradePlan,
};
use ruint::aliases::U384;

fn level(price: u64, lots: u64) -> PriceLevel {
    PriceLevel {
        price: Amount::from(price),
        lots: Amount::from(lots),
    }
}

fn book() -> MarketPool {
    MarketPool::OrderBook(OrderBookPool {
        tokens: [TokenId(0), TokenId(1)],
        balances: [Amount::from(18), Amount::from(93)],
        book: OrderBook {
            base_lot: Amount::from(2),
            fee_bps: 100,
            bids: vec![level(10, 3), level(9, 7)],
            asks: vec![level(11, 1), level(13, 4)],
        },
    })
}

fn product(tokens: [u32; 2], reserves: [u64; 2]) -> MarketPool {
    MarketPool::ConstantProduct(ConstantProductPool {
        tokens: tokens.map(TokenId),
        reserves: reserves.map(Amount::from),
        fee_bps: 0,
    })
}

fn problem() -> MarketProblem {
    MarketProblem {
        market: MarketState {
            token_count: 3,
            pools: vec![book()],
        },
        objective: Objective::Swap {
            token_in: TokenId(0),
            token_out: TokenId(1),
            input: InputLimit::Exact(Amount::from(18)),
        },
        limits: RouteLimits {
            max_routes: 2,
            max_pools: 2,
            max_hops_per_route: 2,
        },
        charges: Default::default(),
        fee_funding: Default::default(),
    }
}

fn swap(pool: u32, token_in: u32, amount: u64) -> Swap {
    Swap {
        pool: PoolId(pool),
        token_in: TokenId(token_in),
        amount_in: Amount::from(amount),
        min_amount_out: Amount::ZERO,
    }
}

#[test]
fn repeated_book_routes_deplete_depth_and_conserve_each_asset() {
    let problem = problem();
    let split = RoutePlan {
        routes: vec![
            TradePlan {
                swaps: vec![swap(0, 0, 9)]
            };
            2
        ],
    };
    let scored = problem.evaluate(&split).unwrap();
    assert_eq!(scored.gross.score, Score::Output(Amount::from(75)));
    assert_eq!(scored.gross.spent_input, Some(Amount::from(18)));
    assert_eq!(scored.gross.fee_numerators[0], U384::from(20_000));
    assert_eq!(
        scored.gross.final_reserves[0],
        [Amount::from(36), Amount::from(18)]
    );
    assert_eq!(scored.order_book_states[0].bids.level, 1);
    assert_eq!(
        scored.order_book_states[0].bids.consumed_lots,
        Amount::from(5)
    );
    assert_eq!(scored.order_book_states[0].asks.level, 0);
    let mut longer = problem;
    longer.objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::Exact(Amount::from(24)),
    };
    let invalid = RoutePlan {
        routes: vec![
            TradePlan {
                swaps: vec![swap(0, 0, 15)],
            },
            split.routes[0].clone(),
        ],
    };
    assert!(
        longer
            .evaluate(&invalid)
            .unwrap_err()
            .to_string()
            .contains("unmatched")
    );
}

#[test]
fn input_limit_and_book_lot_sizing_are_respected_by_both_solvers() {
    let mut problem = problem();
    problem.limits.max_routes = 1;
    let request = |input| Objective::Swap {
        token_in: TokenId(1),
        token_out: TokenId(0),
        input,
    };
    problem.objective = request(InputLimit::AtMost(Amount::from(42)));
    for plan in [
        problem.solve_direct().unwrap().unwrap(),
        problem
            .solve_search(Default::default())
            .unwrap()
            .best
            .unwrap()
            .plan,
    ] {
        let verdict = problem.evaluate(&plan).unwrap();
        assert_eq!(verdict.gross.score, Score::Output(Amount::from(6)));
        assert_eq!(verdict.gross.spent_input, Some(Amount::from(38)));
    }
    problem.objective = request(InputLimit::Exact(Amount::from(42)));
    assert!(problem.solve_direct().unwrap().is_none());
    assert!(
        problem
            .solve_search(Default::default())
            .unwrap()
            .best
            .is_none()
    );
}

#[test]
fn book_and_amm_pass_the_entire_output_in_either_order() {
    let mut problem = problem();
    problem.market.pools.push(product([1, 2], [100, 200]));
    problem.objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(2),
        input: InputLimit::Exact(Amount::from(9)),
    };
    let result = problem
        .solve_search(Default::default())
        .unwrap()
        .best
        .unwrap();
    assert_eq!(result.plan.routes[0].swaps[1].amount_in, Amount::from(39));
    assert_eq!(
        result.evaluation.gross.score,
        Score::Output(Amount::from(56))
    );
    problem.market.pools[1] = product([2, 0], [100, 100]);
    problem.objective = Objective::Swap {
        token_in: TokenId(2),
        token_out: TokenId(1),
        input: InputLimit::Exact(Amount::from(10)),
    };
    let result = problem
        .solve_search(Default::default())
        .unwrap()
        .best
        .unwrap();
    assert_eq!(result.plan.routes[0].swaps[1].amount_in, Amount::from(9));
    assert_eq!(
        result.evaluation.gross.score,
        Score::Output(Amount::from(39))
    );
}

#[test]
fn book_changes_and_reverse_updates_invalidate_warmed_depth() {
    let mut problem = problem();
    problem.market.pools.push(product([0, 1], [100, 120]));
    problem.objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::Exact(Amount::from(9)),
    };
    let before = MarketSnapshot::new("before".into(), problem.market.clone()).unwrap();
    let mut session = MarketSearch::new(before.clone());
    let old = session
        .solve(problem.request(), Default::default())
        .unwrap()
        .best
        .unwrap();
    let MarketPool::OrderBook(depth) = &mut problem.market.pools[0] else {
        panic!()
    };
    depth.book.bids = vec![level(10, 2), level(9, 7)];
    let after = MarketSnapshot::new("after".into(), problem.market.clone()).unwrap();
    let mut delta = before.diff(&after).unwrap();
    let PoolChange::OrderBook {
        bids: Some(DepthChange::Edit { levels }),
        asks: None,
        ..
    } = &delta.updates[0].change
    else {
        panic!()
    };
    assert_eq!(levels, &[level(10, 2)]);
    let undo = session.apply(&delta).unwrap();
    let changed = session
        .solve(problem.request(), Default::default())
        .unwrap()
        .best
        .unwrap();
    assert_eq!(
        changed.evaluation.gross.score,
        Score::Output(Amount::from(38))
    );
    assert_ne!(changed.evaluation, old.evaluation);
    session.apply(&undo).unwrap();
    assert_eq!(session.snapshot(), &before);
    let PoolChange::OrderBook {
        bids: Some(DepthChange::Edit { levels }),
        ..
    } = &mut delta.updates[0].change
    else {
        panic!()
    };
    levels.push(levels[0]);
    assert!(matches!(
        session.apply(&delta),
        Err(SnapshotError::BookEdit(_))
    ));
    assert_eq!(session.snapshot(), &before);
}

#[test]
fn finite_book_custody_and_fees_constrain_a_funded_cycle() {
    let mut problem = problem();
    problem.market.pools.push(product([0, 1], [1000, 1000]));
    problem.fee_funding = FeeFunding::FromCapital;
    problem.charges = ExecutionCharges {
        fixed_transaction: Amount::from(2),
        ..Default::default()
    };
    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: Amount::from(11),
    };
    let run = problem
        .solve_search(Default::default())
        .unwrap()
        .best
        .unwrap();
    assert_eq!(run.evaluation.capital_for_trading, Amount::from(9));
    assert!(run.evaluation.net > Default::default());
    let MarketPool::OrderBook(bad) = &mut problem.market.pools[0] else {
        panic!()
    };
    bad.balances[1] = Amount::from(92);
    assert!(
        problem
            .upper_bound()
            .unwrap_err()
            .to_string()
            .contains("funded balance")
    );
}

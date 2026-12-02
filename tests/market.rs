use latticeroute::clmm::{
    ConcentratedError, ConcentratedPool, ConcentratedState, Tick, TickWindow, sqrt_price_at_tick,
};
use latticeroute::costs::{ExecutionCharges, FeeFunding, RouteLimits, RoutePlan};
use latticeroute::market::{
    MarketPool, MarketProblem, MarketSnapshot, MarketState, PoolChange, SnapshotError, WindowChange,
};
use latticeroute::{
    Amount, BalanceChange, ConstantProductPool, InputLimit, Objective, PoolId, Score, Swap,
    TokenId, TradePlan,
};
use ruint::aliases::U128;

fn concentrated(tick: i32) -> ConcentratedPool {
    ConcentratedPool {
        tokens: [TokenId(0), TokenId(1)],
        fee_ppm: 500,
        tick_spacing: 1,
        state: ConcentratedState {
            sqrt_price_x96: sqrt_price_at_tick(tick).unwrap(),
            tick,
            liquidity: U128::from(1_000_000),
            balances: [Amount::from(1_000_000); 2],
        },
        window: TickWindow {
            first_word: -1,
            last_word: 0,
            ticks: vec![],
        },
    }
}

fn market(pool: ConcentratedPool) -> MarketState {
    MarketState {
        token_count: 2,
        pools: vec![
            MarketPool::ConstantProduct(ConstantProductPool {
                tokens: [TokenId(0), TokenId(1)],
                reserves: [Amount::from(1_000_000), Amount::from(2_000_000)],
                fee_bps: 30,
            }),
            MarketPool::Concentrated(pool),
        ],
    }
}

fn swap(pool: u32, token: u32, amount: Amount) -> Swap {
    Swap {
        pool: PoolId(pool),
        token_in: TokenId(token),
        amount_in: amount,
        min_amount_out: Amount::ZERO,
    }
}

#[test]
fn price_bounds_and_malformed_window_validate_before_arithmetic() {
    assert_eq!(
        sqrt_price_at_tick(-887_272),
        Ok(Amount::from(4_295_128_739u64))
    );
    assert_eq!(sqrt_price_at_tick(0), Ok(Amount::from(1) << 96));
    assert_eq!(
        sqrt_price_at_tick(887_272).unwrap().to_string(),
        "1461446703485210103287273052203988822378723970342"
    );
    assert_eq!(sqrt_price_at_tick(i32::MIN), Err(ConcentratedError::Price));
    let mut pool = concentrated(0);
    pool.tick_spacing = u16::MAX;
    pool.window.first_word = i16::MIN;
    assert_eq!(pool.validate(), Err(ConcentratedError::Window));
}

#[test]
fn coverage_error_is_distinct_from_insufficient_pool_balance() {
    let mut pool = concentrated(0);
    pool.window.first_word = 0;
    let input = Amount::from(1_000);
    assert_eq!(
        pool.quote_exact_input(TokenId(0), input),
        Err(ConcentratedError::MissingWord(-1))
    );
    pool.state.balances[0] = Amount::ZERO;
    assert!(matches!(
        pool.quote_exact_input(TokenId(1), input),
        Err(ConcentratedError::OutputBalance { .. })
    ));
    assert_eq!(
        pool.quote_exact_input(TokenId(1), Amount::MAX),
        Err(ConcentratedError::Input)
    );
}

#[test]
fn a_market_with_incomplete_coverage_has_no_exact_direct_plan() {
    let mut pool = concentrated(0);
    pool.window.first_word = 0;
    let input = Amount::from(1_000);
    let mut problem = MarketProblem {
        market: MarketState {
            token_count: 2,
            pools: vec![MarketPool::Concentrated(pool)],
        },
        objective: Objective::Swap {
            token_in: TokenId(0),
            token_out: TokenId(1),
            input: InputLimit::Exact(input),
        },
        charges: Default::default(),
        limits: RouteLimits {
            max_routes: 1,
            max_pools: 1,
            max_hops_per_route: 1,
        },
        fee_funding: Default::default(),
    };
    assert_eq!(problem.solve_direct().unwrap(), None);
    let plan = RoutePlan {
        routes: vec![TradePlan {
            swaps: vec![swap(0, 0, input)],
        }],
    };
    assert!(problem.evaluate(&plan).is_err());
    problem.objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::AtMost(input),
    };
    let empty = problem.solve_direct().unwrap().unwrap();
    assert!(empty.routes.is_empty());
    assert_eq!(
        problem.evaluate(&empty).unwrap().gross.score,
        Score::Output(Amount::ZERO)
    );
}

#[test]
fn zero_liquidity_and_exact_tick_boundaries_advance_price_correctly() {
    let mut pool = concentrated(0);
    pool.state.liquidity = U128::ZERO;
    pool.window.ticks = vec![Tick {
        index: 2,
        liquidity_net: 1_000_000,
    }];
    let quote = pool
        .quote_exact_input(TokenId(1), Amount::from(1000))
        .unwrap();
    assert_eq!(quote.initialized_ticks_crossed, 1);
    assert_eq!(quote.state.liquidity, U128::from(1_000_000));
    assert!(quote.state.sqrt_price_x96 > sqrt_price_at_tick(2).unwrap());

    let mut pool = concentrated(-1);
    pool.state.sqrt_price_x96 = sqrt_price_at_tick(0).unwrap();
    pool.window.ticks = vec![Tick {
        index: 0,
        liquidity_net: 200_000,
    }];
    let quote = pool
        .quote_exact_input(TokenId(1), Amount::from(1000))
        .unwrap();
    assert_eq!(quote.initialized_ticks_crossed, 1);
    assert_eq!(quote.state.liquidity, U128::from(1_200_000));
}

#[test]
fn mixed_cycle_preserves_balances_and_prefunds_execution_costs() {
    let pool = concentrated(0);
    let problem = MarketProblem {
        market: market(pool.clone()),
        objective: Objective::Arbitrage {
            token: TokenId(0),
            capital: Amount::from(1000),
        },
        charges: ExecutionCharges {
            fixed_transaction: Amount::from(5),
            ..Default::default()
        },
        limits: RouteLimits {
            max_routes: 1,
            max_pools: 2,
            max_hops_per_route: 2,
        },
        fee_funding: FeeFunding::FromCapital,
    };
    let first = swap(0, 0, Amount::from(100));
    let interim = Amount::from(199);
    let close = pool.quote_exact_input(TokenId(1), interim).unwrap();
    let plan = RoutePlan {
        routes: vec![TradePlan {
            swaps: vec![first, swap(1, 1, interim)],
        }],
    };
    let evaluated = problem.evaluate(&plan).unwrap();
    assert_eq!(
        evaluated.gross.score,
        Score::Profit(BalanceChange::Gain(close.amount_out - first.amount_in))
    );
    assert_eq!(evaluated.capital_for_trading, Amount::from(995));
    assert_eq!(evaluated.charges.total, Amount::from(5));
    assert_eq!(evaluated.gross.pools_used, 2);
    assert_eq!(evaluated.gross.final_balances[1], Amount::ZERO);
    for token in 0..2 {
        let initial = problem
            .market
            .pools
            .iter()
            .map(|state| state.balances()[token])
            .sum::<Amount>();
        let final_total = evaluated
            .gross
            .final_reserves
            .iter()
            .map(|reserves| reserves[token])
            .sum::<Amount>();
        let funded = if token == 0 {
            evaluated.capital_for_trading
        } else {
            Amount::ZERO
        };
        assert_eq!(
            initial + funded,
            final_total + evaluated.gross.final_balances[token]
        );
    }
    let mut invalid_plan = plan;
    invalid_plan.routes[0].swaps[1].amount_in += Amount::from(1);
    assert!(problem.evaluate(&invalid_plan).is_err());
}

#[test]
fn repeated_routes_replay_the_updated_concentrated_price() {
    let mut pool = concentrated(0);
    let amount = Amount::from(500);
    let first = pool.quote_exact_input(TokenId(0), amount).unwrap();
    let problem = MarketProblem {
        market: market(pool.clone()),
        objective: Objective::Swap {
            token_in: TokenId(0),
            token_out: TokenId(1),
            input: InputLimit::Exact(amount + amount),
        },
        charges: Default::default(),
        limits: RouteLimits {
            max_routes: 2,
            max_pools: 1,
            max_hops_per_route: 1,
        },
        fee_funding: Default::default(),
    };
    pool.state = first.state;
    let second = pool.quote_exact_input(TokenId(0), amount).unwrap();
    let route = TradePlan {
        swaps: vec![swap(1, 0, amount)],
    };
    let evaluated = problem
        .evaluate(&RoutePlan {
            routes: vec![route.clone(), route],
        })
        .unwrap();
    assert_eq!(evaluated.concentrated_states[0].state, second.state);
    assert_eq!(
        evaluated.gross.score,
        Score::Output(first.amount_out + second.amount_out)
    );
    assert_eq!(evaluated.gross.pools_used, 1);
}

#[test]
fn sparse_tick_delta_and_reserve_update_are_atomic() {
    let mut pool = concentrated(5);
    pool.window.ticks.push(Tick {
        index: 20,
        liquidity_net: -100,
    });
    let mut snapshot = MarketSnapshot::new("one".into(), market(pool.clone())).unwrap();
    pool.window.ticks = vec![Tick {
        index: 30,
        liquidity_net: -100,
    }];
    let mut next = market(pool);
    let MarketPool::ConstantProduct(pair) = &mut next.pools[0] else {
        panic!()
    };
    pair.reserves[0] += Amount::from(2);
    let next = MarketSnapshot::new("two".into(), next).unwrap();
    let delta = snapshot.diff(&next).unwrap();
    let mut invalid = delta.clone();
    let PoolChange::Concentrated {
        window: Some(WindowChange::Edit { remove, .. }),
        ..
    } = &mut invalid.updates[1].change
    else {
        panic!()
    };
    assert_eq!(remove, &[20]);
    remove.push(99);
    let original = snapshot.clone();
    assert_eq!(snapshot.apply(&invalid), Err(SnapshotError::TickEdit(99)));
    assert_eq!(snapshot, original);
    snapshot.apply(&delta).unwrap();
    assert_eq!(snapshot, next);
    assert!(matches!(
        snapshot.apply(&delta),
        Err(SnapshotError::Stale { .. })
    ));
    assert_eq!(snapshot, next);
}

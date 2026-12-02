use latticeroute::{
    Amount, BalanceChange, ConstantProductPool, EvaluationError, InputLimit, Market, Objective,
    PoolId, Problem, ProblemError, Score, Swap, SwapError, TokenId, TradePlan, evaluate,
};
use ruint::aliases::{U384, U512};

fn pool(a: u32, b: u32, x: u64, y: u64, fee_bps: u16) -> ConstantProductPool {
    ConstantProductPool {
        tokens: [TokenId(a), TokenId(b)],
        reserves: [Amount::from(x), Amount::from(y)],
        fee_bps,
    }
}

fn swap(pool: u32, token_in: u32, amount_in: u64) -> Swap {
    Swap {
        pool: PoolId(pool),
        token_in: TokenId(token_in),
        amount_in: Amount::from(amount_in),
        min_amount_out: Amount::ZERO,
    }
}

fn route(input: InputLimit, pools: Vec<ConstantProductPool>) -> Problem {
    Problem {
        market: Market {
            token_count: 3,
            pools,
        },
        objective: Objective::Swap {
            token_in: TokenId(0),
            token_out: TokenId(1),
            input,
        },
    }
}

#[test]
fn replay_updates_shared_reserves_and_conserves_every_token() {
    let problem = route(
        InputLimit::Exact(Amount::from(200)),
        vec![pool(0, 1, 1_000, 1_000, 30)],
    );
    let plan = TradePlan {
        swaps: vec![swap(0, 0, 100), swap(0, 0, 100)],
    };
    let report = evaluate(&problem, &plan).unwrap();
    assert_eq!(report.score, Score::Output(Amount::from(165)));
    assert_eq!(report.spent_input, Some(Amount::from(200)));
    assert_eq!(report.pools_used, 1);
    assert_eq!(
        report.fee_numerators,
        [U384::from(6_000), U384::ZERO, U384::ZERO]
    );
    assert_eq!(
        report.final_reserves,
        [[Amount::from(1_200), Amount::from(835)]]
    );
    for (token, total) in [(0, 1_200), (1, 1_000)] {
        assert_eq!(
            report.final_balances[token] + report.final_reserves[0][token],
            Amount::from(total)
        );
    }
    let [x, y] = report.final_reserves[0];
    assert!(U512::from(x) * U512::from(y) > U512::from(1_000_000));
    assert_eq!(evaluate(&problem, &plan).unwrap(), report);
}

#[test]
fn distinguishes_exact_at_most_and_overspending() {
    let funding = Amount::from(100);
    let mut problem = route(
        InputLimit::Exact(funding),
        vec![pool(0, 1, 1_000, 1_000, 0)],
    );
    let partial = TradePlan {
        swaps: vec![swap(0, 0, 99)],
    };
    assert_eq!(
        evaluate(&problem, &partial),
        Err(EvaluationError::ExactInput {
            expected: funding,
            spent: Amount::from(99),
        })
    );
    problem.objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::AtMost(funding),
    };
    assert_eq!(
        evaluate(&problem, &partial).unwrap().score,
        Score::Output(Amount::from(90))
    );
    assert_eq!(
        evaluate(&problem, &TradePlan::default()).unwrap().score,
        Score::Output(Amount::ZERO)
    );
    let over = TradePlan {
        swaps: vec![swap(0, 0, 99), swap(0, 0, 2)],
    };
    assert!(matches!(
        evaluate(&problem, &over),
        Err(EvaluationError::InvalidSwap {
            index: 1,
            reason: SwapError::InsufficientBalance { .. }
        })
    ));
}

#[test]
fn multi_hop_spends_only_available_inventory_and_settles_intermediates() {
    let problem = route(
        InputLimit::Exact(Amount::from(100)),
        vec![pool(0, 2, 1_000, 1_000, 0), pool(2, 1, 1_000, 1_000, 0)],
    );
    let first = swap(0, 0, 100);
    let second = swap(1, 2, 90);
    assert_eq!(
        evaluate(
            &problem,
            &TradePlan {
                swaps: vec![first, second]
            }
        )
        .unwrap()
        .score,
        Score::Output(Amount::from(82))
    );
    assert!(matches!(
        evaluate(
            &problem,
            &TradePlan {
                swaps: vec![second, first]
            }
        ),
        Err(EvaluationError::InvalidSwap {
            index: 0,
            reason: SwapError::InsufficientBalance { .. }
        })
    ));
    assert!(matches!(
        evaluate(
            &problem,
            &TradePlan {
                swaps: vec![first, swap(1, 2, 89)]
            }
        ),
        Err(EvaluationError::UnsettledBalance {
            token: TokenId(2),
            ..
        })
    ));
}

#[test]
fn computes_signed_funded_arbitrage_profit_and_valid_no_trade() {
    let mut problem = route(
        InputLimit::Exact(Amount::from(100)),
        vec![pool(0, 1, 1_000, 2_000, 30), pool(1, 0, 1_000, 1_000, 30)],
    );
    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: Amount::from(100),
    };
    let gain = TradePlan {
        swaps: vec![swap(0, 0, 100), swap(1, 1, 181)],
    };
    assert_eq!(
        evaluate(&problem, &gain).unwrap().score,
        Score::Profit(BalanceChange::Gain(Amount::from(52)))
    );
    let loss = TradePlan {
        swaps: vec![swap(0, 0, 100), swap(0, 1, 181)],
    };
    assert_eq!(
        evaluate(&problem, &loss).unwrap().score,
        Score::Profit(BalanceChange::Loss(Amount::from(1)))
    );
    assert_eq!(
        evaluate(&problem, &TradePlan::default()).unwrap().score,
        Score::Profit(BalanceChange::Unchanged)
    );
}

#[test]
fn rejects_wrong_direction_missing_pool_and_false_minimum() {
    let problem = route(
        InputLimit::Exact(Amount::from(100)),
        vec![pool(0, 1, 1_000, 1_000, 30)],
    );
    for (step, reason) in [
        (swap(2, 0, 100), SwapError::UnknownPool(PoolId(2))),
        (
            swap(0, 2, 100),
            SwapError::TokenNotInPool {
                pool: PoolId(0),
                token: TokenId(2),
            },
        ),
        (swap(0, 0, 0), SwapError::ZeroInput),
        (
            Swap {
                min_amount_out: Amount::from(91),
                ..swap(0, 0, 100)
            },
            SwapError::MinimumOutput {
                minimum: Amount::from(91),
                actual: Amount::from(90),
            },
        ),
    ] {
        assert_eq!(
            evaluate(&problem, &TradePlan { swaps: vec![step] }),
            Err(EvaluationError::InvalidSwap { index: 0, reason })
        );
    }
}

#[test]
fn rejects_invalid_snapshot_and_zero_output() {
    let mut problem = route(
        InputLimit::Exact(Amount::from(1)),
        vec![pool(0, 1, 1_000, 1, 0)],
    );
    let plan = TradePlan {
        swaps: vec![swap(0, 0, 1)],
    };
    assert_eq!(
        evaluate(&problem, &plan),
        Err(EvaluationError::InvalidSwap {
            index: 0,
            reason: SwapError::ZeroOutput
        })
    );
    problem.market.pools[0].fee_bps = 10_000;
    assert!(matches!(
        evaluate(&problem, &plan),
        Err(EvaluationError::InvalidProblem(
            ProblemError::InvalidFee { .. }
        ))
    ));
    problem.market.pools[0].fee_bps = 0;
    problem.market.pools[0].reserves[1] = Amount::ZERO;
    assert_eq!(
        evaluate(&problem, &plan),
        Err(EvaluationError::InvalidProblem(ProblemError::EmptyReserve(
            PoolId(0)
        )))
    );
}

#[test]
fn widened_formula_handles_large_integer_products_and_checks_state_overflow() {
    let reserve = Amount::from(1) << 255;
    let input = Amount::from(1) << 254;
    let mut problem = route(InputLimit::Exact(input), vec![pool(0, 1, 1, 1, 0)]);
    problem.market.pools[0].reserves = [reserve, reserve];
    let plan = TradePlan {
        swaps: vec![Swap {
            amount_in: input,
            ..swap(0, 0, 1)
        }],
    };
    assert_eq!(
        evaluate(&problem, &plan).unwrap().score,
        Score::Output(reserve / Amount::from(3))
    );
    problem.market.pools[0].reserves[0] = Amount::MAX;
    assert_eq!(
        evaluate(&problem, &plan),
        Err(EvaluationError::InvalidSwap {
            index: 0,
            reason: SwapError::ReserveOverflow
        })
    );

    problem.market.pools = vec![pool(0, 1, 1_000, 10_000, 0), pool(1, 0, 1_000, 100_000, 0)];
    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: Amount::MAX,
    };
    let over = TradePlan {
        swaps: vec![swap(0, 0, 100), swap(1, 1, 909)],
    };
    assert_eq!(
        evaluate(&problem, &over),
        Err(EvaluationError::InvalidSwap {
            index: 1,
            reason: SwapError::BalanceOverflow
        })
    );
}

#[test]
fn json_round_trips_full_width_values_and_rejects_unknown_fields() {
    let problem = route(
        InputLimit::AtMost(Amount::MAX),
        vec![pool(0, 1, 1_000, 1_000, 30)],
    );
    let serialized = serde_json::to_string(&problem).unwrap();
    assert!(serialized.contains(&format!("{:#x}", Amount::MAX)));
    assert_eq!(
        serde_json::from_str::<Problem>(&serialized).unwrap(),
        problem
    );
    assert!(serde_json::from_str::<TradePlan>(r#"{"swaps":[],"score":999999}"#).is_err());
}

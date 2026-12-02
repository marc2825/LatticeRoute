use latticeroute::costs::{
    CostError, CostedProblem, ExactStatus, ExecutionCharges, FeeFunding, GasSchedule, NetValue,
    RouteLimits, RoutePlan, evaluate_costed, solve_exact,
};
use latticeroute::{
    Amount, ConstantProductPool, EvaluationError, InputLimit, Market, Objective, PoolId, Problem,
    Score, Swap, SwapError, TokenId, TradePlan,
};
use ruint::aliases::U384;

fn pool(a: u32, b: u32, x: u64, y: u64, fee_bps: u16) -> ConstantProductPool {
    ConstantProductPool {
        tokens: [TokenId(a), TokenId(b)],
        reserves: [Amount::from(x), Amount::from(y)],
        fee_bps,
    }
}

fn hop(pool: u32, token_in: u32, amount: u64) -> Swap {
    Swap {
        pool: PoolId(pool),
        token_in: TokenId(token_in),
        amount_in: Amount::from(amount),
        min_amount_out: Amount::ZERO,
    }
}

fn exact_swap(amount: u64, pools: Vec<ConstantProductPool>) -> CostedProblem {
    CostedProblem {
        problem: Problem {
            market: Market {
                token_count: 3,
                pools,
            },
            objective: Objective::Swap {
                token_in: TokenId(0),
                token_out: TokenId(1),
                input: InputLimit::Exact(Amount::from(amount)),
            },
        },
        charges: ExecutionCharges::default(),
        limits: RouteLimits {
            max_routes: 2,
            max_pools: 3,
            max_hops_per_route: 2,
        },
        fee_funding: FeeFunding::default(),
    }
}

fn plan(routes: Vec<Vec<Swap>>) -> RoutePlan {
    RoutePlan {
        routes: routes
            .into_iter()
            .map(|swaps| TradePlan { swaps })
            .collect(),
    }
}

#[test]
fn shared_pool_reserves_and_fees_follow_the_ordered_routes() {
    let mut problem = exact_swap(200, vec![pool(0, 1, 1_000, 1_000, 30)]);
    problem.charges = ExecutionCharges {
        fixed_transaction: Amount::from(7),
        fixed_per_pool: Amount::from(11),
        fixed_per_route: Amount::from(3),
        gas: Some(GasSchedule {
            base_units: 10,
            per_pool_units: 2,
            per_route_units: 3,
            per_swap_units: 5,
            price_numerator: Amount::from(2),
            price_denominator: Amount::from(3),
        }),
    };
    let ticket = plan(vec![vec![hop(0, 0, 100)], vec![hop(0, 0, 100)]]);
    let result = evaluate_costed(&problem, &ticket).unwrap();
    assert_eq!(result.gross.score, Score::Output(Amount::from(165)));
    assert_eq!(result.gross.fee_numerators[0], U384::from(6_000));
    assert_eq!(result.gross.pools_used, 1);
    assert_eq!(result.routes_used, 2);
    assert_eq!(result.charges.gas_units, Amount::from(28));
    assert_eq!(result.charges.gas, Amount::from(19));
    assert_eq!(result.charges.fixed, Amount::from(24));
    assert_eq!(result.charges.total, Amount::from(43));
    assert_eq!(result.net.magnitude(), U384::from(122));
    assert!(!result.net.is_negative());
    assert_eq!(
        result.gross.final_reserves[0],
        [Amount::from(1_200), Amount::from(835)]
    );
}

#[test]
fn prefunds_fee_balances_before_any_route_can_replenish_them() {
    let mut problem = exact_swap(
        130,
        vec![pool(0, 1, 1_000, 2_000, 30), pool(1, 0, 1_000, 1_000, 30)],
    );
    problem.problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: Amount::from(130),
    };
    problem.charges.fixed_transaction = Amount::from(40);
    let ticket = plan(vec![vec![hop(0, 0, 100), hop(1, 1, 181)]]);
    let separately_funded = evaluate_costed(&problem, &ticket).unwrap();
    assert_eq!(separately_funded.net.magnitude(), U384::from(12));
    problem.fee_funding = FeeFunding::Separate {
        budget: Amount::from(39),
    };
    assert_eq!(
        evaluate_costed(&problem, &ticket),
        Err(CostError::InsufficientFeeFunds {
            available: Amount::from(39),
            required: Amount::from(40),
        })
    );
    problem.fee_funding = FeeFunding::FromCapital;
    assert!(
        matches!(evaluate_costed(&problem, &ticket), Err(CostError::Execution(error)) if matches!(
            *error, EvaluationError::InvalidSwap { index: 0, reason: SwapError::InsufficientBalance { available, .. }}
                if available == Amount::from(90)
        ))
    );
    let idle = evaluate_costed(&problem, &RoutePlan::default()).unwrap();
    assert_eq!(idle.net, NetValue::default());
    assert_eq!(idle.capital_for_trading, Amount::from(130));
    assert_eq!(idle.charges.total, Amount::ZERO);
}

#[test]
fn intermediate_directions_amounts_and_limits_are_verified_independently() {
    let mut problem = exact_swap(
        100,
        vec![pool(0, 2, 1_000, 1_000, 0), pool(2, 1, 1_000, 1_000, 0)],
    );
    let ordered = plan(vec![vec![hop(0, 0, 100), hop(1, 2, 90)]]);
    assert_eq!(
        evaluate_costed(&problem, &ordered).unwrap().gross.score,
        Score::Output(Amount::from(82))
    );
    let reversed = plan(vec![vec![hop(1, 2, 90), hop(0, 0, 100)]]);
    assert!(matches!(
        evaluate_costed(&problem, &reversed),
        Err(CostError::RouteToken { .. })
    ));
    let split_before_settlement = plan(vec![vec![hop(0, 0, 100), hop(1, 2, 89)]]);
    assert!(matches!(
        evaluate_costed(&problem, &split_before_settlement),
        Err(CostError::RouteAmount { .. })
    ));
    problem.limits.max_pools = 1;
    assert!(matches!(
        evaluate_costed(&problem, &ordered),
        Err(CostError::TooManyPools { .. })
    ));
    problem.limits.max_pools = 2;
    problem.limits.max_hops_per_route = 1;
    assert!(matches!(
        evaluate_costed(&problem, &ordered),
        Err(CostError::TooManyHops { .. })
    ));
    problem.limits.max_routes = 0;
    assert!(matches!(
        evaluate_costed(&problem, &ordered),
        Err(CostError::TooManyRoutes { .. })
    ));
}

#[test]
fn route_boundaries_must_end_at_settlement() {
    let problem = exact_swap(
        100,
        vec![pool(0, 2, 1_000, 1_000, 0), pool(2, 1, 1_000, 1_000, 0)],
    );
    let hidden_path = plan(vec![vec![hop(0, 0, 100)], vec![hop(1, 2, 90)]]);
    assert!(matches!(
        evaluate_costed(&problem, &hidden_path),
        Err(CostError::SettlementToken { route: 0, .. })
    ));
    let empty_route = plan(vec![vec![]]);
    assert_eq!(
        evaluate_costed(&problem, &empty_route),
        Err(CostError::EmptyRoute(0))
    );
}

#[test]
fn reversing_routes_changes_quotes_for_their_shared_pool() {
    let problem = exact_swap(
        200,
        vec![
            pool(0, 2, 100, 100, 0),
            pool(2, 1, 100, 300, 0),
            pool(2, 1, 100, 100, 0),
        ],
    );
    let first = plan(vec![
        vec![hop(0, 0, 100), hop(1, 2, 50)],
        vec![hop(0, 0, 100), hop(2, 2, 16)],
    ]);
    let second = plan(vec![
        vec![hop(0, 0, 100), hop(2, 2, 50)],
        vec![hop(0, 0, 100), hop(1, 2, 16)],
    ]);
    assert_eq!(
        evaluate_costed(&problem, &first).unwrap().gross.score,
        Score::Output(Amount::from(113))
    );
    assert_eq!(
        evaluate_costed(&problem, &second).unwrap().gross.score,
        Score::Output(Amount::from(74))
    );
    let stale_quote = plan(vec![
        vec![hop(0, 0, 100), hop(2, 2, 50)],
        vec![hop(0, 0, 100), hop(1, 2, 50)],
    ]);
    assert!(matches!(
        evaluate_costed(&problem, &stale_quote),
        Err(CostError::RouteAmount { route: 1, .. })
    ));
}

#[test]
fn exact_swap_scores_a_loss_and_at_most_can_skip_it() {
    let mut problem = exact_swap(100, vec![pool(0, 1, 1_000, 1_000, 0)]);
    problem.charges.fixed_transaction = Amount::from(100);
    let result = solve_exact(&problem, 10_000).unwrap();
    assert_eq!(result.status, ExactStatus::Optimal);
    let best = result.best.unwrap();
    assert!(best.evaluation.net.is_negative());
    assert_eq!(best.evaluation.net.magnitude(), U384::from(10));
    assert_eq!(result.upper_bound, Some(best.evaluation.net));
    problem.problem.objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::AtMost(Amount::from(100)),
    };
    let best = solve_exact(&problem, 10_000).unwrap().best.unwrap();
    assert!(best.plan.routes.is_empty());
    assert_eq!(best.evaluation.net, NetValue::default());
}

#[test]
fn exact_search_matches_independent_integer_allocations() {
    let mut problem = exact_swap(40, vec![pool(0, 1, 40, 70, 0), pool(0, 1, 100, 110, 0)]);
    problem.limits.max_hops_per_route = 1;
    problem.charges.fixed_per_pool = Amount::from(2);
    let independent_max = (0..=40_u64)
        .map(|a| {
            let b = 40 - a;
            (70 * a / (40 + a) + 110 * b / (100 + b)) - 2 * (u64::from(a > 0) + u64::from(b > 0))
        })
        .max()
        .unwrap();
    let result = solve_exact(&problem, 20_000).unwrap();
    let verified = result.best.unwrap();
    assert_eq!(result.status, ExactStatus::Optimal);
    assert_eq!(
        verified.evaluation.net.magnitude(),
        U384::from(independent_max)
    );
    assert_eq!(
        evaluate_costed(&problem, &verified.plan).unwrap(),
        verified.evaluation
    );
}

#[test]
fn exact_search_distinguishes_budget_exhaustion_and_infeasibility() {
    let mut problem = exact_swap(50, vec![pool(0, 1, 100, 100, 30)]);
    let limited = solve_exact(&problem, 1).unwrap();
    assert_eq!(limited.status, ExactStatus::SearchLimit);
    assert!(limited.upper_bound.is_some());
    assert!(limited.best.is_none());
    problem.limits.max_routes = 0;
    let infeasible = solve_exact(&problem, 1).unwrap();
    assert_eq!(infeasible.status, ExactStatus::Infeasible);
    assert!(infeasible.upper_bound.is_none());
}

#[test]
fn interrupted_search_bounds_the_net_value_with_pool_limits_and_minimum_fees() {
    let mut problem = exact_swap(10, vec![pool(0, 1, 100, 1_000, 0), pool(0, 1, 100, 700, 0)]);
    problem.limits.max_pools = 1;
    problem.charges.fixed_transaction = Amount::from(100);
    let limited = solve_exact(&problem, 0).unwrap();
    assert_eq!(limited.status, ExactStatus::SearchLimit);
    let bound = limited.upper_bound.unwrap();
    assert_eq!(bound.magnitude(), U384::from(900));
    assert!(!bound.is_negative());
    let exact = solve_exact(&problem, 1_000).unwrap().best.unwrap();
    assert!(exact.evaluation.net <= bound);
}

#[test]
fn cost_schedule_checks_overflow_and_a_zero_denominator() {
    let mut problem = exact_swap(100, vec![pool(0, 1, 1_000, 1_000, 0)]);
    let ticket = plan(vec![vec![hop(0, 0, 100)]]);
    problem.charges.gas = Some(GasSchedule {
        base_units: u64::MAX,
        per_pool_units: 0,
        per_route_units: 0,
        per_swap_units: u64::MAX,
        price_numerator: Amount::MAX,
        price_denominator: Amount::ZERO,
    });
    assert_eq!(
        evaluate_costed(&problem, &ticket),
        Err(CostError::ZeroGasDenominator)
    );
    problem.charges.gas.as_mut().unwrap().price_denominator = Amount::ONE;
    assert_eq!(
        evaluate_costed(&problem, &ticket),
        Err(CostError::CostOverflow)
    );
}

#[cfg(feature = "dual")]
#[test]
fn hybrid_root_selection_gives_up_gross_output_to_reduce_activation_cost() {
    use latticeroute::costs::{HybridOptions, solve_hybrid};

    let mut problem = exact_swap(
        500,
        vec![pool(0, 1, 1_000, 1_000, 0), pool(0, 1, 1_000, 1_000, 0)],
    );
    problem.limits.max_hops_per_route = 1;
    let gross_plan = solve_hybrid(&problem, HybridOptions::default())
        .unwrap()
        .best
        .unwrap();
    assert_eq!(gross_plan.evaluation.gross.pools_used, 2);
    problem.charges.fixed_per_pool = Amount::from(80);
    let repriced = evaluate_costed(&problem, &gross_plan.plan).unwrap();
    let optimized = solve_hybrid(&problem, HybridOptions::default())
        .unwrap()
        .best
        .unwrap();
    assert_eq!(optimized.evaluation.gross.pools_used, 1);
    assert!(optimized.evaluation.net > repriced.net);
    let exact = solve_exact(&problem, 20_000).unwrap().best.unwrap();
    assert_eq!(optimized.evaluation.net, exact.evaluation.net);
}

#[cfg(feature = "dual")]
#[test]
fn hybrid_can_execute_more_than_one_funded_cycle() {
    use latticeroute::costs::{HybridOptions, solve_hybrid};

    let mut problem = exact_swap(
        100_000,
        vec![
            pool(0, 1, 1_000_000, 2_000_000, 30),
            pool(1, 0, 1_000_000, 1_000_000, 30),
            pool(0, 2, 1_000_000, 2_000_000, 30),
            pool(2, 0, 1_000_000, 1_000_000, 30),
        ],
    );
    problem.problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: Amount::from(100_000),
    };
    problem.charges.fixed_per_route = Amount::from(100);
    problem.fee_funding = FeeFunding::FromCapital;
    problem.limits.max_pools = 4;
    problem.limits.max_routes = 1;
    let single = solve_hybrid(&problem, HybridOptions::default())
        .unwrap()
        .best
        .unwrap();
    problem.limits.max_routes = 2;
    let multiple = solve_hybrid(&problem, HybridOptions::default())
        .unwrap()
        .best
        .unwrap();
    assert_eq!(multiple.evaluation.routes_used, 2);
    assert!(multiple.evaluation.net > single.evaluation.net);
    assert_eq!(
        evaluate_costed(&problem, &multiple.plan).unwrap(),
        multiple.evaluation
    );
}

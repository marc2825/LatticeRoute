#![cfg(feature = "dual")]

use latticeroute::dual::{DualOptions, DualStatus, NumericalGap, PlanError, solve, solve_dual};
use latticeroute::{
    Amount, BalanceChange, ConstantProductPool, InputLimit, Market, Objective, Problem, Score,
    TokenId, evaluate,
};

fn pool(a: u32, b: u32, x: u64, y: u64, fee_bps: u16) -> ConstantProductPool {
    ConstantProductPool {
        tokens: [TokenId(a), TokenId(b)],
        reserves: [Amount::from(x), Amount::from(y)],
        fee_bps,
    }
}

fn swap(pools: Vec<ConstantProductPool>) -> Problem {
    Problem {
        market: Market {
            token_count: 3,
            pools,
        },
        objective: Objective::Swap {
            token_in: TokenId(0),
            token_out: TokenId(1),
            input: InputLimit::Exact(Amount::from(10_000_000)),
        },
    }
}

#[test]
fn one_pool_has_the_analytic_continuous_bound_and_integer_score() {
    let problem = swap(vec![pool(0, 1, 100_000_000, 200_000_000, 30)]);
    let run = solve(&problem, DualOptions::default()).unwrap();
    let received = 200_000_000.0 * 9_970_000.0 / 109_970_000.0;
    assert!((run.dual.bound.estimate - received).abs() < 0.01);
    let verified = run.verified.unwrap();
    assert_eq!(
        verified.evaluation.score,
        Score::Output(Amount::from(received as u64))
    );
    assert_eq!(
        verified.evaluation,
        evaluate(&problem, &verified.plan).unwrap()
    );
    assert!(
        matches!(run.gap, Some(NumericalGap::Bracket { absolute, .. }) if (0.0..1.0).contains(&absolute))
    );
    assert!(
        run.timings.total >= run.timings.dual_solve + run.timings.build_plan + run.timings.verify
    );
}

#[test]
fn reconstructs_integer_routes_across_parallel_pools_and_intermediate_tokens() {
    let problem = swap(vec![
        pool(0, 2, 100_000_000, 100_000_000, 0),
        pool(0, 2, 100_000_000, 100_000_000, 0),
        pool(2, 1, 100_000_000, 100_000_000, 0),
    ]);
    let run = solve(&problem, DualOptions::default()).unwrap();
    let verified = run.verified.unwrap();
    assert_eq!(verified.evaluation.pools_used, 3);
    assert_eq!(verified.evaluation.final_balances[2], Amount::ZERO);
    assert_eq!(
        verified.evaluation,
        evaluate(&problem, &verified.plan).unwrap()
    );
    assert!(
        matches!(run.gap, Some(NumericalGap::Bracket { absolute, .. }) if absolute < 3.0),
        "gap {:?}, dual {:?}, plan {:?}",
        run.gap,
        run.dual,
        verified.plan
    );
}

#[test]
fn disconnected_exact_order_has_no_plan_and_at_most_can_leave_funds_unspent() {
    let mut problem = swap(vec![pool(0, 2, 1_000, 1_000, 30)]);
    let exact = solve(&problem, DualOptions::default()).unwrap();
    assert!(matches!(exact.verified, Err(PlanError::NoPath)));
    assert!(exact.gap.is_none());
    problem.objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::AtMost(Amount::from(10_000_000)),
    };
    let at_most = solve(&problem, DualOptions::default()).unwrap();
    assert!(at_most.verified.unwrap().plan.swaps.is_empty());
}

#[test]
fn produces_a_funded_arbitrage_lower_bound_and_checks_zero_capital() {
    let mut problem = swap(vec![
        pool(0, 1, 1_000_000, 2_000_000, 30),
        pool(1, 0, 1_000_000, 1_000_000, 30),
    ]);
    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: Amount::from(100_000),
    };
    let run = solve(&problem, DualOptions::default()).unwrap();
    let verified = run.verified.unwrap();
    assert!(
        matches!(verified.evaluation.score, Score::Profit(BalanceChange::Gain(value)) if value > Amount::from(50_000))
    );
    assert_eq!(
        verified.evaluation,
        evaluate(&problem, &verified.plan).unwrap()
    );
    assert!(matches!(run.gap, Some(NumericalGap::Bracket { .. })));

    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: Amount::ZERO,
    };
    let run = solve(&problem, DualOptions::default()).unwrap();
    assert!(run.dual.bound.estimate > 0.0);
    assert_eq!(
        run.verified.unwrap().evaluation.score,
        Score::Profit(BalanceChange::Unchanged)
    );
}

#[test]
fn handles_reserves_with_large_differences_in_base_units() {
    let mut problem = swap(vec![pool(0, 1, 1, 1, 30)]);
    let input_reserve = Amount::from(1) << 150;
    let output_reserve = Amount::from(1) << 24;
    let input = Amount::from(1) << 146;
    problem.market.pools[0].reserves = [input_reserve, output_reserve];
    problem.objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::Exact(input),
    };
    let run = solve(&problem, DualOptions::default()).unwrap();
    let expected = f64::from(output_reserve) * 0.997 / 16.997;
    assert!((run.dual.bound.estimate / expected - 1.0).abs() < 1e-9);
    assert_eq!(
        run.verified.unwrap().evaluation.score,
        Score::Output(Amount::from(expected as u64))
    );
}

#[test]
fn iteration_budget_exposes_an_interim_finite_bound() {
    let problem = swap(vec![pool(0, 1, 100_000_000, 200_000_000, 30)]);
    let result = solve_dual(
        &problem,
        DualOptions {
            iteration_limit: 1,
            ..DualOptions::default()
        },
    )
    .unwrap();
    assert_eq!(result.status, DualStatus::IterationLimit);
    assert_eq!(result.iterations, 1);
    assert!(result.bound.estimate.is_finite() && result.bound.estimate > 18_000_000.0);
}

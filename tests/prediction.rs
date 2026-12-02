use latticeroute::costs::{ExecutionCharges, FeeFunding, GasSchedule};
use latticeroute::market::{MarketPool, MarketState, OrderBookPool};
use latticeroute::orderbook::{OrderBook, PriceLevel};
use latticeroute::prediction::{
    OutcomeCondition, PredictionError, PredictionLimits, PredictionPlan, PredictionProblem,
    PredictionStep, PredictionStepError,
};
use latticeroute::protocol::{Instance, Judgment, PlanSpec, ProblemSpec, Submission, judge};
use latticeroute::{
    Amount, BalanceChange, ConstantProductPool, InputLimit, Objective, PoolId, Score, Swap, TokenId,
};
use ruint::aliases::U384;

fn amount(value: u64) -> Amount {
    Amount::from(value)
}

fn empty() -> PredictionProblem {
    PredictionProblem {
        market: MarketState {
            token_count: 4,
            pools: vec![],
        },
        condition: OutcomeCondition {
            collateral: TokenId(0),
            outcomes: vec![TokenId(1), TokenId(2), TokenId(3)],
            outstanding: vec![Amount::ZERO; 3],
            locked_collateral: Amount::ZERO,
            payout_numerators: None,
        },
        objective: Objective::Arbitrage {
            token: TokenId(0),
            capital: amount(5),
        },
        limits: PredictionLimits {
            max_steps: 5,
            max_pools: 2,
        },
        charges: Default::default(),
        settlement_gas: Default::default(),
        fee_funding: Default::default(),
    }
}

fn redeem(outcomes: &[u32]) -> PredictionStep {
    PredictionStep::Redeem {
        outcomes: outcomes.iter().copied().map(TokenId).collect(),
    }
}

fn swap(pool: u32, token: u32, input: u64, minimum: u64) -> PredictionStep {
    PredictionStep::Swap(Swap {
        pool: PoolId(pool),
        token_in: TokenId(token),
        amount_in: amount(input),
        min_amount_out: amount(minimum),
    })
}

#[test]
fn buys_a_complete_set_across_book_and_amm_then_unlocks_collateral() {
    let mut problem = empty();
    problem.condition.outcomes.pop();
    problem.condition.outstanding = vec![amount(100); 2];
    problem.condition.locked_collateral = amount(100);
    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: amount(10),
    };
    problem.fee_funding = FeeFunding::FromCapital;
    problem.market.pools = vec![
        MarketPool::OrderBook(OrderBookPool {
            tokens: [TokenId(1), TokenId(0)],
            balances: [amount(100), amount(20)],
            book: OrderBook {
                base_lot: amount(10),
                fee_bps: 0,
                bids: vec![PriceLevel {
                    price: amount(2),
                    lots: amount(10),
                }],
                asks: vec![PriceLevel {
                    price: amount(3),
                    lots: amount(10),
                }],
            },
        }),
        MarketPool::ConstantProduct(ConstantProductPool {
            tokens: [TokenId(2), TokenId(0)],
            reserves: [amount(40), amount(12)],
            fee_bps: 0,
        }),
    ];
    problem.charges = ExecutionCharges {
        fixed_transaction: amount(1),
        gas: Some(GasSchedule {
            base_units: 1,
            per_pool_units: 1,
            per_route_units: 1,
            per_swap_units: 2,
            price_numerator: amount(1),
            price_denominator: amount(20),
        }),
        ..Default::default()
    };
    problem.settlement_gas.merge_units = 3;
    let mut plan = PredictionPlan {
        steps: vec![
            swap(0, 0, 3, 10),
            swap(1, 0, 4, 10),
            PredictionStep::Merge { amount: amount(10) },
        ],
    };
    let checked = problem.evaluate(&plan).unwrap();
    assert_eq!(checked.net.magnitude(), U384::ONE);
    assert!(!checked.net.is_negative());
    assert_eq!(
        checked.gross.score,
        Score::Profit(BalanceChange::Gain(amount(3)))
    );
    assert_eq!(
        checked.gross.final_balances,
        [amount(11), Amount::ZERO, Amount::ZERO, Amount::ZERO]
    );
    assert_eq!(
        checked.gross.final_reserves,
        [[amount(90), amount(23)], [amount(30), amount(16)]]
    );
    assert_eq!(checked.gross.pools_used, 2);
    assert_eq!(checked.charges.gas_units, amount(11));
    assert_eq!(checked.charges.total, amount(2));
    assert_eq!(checked.final_condition.locked_collateral, amount(90));
    assert_eq!(checked.final_condition.outstanding, [amount(90); 2]);
    assert_eq!(problem.upper_bound().unwrap().magnitude(), U384::from(132));
    plan.steps.rotate_right(1);
    assert!(matches!(
        problem.evaluate(&plan),
        Err(PredictionError::Step { index: 0, .. })
    ));
    plan.steps.rotate_left(1);
    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: amount(8),
    };
    assert!(matches!(
        problem.evaluate(&plan),
        Err(PredictionError::Step { index: 1, .. })
    ));
}

#[test]
fn fractional_redemption_rounds_per_outcome_but_a_complete_set_merges_at_par() {
    let mut problem = empty();
    problem.condition.payout_numerators = Some(vec![amount(2), amount(1), Amount::ZERO]);
    let split = PredictionStep::Split { amount: amount(5) };
    let mut plan = PredictionPlan {
        steps: vec![split, redeem(&[1, 2, 3])],
    };
    let result = problem.evaluate(&plan).unwrap();
    assert_eq!(
        result.gross.score,
        Score::Profit(BalanceChange::Loss(amount(1)))
    );
    assert_eq!(result.final_condition.locked_collateral, amount(1));
    assert_eq!(result.final_condition.outstanding, [Amount::ZERO; 3]);
    plan.steps[1] = PredictionStep::Merge { amount: amount(5) };
    let result = problem.evaluate(&plan).unwrap();
    assert_eq!(result.gross.score, Score::Profit(BalanceChange::Unchanged));
    assert_eq!(result.final_condition, problem.condition);
}

#[test]
fn redeems_funded_outcomes_with_exact_or_at_most_debit() {
    let mut problem = empty();
    problem.condition.payout_numerators = Some(vec![amount(2), amount(1), Amount::ZERO]);
    problem.condition.locked_collateral = amount(10);
    problem.condition.outstanding = vec![amount(6); 3];
    let objective = |input| Objective::Swap {
        token_in: TokenId(3),
        token_out: TokenId(0),
        input,
    };
    problem.objective = objective(InputLimit::Exact(amount(6)));
    let plan = PredictionPlan {
        steps: vec![redeem(&[3])],
    };
    let result = problem.evaluate(&plan).unwrap();
    assert_eq!(result.gross.score, Score::Output(Amount::ZERO));
    assert_eq!(result.gross.spent_input, Some(amount(6)));
    assert_eq!(
        result.final_condition.outstanding,
        [amount(6), amount(6), Amount::ZERO]
    );
    assert!(matches!(
        problem.evaluate(&PredictionPlan::default()),
        Err(PredictionError::Settlement(_))
    ));
    problem.objective = objective(InputLimit::AtMost(amount(6)));
    assert_eq!(
        problem
            .evaluate(&PredictionPlan::default())
            .unwrap()
            .gross
            .spent_input,
        Some(Amount::ZERO)
    );
}

#[test]
fn invalid_positions_and_allocations_never_receive_a_protocol_score() {
    let problem = empty();
    let plan = PredictionPlan {
        steps: vec![
            PredictionStep::Split { amount: amount(5) },
            redeem(&[1, 2, 3]),
        ],
    };
    assert!(matches!(
        problem.evaluate(&plan),
        Err(PredictionError::Step {
            index: 1,
            reason: PredictionStepError::Unresolved
        })
    ));
    let document = Instance::new(ProblemSpec::Prediction(Box::new(problem)));
    let submitted = Submission::candidate(PlanSpec::Prediction(plan));
    assert!(matches!(
        judge(&document, &submitted),
        Ok(Judgment::Rejected { .. })
    ));
    let split = PredictionPlan {
        steps: vec![PredictionStep::Split { amount: amount(5) }],
    };
    assert!(matches!(
        judge(
            &document,
            &Submission::candidate(PlanSpec::Prediction(split))
        ),
        Ok(Judgment::Rejected { .. })
    ));
    let mut problem = empty();
    problem.condition.payout_numerators = Some(vec![amount(1), Amount::ZERO, Amount::ZERO]);
    let duplicate = PredictionPlan {
        steps: vec![PredictionStep::Split { amount: amount(5) }, redeem(&[1, 1])],
    };
    assert!(matches!(
        problem.evaluate(&duplicate),
        Err(PredictionError::Step {
            reason: PredictionStepError::DuplicateRedemption(TokenId(1)),
            ..
        })
    ));
    problem.limits.max_steps = 1;
    assert!(matches!(
        problem.evaluate(&duplicate),
        Err(PredictionError::TooManySteps { .. })
    ));
}

#[test]
fn validates_tracked_claims_and_worst_case_backing_at_initialization() {
    let mut problem = empty();
    problem.condition.outstanding[0] = amount(6);
    problem.condition.locked_collateral = amount(5);
    assert!(matches!(problem.validate(), Err(PredictionError::Backing)));
    problem.condition.payout_numerators = Some(vec![amount(2), amount(1), Amount::ZERO]);
    assert!(problem.validate().is_ok());
    problem.condition.locked_collateral = amount(3);
    assert!(matches!(problem.validate(), Err(PredictionError::Backing)));
    problem.condition.locked_collateral = amount(5);
    problem.objective = Objective::Swap {
        token_in: TokenId(1),
        token_out: TokenId(0),
        input: InputLimit::AtMost(amount(7)),
    };
    assert!(matches!(
        problem.validate(),
        Err(PredictionError::Holdings(TokenId(1)))
    ));
    problem.condition.outcomes[2] = TokenId(1);
    assert!(matches!(
        problem.validate(),
        Err(PredictionError::OutcomeToken(TokenId(1)))
    ));
}

#[test]
fn widened_redemption_matches_the_integer_bound_without_overflow() {
    let mut problem = empty();
    let maximum = Amount::MAX;
    problem.condition.payout_numerators =
        Some(vec![maximum - Amount::ONE, Amount::ONE, Amount::ZERO]);
    problem.condition.outstanding[0] = maximum;
    problem.condition.locked_collateral = maximum;
    problem.objective = Objective::Swap {
        token_in: TokenId(1),
        token_out: TokenId(0),
        input: InputLimit::Exact(maximum),
    };
    let result = problem
        .evaluate(&PredictionPlan {
            steps: vec![redeem(&[1])],
        })
        .unwrap();
    assert_eq!(result.gross.score, Score::Output(maximum - Amount::ONE));
    assert_eq!(result.final_condition.locked_collateral, Amount::ONE);
    assert!(problem.upper_bound().unwrap() >= result.net);
    problem.condition.payout_numerators.as_mut().unwrap()[0] = maximum;
    assert!(matches!(problem.validate(), Err(PredictionError::Payout)));
}

fn complete_set_book(outcome: u32, bids: [(u64, u64); 2], asks: [(u64, u64); 2]) -> MarketPool {
    let levels = |side: [(u64, u64); 2]| {
        side.into_iter()
            .map(|(price, lots)| PriceLevel {
                price: amount(price),
                lots: amount(lots),
            })
            .collect()
    };
    MarketPool::OrderBook(OrderBookPool {
        tokens: [TokenId(outcome), TokenId(0)],
        balances: [
            amount(100),
            amount(bids.iter().map(|(price, lots)| price * lots).sum()),
        ],
        book: OrderBook {
            base_lot: amount(10),
            fee_bps: 0,
            bids: levels(bids),
            asks: levels(asks),
        },
    })
}

#[test]
fn complete_set_search_stops_at_the_profitable_price_level_or_funded_limit() {
    let mut problem = empty();
    problem.condition.outcomes.pop();
    problem.condition.outstanding = vec![amount(100); 2];
    problem.condition.locked_collateral = amount(100);
    problem.objective = Objective::Arbitrage {
        token: TokenId(0),
        capital: amount(25),
    };
    problem.charges.fixed_transaction = amount(2);
    problem.fee_funding = FeeFunding::FromCapital;
    problem.market.pools = vec![
        complete_set_book(2, [(3, 1), (2, 2)], [(4, 3), (8, 2)]),
        complete_set_book(1, [(2, 1), (1, 2)], [(3, 2), (9, 2)]),
    ];
    let plan = problem.solve_complete_set().unwrap();
    assert_eq!(
        plan.steps.last(),
        Some(&PredictionStep::Merge { amount: amount(20) })
    );
    assert_eq!(
        problem.evaluate(&plan).unwrap().net.magnitude(),
        U384::from(4)
    );
    let MarketPool::OrderBook(book) = &mut problem.market.pools[1] else {
        unreachable!()
    };
    book.balances[1] = Amount::MAX - amount(4);
    let plan = problem.solve_complete_set().unwrap();
    assert_eq!(
        plan.steps.last(),
        Some(&PredictionStep::Merge { amount: amount(10) })
    );
    assert_eq!(problem.evaluate(&plan).unwrap().net.magnitude(), U384::ONE);

    problem.market.pools = vec![
        complete_set_book(1, [(6, 1), (4, 2)], [(8, 3), (9, 2)]),
        complete_set_book(2, [(7, 1), (5, 2)], [(9, 3), (10, 2)]),
    ];
    let plan = problem.solve_complete_set().unwrap();
    assert_eq!(
        plan.steps.first(),
        Some(&PredictionStep::Split { amount: amount(10) })
    );
    assert_eq!(problem.evaluate(&plan).unwrap().net.magnitude(), U384::ONE);
    problem.limits.max_pools = 1;
    assert!(problem.solve_complete_set().unwrap().steps.is_empty());
}

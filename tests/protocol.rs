use latticeroute::costs::{CostedProblem, ExecutionCharges, RouteLimits, RoutePlan};
use latticeroute::protocol::{
    Algorithm, BuiltinSolver, Instance, Judgment, PlanSpec, ProblemSpec, ProtocolError, Solver,
    Submission, judge, upper_bound,
};
use latticeroute::{
    Amount, ConstantProductPool, InputLimit, Market, Objective, PoolId, Problem, Swap, TokenId,
    TradePlan,
};
use ruint::aliases::U384;

fn problem(input: InputLimit) -> Problem {
    Problem {
        market: Market {
            token_count: 2,
            pools: vec![ConstantProductPool {
                tokens: [TokenId(0), TokenId(1)],
                reserves: [Amount::from(1000); 2],
                fee_bps: 30,
            }],
        },
        objective: Objective::Swap {
            token_in: TokenId(0),
            token_out: TokenId(1),
            input,
        },
    }
}

fn plan(amount: u64) -> TradePlan {
    TradePlan {
        swaps: vec![Swap {
            pool: PoolId(0),
            token_in: TokenId(0),
            amount_in: Amount::from(amount),
            min_amount_out: Amount::ZERO,
        }],
    }
}

#[test]
fn judge_distinguishes_full_input_budget_and_absent_candidate() {
    let amount = Amount::from(100);
    let exact = Instance::new(ProblemSpec::Standard(problem(InputLimit::Exact(amount))));
    let at_most = Instance::new(ProblemSpec::Standard(problem(InputLimit::AtMost(amount))));
    let partial = Submission::candidate(PlanSpec::Standard(plan(50)));
    assert!(matches!(
        judge(&exact, &partial),
        Ok(Judgment::Rejected { .. })
    ));
    assert!(matches!(
        judge(&at_most, &partial),
        Ok(Judgment::Verified { .. })
    ));
    assert!(matches!(
        judge(
            &at_most,
            &Submission::candidate(PlanSpec::Standard(plan(101)))
        ),
        Ok(Judgment::Rejected { .. })
    ));
    let empty = Submission::candidate(PlanSpec::Standard(TradePlan::default()));
    assert!(
        matches!(judge(&at_most, &empty), Ok(Judgment::Verified { score, .. }) if score.magnitude().is_zero())
    );
    assert_eq!(
        judge(&at_most, &Submission::no_candidate()),
        Ok(Judgment::NoCandidate)
    );
}

#[test]
fn version_and_score_claims_are_checked_at_the_boundary() {
    let instance = Instance::new(ProblemSpec::Standard(problem(InputLimit::Exact(
        Amount::from(100),
    ))));
    let mut submission = Submission::candidate(PlanSpec::Standard(plan(100)));
    submission.version += 1;
    assert_eq!(
        judge(&instance, &submission),
        Err(ProtocolError::Version(submission.version))
    );
    let mut claimed = serde_json::to_value(submission).unwrap();
    claimed["proposal"]["score"] = serde_json::json!("18446744073709551616");
    assert!(serde_json::from_value::<Submission>(claimed).is_err());
}

#[test]
fn costed_candidate_can_be_feasible_with_a_negative_exact_score() {
    let instance = Instance::new(ProblemSpec::Costed(Box::new(CostedProblem {
        problem: problem(InputLimit::Exact(Amount::from(100))),
        charges: ExecutionCharges {
            fixed_transaction: Amount::from(100),
            ..Default::default()
        },
        limits: RouteLimits {
            max_pools: 1,
            max_routes: 1,
            max_hops_per_route: 1,
        },
        fee_funding: Default::default(),
    })));
    let submission = Submission::candidate(PlanSpec::Costed(RoutePlan {
        routes: vec![plan(100)],
    }));
    let Judgment::Verified { score, .. } = judge(&instance, &submission).unwrap() else {
        panic!("the exact-input route should be executable");
    };
    assert!(score.is_negative());
    assert_eq!(score.magnitude(), U384::from(10));
    assert_eq!(upper_bound(&instance).unwrap().magnitude(), U384::from(900));
    let exact = BuiltinSolver::new(Algorithm::Exact)
        .solve(&instance)
        .unwrap();
    assert_eq!(judge(&instance, &exact), judge(&instance, &submission));
    assert!(matches!(
        judge(
            &instance,
            &Submission::candidate(PlanSpec::Standard(plan(100)))
        ),
        Ok(Judgment::Rejected { .. })
    ));
}

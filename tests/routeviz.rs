#![cfg(feature = "routeviz-baseline")]

use latticeroute::baseline::{Algorithm, BaselineError, RouteVizBaseline, RoutingAlgorithm};
use latticeroute::{
    Amount, ConstantProductPool, InputLimit, Market, Objective, Score, TokenId, evaluate,
};
use routeviz_core::generator::{GenConfig, PoolGenerator};

#[test]
fn pinned_audit_seed_reproduces_split_fw_overspend_and_prime_missing_allocations() {
    let (tokens, pools) = PoolGenerator::new(GenConfig {
        num_tokens: 10,
        price_noise: 0.0,
        seed: 1000,
        ..GenConfig::default()
    })
    .generate();
    let baseline = RouteVizBaseline::from_routeviz(tokens, pools).unwrap();
    let limit = Amount::from(6_018_080_909_u64);
    for input in [InputLimit::Exact(limit), InputLimit::AtMost(limit)] {
        let objective = Objective::Swap {
            token_in: TokenId(1),
            token_out: TokenId(4),
            input,
        };
        let fw = baseline.solve(objective, Algorithm::Route(RoutingAlgorithm::SplitFw));
        assert!(
            matches!(fw.result, Err(BaselineError::Overspent { allocated, limit: requested })
            if allocated == Amount::from(6_018_086_924_u64) && requested == limit)
        );
        let prime = baseline.solve(objective, Algorithm::Route(RoutingAlgorithm::Prime));
        assert!(matches!(
            prime.result,
            Err(BaselineError::MissingHopAllocation {
                leg: 0,
                hops: 1,
                pools: 3
            })
        ));
    }
}

#[test]
fn all_routeviz_routing_algorithms_can_submit_a_verified_plan() {
    let market = Market {
        token_count: 2,
        pools: vec![ConstantProductPool {
            tokens: [TokenId(0), TokenId(1)],
            reserves: [Amount::from(1_000), Amount::from(1_000)],
            fee_bps: 30,
        }],
    };
    let baseline = RouteVizBaseline::from_market(&market).unwrap();
    let objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::Exact(Amount::from(100)),
    };
    let problem = latticeroute::Problem { market, objective };
    for algorithm in [
        RoutingAlgorithm::Dijkstra,
        RoutingAlgorithm::BellmanFord,
        RoutingAlgorithm::AmountAware,
        RoutingAlgorithm::SplitDp,
        RoutingAlgorithm::SplitFw,
        RoutingAlgorithm::Prime,
    ] {
        let run = baseline.solve(objective, Algorithm::Route(algorithm));
        let verified = run.result.unwrap().unwrap();
        assert_eq!(verified.evaluation.score, Score::Output(Amount::from(90)));
        assert_eq!(
            evaluate(&problem, &verified.plan).unwrap(),
            verified.evaluation
        );
    }
}

#[test]
fn reports_no_path_without_a_score() {
    let baseline = RouteVizBaseline::from_market(&Market {
        token_count: 2,
        pools: vec![],
    })
    .unwrap();
    let objective = Objective::Swap {
        token_in: TokenId(0),
        token_out: TokenId(1),
        input: InputLimit::Exact(Amount::from(100)),
    };
    let run = baseline.solve(objective, Algorithm::Route(RoutingAlgorithm::AmountAware));
    assert!(run.result.unwrap().is_none());
}

use routeviz_core::generator::{GenConfig, PoolGenerator};

use crate::baseline::RouteVizBaseline;
use crate::costs::{CostedProblem, ExecutionCharges, FeeFunding, GasSchedule, RouteLimits};
use crate::{Amount, InputLimit, Objective, Problem};

use super::{Instance, ProblemSpec, ProtocolError, engine};

#[derive(Clone, Copy, Debug)]
pub enum SyntheticObjective {
    ExactSwap,
    AtMostSwap,
    Arbitrage,
}

/// Generate a synthetic case with the vendored RouteViz pool generator.
pub fn generate(
    seed: u64,
    tokens: u32,
    kind: SyntheticObjective,
    costed: bool,
) -> Result<Instance, ProtocolError> {
    if tokens < 2 {
        return Err(ProtocolError::InvalidProblem(
            "synthetic markets require at least two tokens".into(),
        ));
    }
    let arbitrage = matches!(kind, SyntheticObjective::Arbitrage);
    let mut generator = PoolGenerator::new(GenConfig {
        num_tokens: tokens as usize,
        seed,
        price_noise: if arbitrage { 0.025 } else { 0.0 },
        ..Default::default()
    });
    let (tokens, mut pools) = generator.generate();
    if pools.is_empty() {
        return Err(ProtocolError::InvalidProblem(
            "the generator produced no nonempty pools".into(),
        ));
    }
    if arbitrage {
        generator.inject_arb(&mut pools, 0.12);
    }
    let baseline = RouteVizBaseline::from_routeviz(tokens, pools).map_err(engine)?;
    let market = baseline.market().clone();
    let pool = &market.pools[(seed % market.pools.len() as u64) as usize];
    let side = (seed.count_ones() % 2) as usize;
    let token_in = pool.tokens[side];
    let token_out = pool.tokens[1 - side];
    let amount = (pool.reserves[side] / Amount::from(30)).max(Amount::from(1));
    let settlement_reserve = pool.reserves[if arbitrage { side } else { 1 - side }];
    let objective = match kind {
        SyntheticObjective::ExactSwap => Objective::Swap {
            token_in,
            token_out,
            input: InputLimit::Exact(amount),
        },
        SyntheticObjective::AtMostSwap => Objective::Swap {
            token_in,
            token_out,
            input: InputLimit::AtMost(amount),
        },
        SyntheticObjective::Arbitrage => Objective::Arbitrage {
            token: token_in,
            capital: amount,
        },
    };
    let problem = Problem { market, objective };
    let spec = if costed {
        let scale = settlement_reserve / Amount::from(30);
        ProblemSpec::Costed(Box::new(CostedProblem {
            problem,
            charges: ExecutionCharges {
                fixed_transaction: scale / Amount::from(200),
                fixed_per_pool: scale / Amount::from(1000),
                fixed_per_route: scale / Amount::from(750),
                gas: Some(GasSchedule {
                    base_units: 21_000,
                    per_pool_units: 4_000,
                    per_route_units: 9_000,
                    per_swap_units: 36_000,
                    price_numerator: scale,
                    price_denominator: Amount::from(100_000_000),
                }),
            },
            limits: RouteLimits {
                max_routes: 3,
                max_pools: 6,
                max_hops_per_route: 3,
            },
            fee_funding: if arbitrage {
                FeeFunding::FromCapital
            } else {
                FeeFunding::Separate { budget: scale }
            },
        }))
    } else {
        ProblemSpec::Standard(problem)
    };
    let instance = Instance::new(spec);
    instance.validate()?;
    Ok(instance)
}

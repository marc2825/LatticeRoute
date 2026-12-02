//! RouteViz comparison adapters. Scores come from the core evaluator.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use alloy_primitives::Address;
use routeviz_core::algo::{self, GasModel, Leg, Outcome, SolveOptions, arb_scan};
use routeviz_core::graph::Graph;
use routeviz_core::pool::Pool;
use routeviz_core::token::{Token, TokenKind};
use thiserror::Error;

use crate::evaluation::Replay;
use crate::{
    Amount, ConstantProductPool, EvaluationError, Market, Objective, PoolId, Problem, ProblemError,
    Swap, TokenId, TradePlan, evaluate,
};

pub use crate::VerifiedPlan;
pub use routeviz_core::algo::Algorithm as RoutingAlgorithm;

#[derive(Debug, Clone, Copy)]
pub enum Algorithm {
    Route(RoutingAlgorithm),
    ArbitrageScan,
}

pub struct RouteVizBaseline {
    graph: Graph,
    market: Market,
    pool_ids: HashMap<Address, PoolId>,
}

#[derive(Debug, Clone, Default)]
pub struct Timings {
    pub solve: Duration,
    pub build_plan: Duration,
    pub verify: Duration,
}

#[derive(Debug)]
pub struct BaselineRun {
    pub result: Result<Option<VerifiedPlan>, BaselineError>,
    pub timings: Timings,
}

#[derive(Debug, Error)]
pub enum BaselineError {
    #[error(transparent)]
    InvalidMarket(#[from] ProblemError),
    #[error("duplicate RouteViz token address {0}")]
    DuplicateToken(Address),
    #[error("duplicate RouteViz pool address {0}")]
    DuplicatePool(Address),
    #[error("unknown RouteViz token address {0}")]
    UnknownToken(Address),
    #[error("unknown RouteViz pool address {0}")]
    UnknownPool(Address),
    #[error("the RouteViz graph has more tokens than the common ID type")]
    TooManyTokens,
    #[error("RouteViz's pool arithmetic cannot safely represent the supplied reserves and capital")]
    AmountRange,
    #[error("the outcome or algorithm does not match the problem objective")]
    ObjectiveMismatch,
    #[error("leg {leg} lists {pools} pools for {hops} hops without per-pool inputs")]
    MissingHopAllocation {
        leg: usize,
        hops: usize,
        pools: usize,
    },
    #[error("leg {0} has invalid path endpoints or pool directions")]
    InvalidPath(usize),
    #[error("the sum of leg input amounts exceeds the amount type")]
    InputSumOverflow,
    #[error("legs spend {allocated} but the requested input limit is {limit}")]
    Overspent { allocated: Amount, limit: Amount },
    #[error("claimed input {claimed} differs from the leg input sum {allocated}")]
    InputMismatch { claimed: Amount, allocated: Amount },
    #[error("RouteViz reported a gas charge for a comparison with gas disabled")]
    UnexpectedGasCharge,
    #[error("claimed output {claimed} differs from the replayed output {actual}")]
    OutputMismatch { claimed: Amount, actual: Amount },
    #[error(transparent)]
    InvalidPlan(#[from] EvaluationError),
}

impl RouteVizBaseline {
    /// Preserve the original generator's token metadata, used by PRIME's hub selection.
    pub fn from_routeviz(tokens: Vec<Token>, pools: Vec<Pool>) -> Result<Self, BaselineError> {
        let token_count = u32::try_from(tokens.len()).map_err(|_| BaselineError::TooManyTokens)?;
        let token_ids = ids(
            tokens.iter().map(|t| t.address),
            BaselineError::DuplicateToken,
        )?;
        u32::try_from(pools.len()).map_err(|_| ProblemError::TooManyPools)?;
        let pool_ids = ids(
            pools.iter().map(|p| p.address),
            BaselineError::DuplicatePool,
        )?
        .into_iter()
        .map(|(address, id)| (address, PoolId(id)))
        .collect();
        let market_pools = pools
            .iter()
            .map(|pool| {
                let token = |address| {
                    token_ids
                        .get(&address)
                        .copied()
                        .map(TokenId)
                        .ok_or(BaselineError::UnknownToken(address))
                };
                Ok(ConstantProductPool {
                    tokens: [token(pool.token_a)?, token(pool.token_b)?],
                    reserves: [pool.reserve_a, pool.reserve_b],
                    fee_bps: pool.fee_bps,
                })
            })
            .collect::<Result<Vec<_>, BaselineError>>()?;
        let market = Market {
            token_count,
            pools: market_pools,
        };
        market.validate()?;
        Ok(Self {
            graph: Graph::new(tokens, pools),
            market,
            pool_ids,
        })
    }

    /// Use unit prices and unscaled balances for a market without RouteViz metadata.
    pub fn from_market(market: &Market) -> Result<Self, BaselineError> {
        market.validate()?;
        let tokens = (0..market.token_count)
            .map(|id| Token {
                address: address(id, 0),
                symbol: id.to_string(),
                decimals: 0,
                true_price_usd: 1.0,
                kind: TokenKind::Spoke,
            })
            .collect();
        let pools = market
            .pools
            .iter()
            .enumerate()
            .map(|(index, pool)| Pool {
                address: address(index as u32, 1),
                token_a: address(pool.tokens[0].0, 0),
                token_b: address(pool.tokens[1].0, 0),
                reserve_a: pool.reserves[0],
                reserve_b: pool.reserves[1],
                fee_bps: pool.fee_bps,
                venue: String::new(),
            })
            .collect();
        Self::from_routeviz(tokens, pools)
    }

    pub fn market(&self) -> &Market {
        &self.market
    }

    pub fn token_id(&self, address: Address) -> Result<TokenId, BaselineError> {
        self.graph
            .index_of(address)
            .map(|index| TokenId(index as u32))
            .ok_or(BaselineError::UnknownToken(address))
    }

    pub fn solve(&self, objective: Objective, algo: Algorithm) -> BaselineRun {
        let problem = Problem {
            market: self.market.clone(),
            objective,
        };
        let mut timings = Timings::default();
        let result = (|| {
            problem.validate()?;
            self.check_amount_range(objective)?;
            let start = Instant::now();
            let outcome = match (algo, objective) {
                (
                    Algorithm::Route(algorithm),
                    Objective::Swap {
                        token_in,
                        token_out,
                        input,
                    },
                ) => {
                    algo::solve_with_opts(
                        algorithm,
                        &self.graph,
                        self.graph.address_of(token_in.index()),
                        self.graph.address_of(token_out.index()),
                        input.amount(),
                        SolveOptions {
                            with_trace: false,
                            gas: GasModel::off(),
                        },
                    )
                    .outcome
                }
                (Algorithm::ArbitrageScan, Objective::Arbitrage { token, .. }) => {
                    arb_scan::scan_from(
                        &self.graph,
                        self.graph.address_of(token.index()),
                        &GasModel::off(),
                    )
                    .outcome
                }
                _ => return Err(BaselineError::ObjectiveMismatch),
            };
            timings.solve = start.elapsed();
            self.verify(&problem, &outcome, &mut timings)
        })();
        BaselineRun { result, timings }
    }

    /// Translate a previously recorded RouteViz outcome on this snapshot.
    pub fn verify_outcome(&self, objective: Objective, outcome: &Outcome) -> BaselineRun {
        let problem = Problem {
            market: self.market.clone(),
            objective,
        };
        let mut timings = Timings::default();
        let result = self.verify(&problem, outcome, &mut timings);
        BaselineRun { result, timings }
    }

    fn check_amount_range(&self, objective: Objective) -> Result<(), BaselineError> {
        // RouteViz multiplies three factors directly in U256 (including 10,000).
        // The full-width evaluator also supports balances outside this baseline domain.
        let max_total = Amount::from(1u64) << 118;
        let mut totals = vec![Amount::ZERO; self.market.token_count as usize];
        let (funded, amount) = objective.funding();
        totals[funded.index()] = amount;
        for pool in &self.market.pools {
            for (&token, &reserve) in pool.tokens.iter().zip(&pool.reserves) {
                let total = &mut totals[token.index()];
                *total = total
                    .checked_add(reserve)
                    .ok_or(BaselineError::AmountRange)?;
            }
        }
        if totals.into_iter().any(|total| total > max_total) {
            return Err(BaselineError::AmountRange);
        }
        Ok(())
    }

    fn verify(
        &self,
        problem: &Problem,
        outcome: &Outcome,
        timings: &mut Timings,
    ) -> Result<Option<VerifiedPlan>, BaselineError> {
        let start = Instant::now();
        let plan = self.build_plan(problem, outcome);
        timings.build_plan = start.elapsed();
        let Some(plan) = plan? else { return Ok(None) };
        let start = Instant::now();
        let evaluation = evaluate(problem, &plan);
        timings.verify = start.elapsed();
        Ok(Some(VerifiedPlan {
            plan,
            evaluation: evaluation?,
        }))
    }

    fn build_plan(
        &self,
        problem: &Problem,
        outcome: &Outcome,
    ) -> Result<Option<TradePlan>, BaselineError> {
        match (problem.objective, outcome) {
            (_, Outcome::NoPath) => {
                problem.validate()?;
                Ok(None)
            }
            (
                Objective::Swap { .. },
                Outcome::Found {
                    path,
                    pools_used,
                    amount_in,
                    amount_out,
                    gas_cost,
                    ..
                },
            ) => {
                let leg = Leg {
                    path: path.clone(),
                    pools_used: pools_used.clone(),
                    amount_in: *amount_in,
                    amount_out: *amount_out,
                };
                self.build_legs(problem, &[leg], *amount_in, *amount_out, *gas_cost)
                    .map(Some)
            }
            (
                Objective::Swap { .. },
                Outcome::FoundSplit {
                    legs,
                    amount_in,
                    amount_out,
                    gas_cost,
                },
            ) => self
                .build_legs(problem, legs, *amount_in, *amount_out, *gas_cost)
                .map(Some),
            (
                Objective::Arbitrage { .. },
                Outcome::NegativeCycle {
                    cycle,
                    pools_used,
                    amount_in,
                    cycle_output,
                    gas_cost,
                    ..
                },
            ) => {
                let mut path = cycle.clone();
                path.extend(cycle.first().copied());
                let leg = Leg {
                    path,
                    pools_used: pools_used.clone(),
                    amount_in: *amount_in,
                    amount_out: *cycle_output,
                };
                self.build_legs(problem, &[leg], *amount_in, *cycle_output, *gas_cost)
                    .map(Some)
            }
            _ => Err(BaselineError::ObjectiveMismatch),
        }
    }

    fn build_legs(
        &self,
        problem: &Problem,
        legs: &[Leg],
        claimed_input: Amount,
        claimed_output: Amount,
        gas_cost: Amount,
    ) -> Result<TradePlan, BaselineError> {
        let mut state = Replay::new(problem)?;
        let (funded, limit) = problem.objective.funding();
        let dst = problem.objective.settlement_token();
        let mut allocated = Amount::ZERO;
        if !gas_cost.is_zero() {
            return Err(BaselineError::UnexpectedGasCharge);
        }
        if legs.is_empty() {
            return Err(BaselineError::InvalidPath(0));
        }
        for (index, leg) in legs.iter().enumerate() {
            let hops = leg.path.len().saturating_sub(1);
            if hops != leg.pools_used.len() {
                return Err(BaselineError::MissingHopAllocation {
                    leg: index,
                    hops,
                    pools: leg.pools_used.len(),
                });
            }
            if hops == 0
                || leg.path[0] != self.graph.address_of(funded.index())
                || leg.path[hops] != self.graph.address_of(dst.index())
            {
                return Err(BaselineError::InvalidPath(index));
            }
            allocated = allocated
                .checked_add(leg.amount_in)
                .ok_or(BaselineError::InputSumOverflow)?;
        }
        if allocated > limit {
            return Err(BaselineError::Overspent { allocated, limit });
        }
        if claimed_input != allocated {
            return Err(BaselineError::InputMismatch {
                claimed: claimed_input,
                allocated,
            });
        }

        let mut plan = TradePlan::default();
        let mut actual_output = Amount::ZERO;
        for (index, leg) in legs.iter().enumerate() {
            let mut amount = leg.amount_in;
            for (pair, pool) in leg.path.windows(2).zip(&leg.pools_used) {
                let swap = Swap {
                    pool: *self
                        .pool_ids
                        .get(pool)
                        .ok_or(BaselineError::UnknownPool(*pool))?,
                    token_in: self.token_id(pair[0])?,
                    amount_in: amount,
                    min_amount_out: Amount::ZERO,
                };
                let (received, output) =
                    state
                        .apply(swap)
                        .map_err(|reason| EvaluationError::InvalidSwap {
                            index: plan.swaps.len(),
                            reason,
                        })?;
                if received != self.token_id(pair[1])? {
                    return Err(BaselineError::InvalidPath(index));
                }
                plan.swaps.push(Swap {
                    min_amount_out: output,
                    ..swap
                });
                amount = output;
            }
            if amount != leg.amount_out {
                return Err(BaselineError::OutputMismatch {
                    claimed: leg.amount_out,
                    actual: amount,
                });
            }
            // Legs each terminate at the settlement token with no intermediate remainder.
            actual_output =
                actual_output
                    .checked_add(amount)
                    .ok_or(EvaluationError::InvalidSwap {
                        index: plan.swaps.len() - 1,
                        reason: crate::SwapError::BalanceOverflow,
                    })?;
        }
        if claimed_output != actual_output {
            return Err(BaselineError::OutputMismatch {
                claimed: claimed_output,
                actual: actual_output,
            });
        }
        Ok(plan)
    }
}

fn ids(
    addresses: impl Iterator<Item = Address>,
    duplicate: fn(Address) -> BaselineError,
) -> Result<HashMap<Address, u32>, BaselineError> {
    let mut ids = HashMap::new();
    for (index, address) in addresses.enumerate() {
        if ids.insert(address, index as u32).is_some() {
            return Err(duplicate(address));
        }
    }
    Ok(ids)
}

fn address(id: u32, namespace: u8) -> Address {
    let mut bytes = [0; 20];
    bytes[0] = namespace;
    bytes[16..].copy_from_slice(&id.to_be_bytes());
    Address::from(bytes)
}

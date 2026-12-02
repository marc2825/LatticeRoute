//! Replay in a market containing AMMs and aggregated order books.

use std::time::Instant;

use ruint::aliases::U384;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::clmm::{ConcentratedError, ConcentratedPool, ConcentratedState};
use crate::costs::{
    CostBreakdown, CostError, Counts, ExecutionCharges, FeeFunding, NetValue, RouteLimits,
    RoutePlan, apply_routes, route_counts, validate_execution,
};
use crate::evaluation::{Wallet, constant_product_swap};
use crate::model::check_token;
use crate::orderbook::{BookError, BookSide, DepthCursor, OrderBook};
use crate::{
    Amount, ConstantProductPool, Evaluation, EvaluationError, InputLimit, Objective, PoolId,
    ProblemError, Score, Swap, SwapError, TokenId, TradePlan,
};

mod search;
mod snapshot;
pub use search::{
    MarketSearch, MarketSearchOptions, MarketSearchRun, SearchStats, SearchStatus, SearchStrategy,
    TimedMarketSearchRun, VerifiedMarketCandidate, VerifiedMarketPlan,
};
pub use snapshot::{
    DepthChange, MarketDelta, MarketSnapshot, PoolChange, PoolUpdate, SnapshotError, WindowChange,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum MarketPool {
    ConstantProduct(ConstantProductPool),
    Concentrated(ConcentratedPool),
    OrderBook(OrderBookPool),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderBookPool {
    /// Base token followed by quote token.
    pub tokens: [TokenId; 2],
    pub balances: [Amount; 2],
    pub book: OrderBook,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketState {
    pub token_count: u32,
    /// The index in the vector is the pool ID.
    pub pools: Vec<MarketPool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketProblem {
    pub market: MarketState,
    pub objective: Objective,
    pub limits: RouteLimits,
    #[serde(default)]
    pub charges: ExecutionCharges,
    #[serde(default)]
    pub fee_funding: FeeFunding,
}

/// A solve request for a snapshot already held by a market search session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketRequest {
    pub objective: Objective,
    pub limits: RouteLimits,
    #[serde(default)]
    pub charges: ExecutionCharges,
    #[serde(default)]
    pub fee_funding: FeeFunding,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct MarketEvaluation {
    pub gross: Evaluation,
    pub charges: CostBreakdown,
    pub net: NetValue,
    pub routes_used: usize,
    pub capital_for_trading: Amount,
    pub concentrated_states: Vec<PoolPosition>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub order_book_states: Vec<BookPosition>,
    pub initialized_ticks_crossed: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PoolPosition {
    pub pool: PoolId,
    pub state: ConcentratedState,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct BookPosition {
    pub pool: PoolId,
    pub bids: DepthCursor,
    pub asks: DepthCursor,
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum MarketError {
    #[error(transparent)]
    Problem(#[from] ProblemError),
    #[error("invalid concentrated pool {pool:?}: {reason}")]
    ConcentratedPool {
        pool: PoolId,
        reason: ConcentratedError,
    },
    #[error("invalid order book {pool:?}: {reason}")]
    OrderBook { pool: PoolId, reason: BookError },
    #[error(transparent)]
    Execution(#[from] CostError),
    #[error("the market search beam width and path limit must be positive")]
    SearchOptions,
    #[error("market search and independent replay disagree on the score")]
    SearchScore,
}

#[derive(Clone, Copy)]
enum PoolState {
    ConstantProduct([Amount; 2]),
    Concentrated(ConcentratedState),
    OrderBook {
        balances: [Amount; 2],
        depth: [DepthCursor; 2],
    },
}

impl PoolState {
    fn balances(self) -> [Amount; 2] {
        match self {
            Self::ConstantProduct(reserves) => reserves,
            Self::Concentrated(state) => state.balances,
            Self::OrderBook { balances, .. } => balances,
        }
    }
}

#[derive(Clone, Copy)]
struct MarketStep {
    state: PoolState,
    amount_out: Amount,
    fee_numerator: U384,
    crossed: u32,
}

impl MarketPool {
    pub fn tokens(&self) -> [TokenId; 2] {
        match self {
            Self::ConstantProduct(pool) => pool.tokens,
            Self::Concentrated(pool) => pool.tokens,
            Self::OrderBook(pool) => pool.tokens,
        }
    }

    pub fn balances(&self) -> [Amount; 2] {
        self.state().balances()
    }

    fn state(&self) -> PoolState {
        match self {
            Self::ConstantProduct(pool) => PoolState::ConstantProduct(pool.reserves),
            Self::Concentrated(pool) => PoolState::Concentrated(pool.state),
            Self::OrderBook(pool) => PoolState::OrderBook {
                balances: pool.balances,
                depth: Default::default(),
            },
        }
    }

    fn validate(&self, token_count: u32, id: PoolId) -> Result<(), MarketError> {
        match self {
            Self::ConstantProduct(pool) => pool.validate(token_count, id)?,
            Self::Concentrated(pool) => {
                check_token(token_count, pool.tokens[0])?;
                check_token(token_count, pool.tokens[1])?;
                pool.validate()
                    .map_err(|reason| MarketError::ConcentratedPool { pool: id, reason })?;
            }
            Self::OrderBook(pool) => {
                check_token(token_count, pool.tokens[0])?;
                check_token(token_count, pool.tokens[1])?;
                if pool.tokens[0] == pool.tokens[1] {
                    return Err(ProblemError::IdenticalPoolTokens(id).into());
                }
                pool.book
                    .validate_depth(pool.balances)
                    .map_err(|reason| MarketError::OrderBook { pool: id, reason })?;
            }
        }
        Ok(())
    }

    fn quote(
        &self,
        state: PoolState,
        side: usize,
        amount: Amount,
    ) -> Result<MarketStep, SwapError> {
        match (self, state) {
            (Self::ConstantProduct(pool), PoolState::ConstantProduct(reserves)) => {
                let (reserves, amount_out, fee_numerator) =
                    constant_product_swap(reserves, side, amount, pool.fee_bps)?;
                Ok(MarketStep {
                    state: PoolState::ConstantProduct(reserves),
                    amount_out,
                    fee_numerator,
                    crossed: 0,
                })
            }
            (Self::Concentrated(pool), PoolState::Concentrated(state)) => {
                let quote = pool.quote_from(state, side, amount)?;
                Ok(MarketStep {
                    state: PoolState::Concentrated(quote.state),
                    amount_out: quote.amount_out,
                    fee_numerator: U384::from(quote.fee) * U384::from(crate::FEE_DENOMINATOR),
                    crossed: quote.initialized_ticks_crossed,
                })
            }
            (
                Self::OrderBook(pool),
                PoolState::OrderBook {
                    mut balances,
                    mut depth,
                },
            ) => {
                let filled = pool
                    .book
                    .fill_from(book_side(side), depth[side], amount, |_| {})?;
                balances[side] = balances[side]
                    .checked_add(amount)
                    .ok_or(SwapError::ReserveOverflow)?;
                balances[1 - side] = balances[1 - side]
                    .checked_sub(filled.amount_out)
                    .ok_or(BookError::UnfundedDepth(1 - side))?;
                depth[side] = filled.cursor;
                Ok(MarketStep {
                    state: PoolState::OrderBook { balances, depth },
                    amount_out: filled.amount_out,
                    fee_numerator: U384::from(filled.fee) * U384::from(crate::FEE_DENOMINATOR),
                    crossed: 0,
                })
            }
            _ => unreachable!("replay state has the pool's model"),
        }
    }

    fn book_amount(&self, side: usize, budget: Amount) -> Option<Amount> {
        if let Self::OrderBook(pool) = self {
            pool.book
                .affordable(book_side(side), DepthCursor::default(), budget)
        } else {
            None
        }
    }
}

fn book_side(side: usize) -> BookSide {
    if side == 0 {
        BookSide::SellBase
    } else {
        BookSide::BuyBase
    }
}

pub(crate) struct MarketReplay<'a> {
    market: &'a MarketState,
    pub(crate) wallet: Wallet,
    pools: Vec<PoolState>,
    ticks_crossed: u64,
}

pub(crate) struct MarketOutcome {
    pub(crate) gross: Evaluation,
    pub(crate) concentrated_states: Vec<PoolPosition>,
    pub(crate) order_book_states: Vec<BookPosition>,
    pub(crate) initialized_ticks_crossed: u64,
}

impl<'a> MarketReplay<'a> {
    pub(crate) fn new(market: &'a MarketState, objective: Objective, capital: Amount) -> Self {
        Self {
            market,
            wallet: Wallet::new(objective, market.token_count, market.pools.len(), capital),
            pools: market.pools.iter().map(MarketPool::state).collect(),
            ticks_crossed: 0,
        }
    }

    pub(crate) fn swap(&mut self, swap: Swap) -> Result<(TokenId, Amount), SwapError> {
        let index = swap.pool.index();
        let pool = self
            .market
            .pools
            .get(index)
            .ok_or(SwapError::UnknownPool(swap.pool))?;
        let tokens = pool.tokens();
        let side = tokens
            .iter()
            .position(|&token| token == swap.token_in)
            .ok_or(SwapError::TokenNotInPool {
                pool: swap.pool,
                token: swap.token_in,
            })?;
        let remaining = self.wallet.debit(swap)?;
        let step = pool.quote(self.pools[index], side, swap.amount_in)?;
        let token_out = tokens[1 - side];
        self.wallet.transfer(
            swap,
            token_out,
            remaining,
            step.amount_out,
            step.fee_numerator,
        )?;
        self.pools[index] = step.state;
        self.ticks_crossed += u64::from(step.crossed);
        Ok((token_out, step.amount_out))
    }

    pub(crate) fn finish(self) -> Result<MarketOutcome, EvaluationError> {
        let gross = self
            .wallet
            .finish(self.pools.iter().map(|state| state.balances()).collect())?;
        let mut concentrated_states = Vec::new();
        let mut order_book_states = Vec::new();
        for (index, state) in self.pools.into_iter().enumerate() {
            let pool = PoolId(index as u32);
            match state {
                PoolState::Concentrated(state) => {
                    concentrated_states.push(PoolPosition { pool, state })
                }
                PoolState::OrderBook {
                    depth: [bids, asks],
                    ..
                } => {
                    order_book_states.push(BookPosition { pool, bids, asks });
                }
                PoolState::ConstantProduct(_) => {}
            }
        }
        Ok(MarketOutcome {
            gross,
            concentrated_states,
            order_book_states,
            initialized_ticks_crossed: self.ticks_crossed,
        })
    }
}

impl MarketState {
    pub fn validate(&self) -> Result<(), MarketError> {
        u32::try_from(self.pools.len()).map_err(|_| ProblemError::TooManyPools)?;
        for (index, pool) in self.pools.iter().enumerate() {
            pool.validate(self.token_count, PoolId(index as u32))?;
        }
        Ok(())
    }

    pub(crate) fn custody(&self, token: TokenId) -> U384 {
        self.pools
            .iter()
            .filter_map(|pool| {
                pool.tokens()
                    .iter()
                    .position(|&asset| asset == token)
                    .map(|side| U384::from(pool.balances()[side]))
            })
            .sum()
    }
}

impl MarketProblem {
    pub fn request(&self) -> MarketRequest {
        MarketRequest {
            objective: self.objective,
            limits: self.limits,
            charges: self.charges,
            fee_funding: self.fee_funding,
        }
    }

    pub fn validate(&self) -> Result<(), MarketError> {
        self.objective.validate(self.market.token_count)?;
        self.market.validate()?;
        validate_execution(self.objective, self.charges, self.fee_funding)?;
        Ok(())
    }

    pub fn evaluate(&self, plan: &RoutePlan) -> Result<MarketEvaluation, MarketError> {
        self.validate()?;
        self.request().evaluate(&self.market, plan)
    }

    /// Gross custody upper bound, in the settlement token's base units.
    pub fn upper_bound(&self) -> Result<NetValue, MarketError> {
        self.validate()?;
        let sum = self.market.custody(self.objective.settlement_token());
        Ok(NetValue::difference(
            sum.min(U384::from(Amount::MAX)),
            U384::ZERO,
        ))
    }

    /// Try each direct pool, with whole-lot sizing for order books when the input is a budget.
    /// Include the empty plan when valid.
    pub fn solve_direct(&self) -> Result<Option<RoutePlan>, MarketError> {
        self.validate()?;
        Ok(self.request().direct(&self.market))
    }
}

impl MarketRequest {
    fn validate(self, market: &MarketState) -> Result<(), MarketError> {
        self.objective.validate(market.token_count)?;
        validate_execution(self.objective, self.charges, self.fee_funding)?;
        Ok(())
    }

    fn evaluate(
        self,
        market: &MarketState,
        plan: &RoutePlan,
    ) -> Result<MarketEvaluation, MarketError> {
        let (_, counts) = route_counts(self.limits, plan)?;
        let charges = self.charges.calculate(counts)?;
        let capital = self
            .fee_funding
            .trading_capital(self.objective.funding().1, charges)?;
        let mut replay = MarketReplay::new(market, self.objective, capital);
        apply_routes(self.objective, plan, |swap| replay.swap(swap))?;
        let MarketOutcome {
            gross,
            concentrated_states,
            order_book_states,
            initialized_ticks_crossed,
        } = replay.finish().map_err(CostError::from)?;
        Ok(MarketEvaluation {
            net: NetValue::from_gross(gross.score, charges.total),
            gross,
            charges,
            routes_used: plan.routes.len(),
            capital_for_trading: capital,
            concentrated_states,
            order_book_states,
            initialized_ticks_crossed,
        })
    }

    fn direct(self, market: &MarketState) -> Option<RoutePlan> {
        self.scan_direct(market, usize::MAX, None).0
    }

    fn scan_direct(
        self,
        market: &MarketState,
        pool_limit: usize,
        deadline: Option<Instant>,
    ) -> (Option<RoutePlan>, u64) {
        let Objective::Swap {
            token_in,
            token_out,
            input,
        } = self.objective
        else {
            return (Some(RoutePlan::default()), 0);
        };
        let amount = input.amount();
        let empty =
            (matches!(input, InputLimit::AtMost(_)) || amount.is_zero()).then(RoutePlan::default);
        if amount.is_zero()
            || self.limits.max_pools == 0
            || self.limits.max_routes == 0
            || self.limits.max_hops_per_route == 0
        {
            return (empty, 0);
        }
        let Ok(charges) = self.charges.calculate(Counts {
            routes: 1,
            pools: 1,
            swaps: 1,
        }) else {
            return (empty, 0);
        };
        if self.fee_funding.trading_capital(amount, charges).is_err() {
            return (empty, 0);
        }
        let mut best = empty.map(|plan| (NetValue::default(), plan));
        let mut quotes = 0;
        for (index, pool) in market.pools.iter().take(pool_limit).enumerate() {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            let tokens = pool.tokens();
            let Some(side) = tokens.iter().position(|&token| token == token_in) else {
                continue;
            };
            if tokens[1 - side] != token_out {
                continue;
            }
            let spend = if matches!(input, InputLimit::AtMost(_)) {
                pool.book_amount(side, amount).unwrap_or(amount)
            } else {
                amount
            };
            quotes += 1;
            let Ok(step) = pool.quote(pool.state(), side, spend) else {
                continue;
            };
            if step.amount_out.is_zero() {
                continue;
            }
            let score = NetValue::from_gross(Score::Output(step.amount_out), charges.total);
            if best.as_ref().is_none_or(|(value, _)| score > *value) {
                let swap = Swap {
                    pool: PoolId(index as u32),
                    token_in,
                    amount_in: spend,
                    min_amount_out: Amount::ZERO,
                };
                best = Some((
                    score,
                    RoutePlan {
                        routes: vec![TradePlan { swaps: vec![swap] }],
                    },
                ));
            }
        }
        (best.map(|(_, plan)| plan), quotes)
    }
}

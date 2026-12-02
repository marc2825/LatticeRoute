use ruint::{Uint, aliases::U384};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    Amount, FEE_DENOMINATOR, InputLimit, Objective, PoolId, Problem, ProblemError, Swap, TokenId,
    TradePlan,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BalanceChange {
    Gain(Amount),
    Unchanged,
    Loss(Amount),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Score {
    Output(Amount),
    Profit(BalanceChange),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluation {
    pub score: Score,
    pub spent_input: Option<Amount>,
    pub final_balances: Vec<Amount>,
    pub final_reserves: Vec<[Amount; 2]>,
    /// Exact fees by token, in 1/10,000 of a base unit.
    pub fee_numerators: Vec<U384>,
    pub pools_used: usize,
}

#[derive(Debug, Clone)]
pub struct VerifiedPlan {
    pub plan: TradePlan,
    pub evaluation: Evaluation,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum EvaluationError {
    #[error(transparent)]
    InvalidProblem(#[from] ProblemError),
    #[error("swap {index}: {reason}")]
    InvalidSwap { index: usize, reason: SwapError },
    #[error("token {token:?} has an unsettled balance of {amount}")]
    UnsettledBalance { token: TokenId, amount: Amount },
    #[error("input balance {ending} exceeds starting balance {starting}")]
    InputSurplus { starting: Amount, ending: Amount },
    #[error("exact input requires {expected} but swaps consumed {spent}")]
    ExactInput { expected: Amount, spent: Amount },
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum SwapError {
    #[error("unknown pool {0:?}")]
    UnknownPool(PoolId),
    #[error("token {token:?} is absent from pool {pool:?}")]
    TokenNotInPool { pool: PoolId, token: TokenId },
    #[error("input is zero")]
    ZeroInput,
    #[error("token {token:?} needs {required} but available balance is {available}")]
    InsufficientBalance {
        token: TokenId,
        required: Amount,
        available: Amount,
    },
    #[error("swap returns zero after rounding")]
    ZeroOutput,
    #[error("output {actual} is below the minimum {minimum}")]
    MinimumOutput { minimum: Amount, actual: Amount },
    #[error("the post-swap reserve exceeds the amount type")]
    ReserveOverflow,
    #[error("the post-swap wallet balance exceeds the amount type")]
    BalanceOverflow,
    #[error(transparent)]
    Concentrated(#[from] crate::clmm::ConcentratedError),
    #[error(transparent)]
    OrderBook(#[from] crate::orderbook::BookError),
}

/// Recompute the score from the supplied snapshot and ordered swaps.
///
/// Any invalid step or incomplete settlement returns an error before a score is made available.
pub fn evaluate(problem: &Problem, plan: &TradePlan) -> Result<Evaluation, EvaluationError> {
    let mut state = Replay::new(problem)?;
    for (index, swap) in plan.swaps.iter().enumerate() {
        state
            .apply(*swap)
            .map_err(|reason| EvaluationError::InvalidSwap { index, reason })?;
    }
    state.finish()
}

#[derive(Clone)]
pub(crate) struct Replay<'a> {
    problem: &'a Problem,
    wallet: Wallet,
    reserves: Vec<[Amount; 2]>,
}

#[derive(Clone)]
pub(crate) struct Wallet {
    objective: Objective,
    initial_funding: Amount,
    balances: Vec<Amount>,
    fee_numerators: Vec<U384>,
    pools_used: Vec<bool>,
}

impl<'a> Replay<'a> {
    pub(crate) fn new(problem: &'a Problem) -> Result<Self, ProblemError> {
        problem.validate()?;
        Ok(Self::with_funding(problem, problem.objective.funding().1))
    }

    pub(crate) fn with_funding(problem: &'a Problem, capital: Amount) -> Self {
        Self {
            problem,
            wallet: Wallet::new(
                problem.objective,
                problem.market.token_count,
                problem.market.pools.len(),
                capital,
            ),
            reserves: problem
                .market
                .pools
                .iter()
                .map(|pool| pool.reserves)
                .collect(),
        }
    }

    pub(crate) fn apply(&mut self, swap: Swap) -> Result<(TokenId, Amount), SwapError> {
        let pool_idx = swap.pool.index();
        let pool = self
            .problem
            .market
            .pools
            .get(pool_idx)
            .ok_or(SwapError::UnknownPool(swap.pool))?;
        let input_side = pool
            .tokens
            .iter()
            .position(|&token| token == swap.token_in)
            .ok_or(SwapError::TokenNotInPool {
                pool: swap.pool,
                token: swap.token_in,
            })?;
        let output_side = 1 - input_side;
        let token_out = pool.tokens[output_side];
        let balance_in = self.wallet.debit(swap)?;
        let reserves = &mut self.reserves[pool_idx];
        let (next, output, fee) =
            constant_product_swap(*reserves, input_side, swap.amount_in, pool.fee_bps)?;
        self.wallet
            .transfer(swap, token_out, balance_in, output, fee)?;
        *reserves = next;
        Ok((token_out, output))
    }

    pub(crate) fn balance(&self, token: TokenId) -> Amount {
        self.wallet.balance(token)
    }

    pub(crate) fn reserves(&self, pool: PoolId) -> [Amount; 2] {
        self.reserves[pool.index()]
    }

    pub(crate) fn finish(self) -> Result<Evaluation, EvaluationError> {
        self.wallet.finish(self.reserves)
    }
}

impl Wallet {
    pub(crate) fn new(
        objective: Objective,
        token_count: u32,
        pool_count: usize,
        capital: Amount,
    ) -> Self {
        let size = token_count as usize;
        let mut balances = vec![Amount::ZERO; size];
        balances[objective.funding().0.index()] = capital;
        Self {
            objective,
            initial_funding: capital,
            balances,
            fee_numerators: vec![U384::ZERO; size],
            pools_used: vec![false; pool_count],
        }
    }

    pub(crate) fn debit(&self, swap: Swap) -> Result<Amount, SwapError> {
        self.balance_after_debit(swap.token_in, swap.amount_in)
    }

    fn balance_after_debit(&self, token: TokenId, amount: Amount) -> Result<Amount, SwapError> {
        let available = self.balance(token);
        if amount.is_zero() {
            return Err(SwapError::ZeroInput);
        }
        available
            .checked_sub(amount)
            .ok_or(SwapError::InsufficientBalance {
                token,
                required: amount,
                available,
            })
    }

    pub(crate) fn withdraw(&mut self, token: TokenId, amount: Amount) -> Result<(), SwapError> {
        self.balances[token.index()] = self.balance_after_debit(token, amount)?;
        Ok(())
    }

    pub(crate) fn deposit(&mut self, token: TokenId, amount: Amount) -> Result<(), SwapError> {
        let balance = &mut self.balances[token.index()];
        *balance = balance
            .checked_add(amount)
            .ok_or(SwapError::BalanceOverflow)?;
        Ok(())
    }

    pub(crate) fn transfer(
        &mut self,
        swap: Swap,
        token_out: TokenId,
        balance_in: Amount,
        output: Amount,
        fee: U384,
    ) -> Result<(), SwapError> {
        if output.is_zero() {
            return Err(SwapError::ZeroOutput);
        }
        if output < swap.min_amount_out {
            return Err(SwapError::MinimumOutput {
                minimum: swap.min_amount_out,
                actual: output,
            });
        }
        self.deposit(token_out, output)?;
        let input_idx = swap.token_in.index();
        self.balances[input_idx] = balance_in;
        self.fee_numerators[input_idx] += fee;
        self.pools_used[swap.pool.index()] = true;
        Ok(())
    }

    pub(crate) fn balance(&self, token: TokenId) -> Amount {
        self.balances[token.index()]
    }

    pub(crate) fn finish(self, reserves: Vec<[Amount; 2]>) -> Result<Evaluation, EvaluationError> {
        let (funded, _) = self.objective.funding();
        let start = self.initial_funding;
        let settlement = self.objective.settlement_token();
        for (index, &balance) in self.balances.iter().enumerate() {
            if index != funded.index() && index != settlement.index() && !balance.is_zero() {
                return Err(EvaluationError::UnsettledBalance {
                    token: TokenId(index as u32),
                    amount: balance,
                });
            }
        }
        let ending = self.balances[funded.index()];
        let (score, spent_input) = match self.objective {
            Objective::Swap { input, .. } => {
                let spent = start
                    .checked_sub(ending)
                    .ok_or(EvaluationError::InputSurplus {
                        starting: start,
                        ending,
                    })?;
                if let InputLimit::Exact(expected) = input
                    && spent != expected
                {
                    return Err(EvaluationError::ExactInput { expected, spent });
                }
                (
                    Score::Output(self.balances[settlement.index()]),
                    Some(spent),
                )
            }
            Objective::Arbitrage { .. } => {
                let profit = match ending.cmp(&start) {
                    std::cmp::Ordering::Greater => BalanceChange::Gain(ending - start),
                    std::cmp::Ordering::Equal => BalanceChange::Unchanged,
                    std::cmp::Ordering::Less => BalanceChange::Loss(start - ending),
                };
                (Score::Profit(profit), None)
            }
        };
        Ok(Evaluation {
            score,
            spent_input,
            final_balances: self.balances,
            final_reserves: reserves,
            fee_numerators: self.fee_numerators,
            pools_used: self.pools_used.iter().filter(|&&used| used).count(),
        })
    }
}

pub(crate) fn constant_product_swap(
    mut reserves: [Amount; 2],
    side: usize,
    amount: Amount,
    fee_bps: u16,
) -> Result<([Amount; 2], Amount, U384), SwapError> {
    let reserve_in = reserves[side]
        .checked_add(amount)
        .ok_or(SwapError::ReserveOverflow)?;
    let output = constant_product_out(reserves[side], reserves[1 - side], amount, fee_bps);
    reserves[side] = reserve_in;
    reserves[1 - side] -= output;
    Ok((reserves, output, U384::from(amount) * U384::from(fee_bps)))
}

pub(crate) fn constant_product_out(
    reserve_in: Amount,
    reserve_out: Amount,
    amount_in: Amount,
    fee_bps: u16,
) -> Amount {
    // The numerator needs up to 526 bits. A single floor after division
    // preserves integer settlement and never drains a positive output reserve.
    type Wide = Uint<576, 9>;
    let effective_in = Wide::from(amount_in) * Wide::from(FEE_DENOMINATOR - fee_bps);
    let numerator = effective_in * Wide::from(reserve_out);
    let denominator = Wide::from(reserve_in) * Wide::from(FEE_DENOMINATOR) + effective_in;
    Amount::from(numerator / denominator)
}

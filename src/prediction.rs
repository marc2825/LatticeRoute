//! Integer settlement for a single condition and its complete set of outcome tokens.

use std::collections::{HashMap, HashSet};

use ruint::aliases::{U384, U512};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::costs::{
    CostBreakdown, CostError, Counts, ExecutionCharges, FeeFunding, NetValue, validate_execution,
};
use crate::evaluation::Wallet;
use crate::market::{
    BookPosition, MarketError, MarketOutcome, MarketReplay, MarketState, PoolPosition,
};
use crate::model::check_token;
use crate::{
    Amount, Evaluation, EvaluationError, Objective, ProblemError, Swap, SwapError, TokenId,
};

mod complete_set;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutcomeCondition {
    pub collateral: TokenId,
    pub outcomes: Vec<TokenId>,
    /// Total outstanding claims per outcome, including holdings outside the modeled market.
    pub outstanding: Vec<Amount>,
    pub locked_collateral: Amount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payout_numerators: Option<Vec<Amount>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictionProblem {
    pub market: MarketState,
    pub condition: OutcomeCondition,
    pub objective: Objective,
    pub limits: PredictionLimits,
    #[serde(default)]
    pub charges: ExecutionCharges,
    #[serde(default)]
    pub settlement_gas: SettlementGas,
    #[serde(default)]
    pub fee_funding: FeeFunding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictionLimits {
    pub max_steps: usize,
    pub max_pools: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SettlementGas {
    pub split_units: u64,
    pub merge_units: u64,
    pub redeem_units: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictionPlan {
    /// Actions share the same wallet and pool state, in order.
    pub steps: Vec<PredictionStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum PredictionStep {
    Swap(Swap),
    Split {
        amount: Amount,
    },
    Merge {
        amount: Amount,
    },
    /// Burn the wallet's entire balance of each specified outcome token.
    Redeem {
        outcomes: Vec<TokenId>,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PredictionEvaluation {
    pub gross: Evaluation,
    pub charges: CostBreakdown,
    pub net: NetValue,
    pub steps_used: usize,
    pub capital_for_trading: Amount,
    pub final_condition: OutcomeCondition,
    pub concentrated_states: Vec<PoolPosition>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub order_book_states: Vec<BookPosition>,
    pub initialized_ticks_crossed: u64,
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum PredictionError {
    #[error(transparent)]
    Problem(#[from] ProblemError),
    #[error(transparent)]
    Market(#[from] MarketError),
    #[error(transparent)]
    Cost(#[from] CostError),
    #[error(transparent)]
    Settlement(#[from] EvaluationError),
    #[error(
        "a condition needs between two and 256 outcomes and one outstanding amount per outcome"
    )]
    OutcomeCount,
    #[error("outcome {0:?} is repeated or equals the collateral token")]
    OutcomeToken(TokenId),
    #[error(
        "payout numerators must match the outcomes and sum to a positive amount without overflow"
    )]
    Payout,
    #[error("the condition does not have enough collateral to back its outstanding claims")]
    Backing,
    #[error("modeled holdings exceed the outstanding supply of outcome {0:?}")]
    Holdings(TokenId),
    #[error("settlement gas units require a gas price schedule")]
    GasSchedule,
    #[error(
        "complete-set search requires collateral arbitrage with one fee-free common-lot book per outcome"
    )]
    CompleteSetMarket,
    #[error("step count {used} exceeds limit {limit}")]
    TooManySteps { used: usize, limit: usize },
    #[error("step {index}: {reason}")]
    Step {
        index: usize,
        reason: PredictionStepError,
    },
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum PredictionStepError {
    #[error(transparent)]
    WalletOrSwap(#[from] SwapError),
    #[error("the condition has unresolved payouts")]
    Unresolved,
    #[error("redemption needs at least one outcome")]
    EmptyRedemption,
    #[error("outcome {0:?} is repeated in the redemption")]
    DuplicateRedemption(TokenId),
    #[error("token {0:?} is not an outcome of this condition")]
    UnknownOutcome(TokenId),
    #[error("settlement exceeds the condition's collateral or outcome supply")]
    InsufficientBacking,
    #[error("collateral or outcome supply exceeds the amount type")]
    Overflow,
}

impl OutcomeCondition {
    fn validate(
        &self,
        market: &MarketState,
        funding: (TokenId, Amount),
    ) -> Result<Option<Amount>, PredictionError> {
        if !(2..=256).contains(&self.outcomes.len())
            || self.outcomes.len() != self.outstanding.len()
        {
            return Err(PredictionError::OutcomeCount);
        }
        check_token(market.token_count, self.collateral)?;
        let mut holdings = HashMap::with_capacity(self.outcomes.len());
        for &token in &self.outcomes {
            check_token(market.token_count, token)?;
            let held = if token == funding.0 {
                U384::from(funding.1)
            } else {
                U384::ZERO
            };
            if token == self.collateral || holdings.insert(token, held).is_some() {
                return Err(PredictionError::OutcomeToken(token));
            }
        }
        for pool in &market.pools {
            for (token, amount) in pool.tokens().into_iter().zip(pool.balances()) {
                if let Some(held) = holdings.get_mut(&token) {
                    *held += U384::from(amount);
                }
            }
        }
        for (&token, &supply) in self.outcomes.iter().zip(&self.outstanding) {
            if holdings[&token] > U384::from(supply) {
                return Err(PredictionError::Holdings(token));
            }
        }
        let Some(payout) = &self.payout_numerators else {
            if self
                .outstanding
                .iter()
                .any(|&supply| supply > self.locked_collateral)
            {
                return Err(PredictionError::Backing);
            }
            return Ok(None);
        };
        if payout.len() != self.outcomes.len() {
            return Err(PredictionError::Payout);
        }
        let denominator = payout
            .iter()
            .copied()
            .try_fold(Amount::ZERO, Amount::checked_add)
            .filter(|sum| !sum.is_zero())
            .ok_or(PredictionError::Payout)?;
        let liability = payout
            .iter()
            .zip(&self.outstanding)
            .map(|(&numerator, &supply)| U512::from(numerator) * U512::from(supply))
            .sum::<U512>();
        if liability > U512::from(self.locked_collateral) * U512::from(denominator) {
            return Err(PredictionError::Backing);
        }
        Ok(Some(denominator))
    }

    fn split(&mut self, wallet: &mut Wallet, amount: Amount) -> Result<(), PredictionStepError> {
        wallet.withdraw(self.collateral, amount)?;
        self.locked_collateral = self
            .locked_collateral
            .checked_add(amount)
            .ok_or(PredictionStepError::Overflow)?;
        for (&token, supply) in self.outcomes.iter().zip(&mut self.outstanding) {
            *supply = supply
                .checked_add(amount)
                .ok_or(PredictionStepError::Overflow)?;
            wallet.deposit(token, amount)?;
        }
        Ok(())
    }

    fn merge(&mut self, wallet: &mut Wallet, amount: Amount) -> Result<(), PredictionStepError> {
        for (&token, supply) in self.outcomes.iter().zip(&mut self.outstanding) {
            wallet.withdraw(token, amount)?;
            *supply = supply
                .checked_sub(amount)
                .ok_or(PredictionStepError::InsufficientBacking)?;
        }
        self.release(wallet, amount)
    }

    fn redeem(
        &mut self,
        wallet: &mut Wallet,
        tokens: &[TokenId],
        denominator: Option<Amount>,
    ) -> Result<(), PredictionStepError> {
        if tokens.is_empty() {
            return Err(PredictionStepError::EmptyRedemption);
        }
        let (payouts, denominator) = self
            .payout_numerators
            .as_ref()
            .zip(denominator)
            .ok_or(PredictionStepError::Unresolved)?;
        let mut seen = HashSet::new();
        let mut total = Amount::ZERO;
        for &token in tokens {
            let index = self
                .outcomes
                .iter()
                .position(|&outcome| outcome == token)
                .ok_or(PredictionStepError::UnknownOutcome(token))?;
            if !seen.insert(token) {
                return Err(PredictionStepError::DuplicateRedemption(token));
            }
            let balance = wallet.balance(token);
            wallet.withdraw(token, balance)?;
            self.outstanding[index] = self.outstanding[index]
                .checked_sub(balance)
                .ok_or(PredictionStepError::InsufficientBacking)?;
            let amount = Amount::from(
                U512::from(balance) * U512::from(payouts[index]) / U512::from(denominator),
            );
            total = total
                .checked_add(amount)
                .ok_or(PredictionStepError::Overflow)?;
        }
        self.release(wallet, total)
    }

    fn release(&mut self, wallet: &mut Wallet, amount: Amount) -> Result<(), PredictionStepError> {
        self.locked_collateral = self
            .locked_collateral
            .checked_sub(amount)
            .ok_or(PredictionStepError::InsufficientBacking)?;
        wallet.deposit(self.collateral, amount)?;
        Ok(())
    }
}

impl PredictionProblem {
    pub fn validate(&self) -> Result<(), PredictionError> {
        self.payout_denominator().map(|_| ())
    }

    fn payout_denominator(&self) -> Result<Option<Amount>, PredictionError> {
        self.objective.validate(self.market.token_count)?;
        self.market.validate()?;
        validate_execution(self.objective, self.charges, self.fee_funding)?;
        if self.charges.gas.is_none() && self.settlement_gas != SettlementGas::default() {
            return Err(PredictionError::GasSchedule);
        }
        self.condition
            .validate(&self.market, self.objective.funding())
    }

    pub fn evaluate(&self, plan: &PredictionPlan) -> Result<PredictionEvaluation, PredictionError> {
        let denominator = self.payout_denominator()?;
        let charges = self.plan_cost(plan)?;
        let capital = self
            .fee_funding
            .trading_capital(self.objective.funding().1, charges)?;
        let mut replay = MarketReplay::new(&self.market, self.objective, capital);
        let mut condition = self.condition.clone();
        for (index, step) in plan.steps.iter().enumerate() {
            let result = match step {
                PredictionStep::Swap(swap) => replay
                    .swap(*swap)
                    .map(|_| ())
                    .map_err(PredictionStepError::from),
                PredictionStep::Split { amount } => condition.split(&mut replay.wallet, *amount),
                PredictionStep::Merge { amount } => condition.merge(&mut replay.wallet, *amount),
                PredictionStep::Redeem { outcomes } => {
                    condition.redeem(&mut replay.wallet, outcomes, denominator)
                }
            };
            result.map_err(|reason| PredictionError::Step { index, reason })?;
        }
        let MarketOutcome {
            gross,
            order_book_states,
            concentrated_states,
            initialized_ticks_crossed,
        } = replay.finish()?;
        Ok(PredictionEvaluation {
            net: NetValue::from_gross(gross.score, charges.total),
            gross,
            charges,
            steps_used: plan.steps.len(),
            capital_for_trading: capital,
            final_condition: condition,
            concentrated_states,
            order_book_states,
            initialized_ticks_crossed,
        })
    }

    /// A conservative integer bound that includes escrow when settling in collateral.
    pub fn upper_bound(&self) -> Result<NetValue, PredictionError> {
        self.validate()?;
        let token = self.objective.settlement_token();
        let maximum = U384::from(Amount::MAX);
        let bound = if self.condition.outcomes.contains(&token) {
            maximum
        } else {
            let mut held = self.market.custody(token);
            if token == self.condition.collateral {
                held += U384::from(self.condition.locked_collateral);
            }
            held.min(maximum)
        };
        Ok(NetValue::difference(bound, U384::ZERO))
    }

    fn plan_cost(&self, plan: &PredictionPlan) -> Result<CostBreakdown, PredictionError> {
        let used = plan.steps.len();
        if used > self.limits.max_steps {
            return Err(PredictionError::TooManySteps {
                used,
                limit: self.limits.max_steps,
            });
        }
        let mut pools = HashSet::new();
        let mut swaps = 0;
        let mut gas_units = 0u128;
        for step in &plan.steps {
            gas_units += u128::from(match step {
                PredictionStep::Swap(swap) => {
                    pools.insert(swap.pool);
                    swaps += 1;
                    0
                }
                PredictionStep::Split { .. } => self.settlement_gas.split_units,
                PredictionStep::Merge { .. } => self.settlement_gas.merge_units,
                PredictionStep::Redeem { .. } => self.settlement_gas.redeem_units,
            });
        }
        if pools.len() > self.limits.max_pools {
            return Err(CostError::TooManyPools {
                used: pools.len(),
                limit: self.limits.max_pools,
            }
            .into());
        }
        Ok(self.charges.calculate_with_gas(
            Counts {
                routes: usize::from(used > 0),
                pools: pools.len(),
                swaps,
            },
            gas_units,
        )?)
    }
}

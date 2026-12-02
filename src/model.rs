use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use ruint::aliases::U256 as Amount;

pub const FEE_DENOMINATOR: u16 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TokenId(pub u32);

impl TokenId {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PoolId(pub u32);

impl PoolId {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConstantProductPool {
    pub tokens: [TokenId; 2],
    pub reserves: [Amount; 2],
    pub fee_bps: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Market {
    pub token_count: u32,
    /// A pool's index in this vector is its ID.
    pub pools: Vec<ConstantProductPool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputLimit {
    Exact(Amount),
    AtMost(Amount),
}

impl InputLimit {
    pub fn amount(self) -> Amount {
        match self {
            Self::Exact(amount) | Self::AtMost(amount) => amount,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Objective {
    /// Maximize the output balance. The input limit applies to the net debit.
    Swap {
        token_in: TokenId,
        token_out: TokenId,
        input: InputLimit,
    },
    /// Maximize the change in the balance of the funded token.
    Arbitrage { token: TokenId, capital: Amount },
}

impl Objective {
    pub(crate) fn funding(self) -> (TokenId, Amount) {
        match self {
            Self::Swap {
                token_in, input, ..
            } => (token_in, input.amount()),
            Self::Arbitrage { token, capital } => (token, capital),
        }
    }

    pub(crate) fn settlement_token(self) -> TokenId {
        match self {
            Self::Swap { token_out, .. } => token_out,
            Self::Arbitrage { token, .. } => token,
        }
    }

    pub(crate) fn validate(self, token_count: u32) -> Result<(), ProblemError> {
        let (funded, _) = self.funding();
        let settlement = self.settlement_token();
        check_token(token_count, funded)?;
        check_token(token_count, settlement)?;
        if matches!(self, Self::Swap { .. }) && funded == settlement {
            return Err(ProblemError::IdenticalSwapTokens);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Problem {
    pub market: Market,
    pub objective: Objective,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Swap {
    pub pool: PoolId,
    pub token_in: TokenId,
    pub amount_in: Amount,
    #[serde(default)]
    pub min_amount_out: Amount,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TradePlan {
    /// Executed in the given order on shared wallet and pool state.
    pub swaps: Vec<Swap>,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ProblemError {
    #[error("token {0:?} is outside the market")]
    UnknownToken(TokenId),
    #[error("the market has too many pools for its ID type")]
    TooManyPools,
    #[error("pool {0:?} has two identical tokens")]
    IdenticalPoolTokens(PoolId),
    #[error("pool {0:?} has a zero reserve")]
    EmptyReserve(PoolId),
    #[error("pool {pool:?} has an invalid fee of {fee_bps} bps")]
    InvalidFee { pool: PoolId, fee_bps: u16 },
    #[error("a swap objective requires distinct input and output tokens")]
    IdenticalSwapTokens,
}

impl Problem {
    pub fn validate(&self) -> Result<(), ProblemError> {
        self.objective.validate(self.market.token_count)?;
        self.market.validate()
    }
}

impl Market {
    pub fn validate(&self) -> Result<(), ProblemError> {
        u32::try_from(self.pools.len()).map_err(|_| ProblemError::TooManyPools)?;
        for (index, pool) in self.pools.iter().enumerate() {
            pool.validate(self.token_count, PoolId(index as u32))?;
        }
        Ok(())
    }
}

impl ConstantProductPool {
    pub(crate) fn validate(&self, token_count: u32, id: PoolId) -> Result<(), ProblemError> {
        check_token(token_count, self.tokens[0])?;
        check_token(token_count, self.tokens[1])?;
        if self.tokens[0] == self.tokens[1] {
            return Err(ProblemError::IdenticalPoolTokens(id));
        }
        if self.reserves.contains(&Amount::ZERO) {
            return Err(ProblemError::EmptyReserve(id));
        }
        if self.fee_bps >= FEE_DENOMINATOR {
            return Err(ProblemError::InvalidFee {
                pool: id,
                fee_bps: self.fee_bps,
            });
        }
        Ok(())
    }
}

pub(crate) fn check_token(token_count: u32, token: TokenId) -> Result<(), ProblemError> {
    if token.0 >= token_count {
        return Err(ProblemError::UnknownToken(token));
    }
    Ok(())
}

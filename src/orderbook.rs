//! Integer replay for a frozen, aggregated limit-order book.

use ruint::aliases::U512;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{Amount, FEE_DENOMINATOR};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookSide {
    SellBase,
    BuyBase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceLevel {
    /// Quote-token units per base lot.
    pub price: Amount,
    pub lots: Amount,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderBook {
    pub base_lot: Amount,
    /// Taker fee charged in the input token.
    pub fee_bps: u16,
    /// Highest bid first.
    pub bids: Vec<PriceLevel>,
    /// Lowest ask first.
    pub asks: Vec<PriceLevel>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct BookFill {
    pub amount_out: Amount,
    pub fee: Amount,
    /// Consumed lots for each visited level, in execution order.
    pub fills: Vec<Amount>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DepthCursor {
    /// Index of the first level that still has depth.
    pub level: usize,
    /// Lots taken at that level by previous swaps in this plan.
    pub consumed_lots: Amount,
}

pub(crate) struct BookMatch {
    pub amount_out: Amount,
    pub fee: Amount,
    pub cursor: DepthCursor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum BookError {
    #[error("invalid book lot size, fee, price or depth")]
    InvalidLevel,
    #[error("price levels must be sorted, distinct, and uncrossed")]
    PriceOrder,
    #[error("book trade input must be positive")]
    ZeroInput,
    #[error("no input units remain after the taker fee")]
    BelowFee,
    #[error("the book cannot settle the exact input, leaving {0} input units unmatched")]
    Unfilled(Amount),
    #[error("book output exceeds the amount type")]
    Overflow,
    #[error("book depth exceeds the funded balance on side {0}")]
    UnfundedDepth(usize),
}

impl OrderBook {
    pub fn validate(&self) -> Result<(), BookError> {
        if self.base_lot.is_zero()
            || self.fee_bps >= FEE_DENOMINATOR
            || self
                .bids
                .iter()
                .chain(&self.asks)
                .any(|level| level.price.is_zero() || level.lots.is_zero())
        {
            return Err(BookError::InvalidLevel);
        }
        if self
            .bids
            .windows(2)
            .any(|levels| levels[0].price <= levels[1].price)
            || self
                .asks
                .windows(2)
                .any(|levels| levels[0].price >= levels[1].price)
            || self
                .bids
                .first()
                .zip(self.asks.first())
                .is_some_and(|(bid, ask)| bid.price >= ask.price)
        {
            return Err(BookError::PriceOrder);
        }
        Ok(())
    }

    /// Replay a fully funded taker fill at the supplied levels without altering the snapshot.
    pub fn quote_exact_input(&self, side: BookSide, input: Amount) -> Result<BookFill, BookError> {
        self.validate()?;
        let mut fills = Vec::new();
        let matched =
            self.fill_from(side, DepthCursor::default(), input, |lots| fills.push(lots))?;
        Ok(BookFill {
            amount_out: matched.amount_out,
            fee: matched.fee,
            fills,
        })
    }

    pub(crate) fn validate_depth(&self, [base, quote]: [Amount; 2]) -> Result<(), BookError> {
        self.validate()?;
        let funded = |balance: Amount,
                      levels: &[PriceLevel],
                      per_lot: fn(&OrderBook, &PriceLevel) -> Amount| {
            levels.iter().try_fold(balance, |left, level| {
                left.checked_sub(level.lots.checked_mul(per_lot(self, level))?)
            })
        };
        funded(base, &self.asks, |book, _| book.base_lot).ok_or(BookError::UnfundedDepth(0))?;
        funded(quote, &self.bids, |_, level| level.price).ok_or(BookError::UnfundedDepth(1))?;
        Ok(())
    }

    pub(crate) fn fill_from(
        &self,
        side: BookSide,
        cursor: DepthCursor,
        input: Amount,
        report: impl FnMut(Amount),
    ) -> Result<BookMatch, BookError> {
        if input.is_zero() {
            return Err(BookError::ZeroInput);
        }
        let spendable = self.less_fee(input);
        if spendable.is_zero() {
            return Err(BookError::BelowFee);
        }
        let (remaining, amount_out, cursor) = self.walk(side, cursor, spendable, report)?;
        if !remaining.is_zero() {
            return Err(BookError::Unfilled(remaining));
        }
        Ok(BookMatch {
            amount_out,
            fee: input - spendable,
            cursor,
        })
    }

    /// Size a prefix that consumes complete lots within a gross budget.
    pub(crate) fn affordable(
        &self,
        side: BookSide,
        cursor: DepthCursor,
        max: Amount,
    ) -> Option<Amount> {
        let spendable = self.less_fee(max);
        let (remaining, _, _) = self.walk(side, cursor, spendable, |_| {}).ok()?;
        let used = spendable - remaining;
        if used.is_zero() {
            return None;
        }
        if remaining.is_zero() {
            return Some(max);
        }
        let gross = (U512::from(used) * U512::from(FEE_DENOMINATOR))
            .div_ceil(U512::from(FEE_DENOMINATOR - self.fee_bps));
        Some(Amount::from(gross))
    }

    fn less_fee(&self, input: Amount) -> Amount {
        Amount::from(
            U512::from(input) * U512::from(FEE_DENOMINATOR - self.fee_bps)
                / U512::from(FEE_DENOMINATOR),
        )
    }

    fn walk(
        &self,
        side: BookSide,
        mut cursor: DepthCursor,
        mut remaining: Amount,
        mut report: impl FnMut(Amount),
    ) -> Result<(Amount, Amount, DepthCursor), BookError> {
        let levels = match side {
            BookSide::SellBase => &self.bids,
            BookSide::BuyBase => &self.asks,
        };
        let mut amount_out = Amount::ZERO;
        while let Some(level) = levels.get(cursor.level) {
            let (price_in, price_out) = match side {
                BookSide::SellBase => (self.base_lot, level.price),
                BookSide::BuyBase => (level.price, self.base_lot),
            };
            let lots = (remaining / price_in).min(level.lots - cursor.consumed_lots);
            if lots.is_zero() {
                break;
            }
            remaining -= lots * price_in;
            let made = lots.checked_mul(price_out).ok_or(BookError::Overflow)?;
            amount_out = amount_out.checked_add(made).ok_or(BookError::Overflow)?;
            report(lots);
            cursor.consumed_lots += lots;
            if cursor.consumed_lots == level.lots {
                cursor.level += 1;
                cursor.consumed_lots = Amount::ZERO;
            } else {
                break;
            }
        }
        Ok((remaining, amount_out, cursor))
    }
}

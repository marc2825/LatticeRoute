use ruint::aliases::U384;

use super::{PredictionError, PredictionPlan, PredictionProblem, PredictionStep};
use crate::costs::{Counts, NetValue};
use crate::market::{MarketPool, OrderBookPool};
use crate::orderbook::PriceLevel;
use crate::{Amount, Objective, PoolId, Swap};

#[derive(Clone, Copy)]
enum Direction {
    BuyMerge,
    SplitSell,
}

impl Direction {
    fn levels(self, pool: &OrderBookPool) -> &[PriceLevel] {
        match self {
            Self::BuyMerge => &pool.book.asks,
            Self::SplitSell => &pool.book.bids,
        }
    }

    fn margin(self, lot: U384, total_price: U384) -> Option<U384> {
        match self {
            Self::BuyMerge => lot.checked_sub(total_price),
            Self::SplitSell => total_price.checked_sub(lot),
        }
        .filter(|margin| !margin.is_zero())
    }
}

struct Leg<'a> {
    pool: PoolId,
    book: &'a OrderBookPool,
    levels: &'a [PriceLevel],
    level: usize,
    consumed: Amount,
    cash: Amount,
}

impl PredictionProblem {
    /// Scan the price-level breakpoints of a buy-and-merge or split-and-sell plan.
    pub fn solve_complete_set(&self) -> Result<PredictionPlan, PredictionError> {
        self.validate()?;
        let Objective::Arbitrage { token, capital } = self.objective else {
            return Err(PredictionError::CompleteSetMarket);
        };
        if token != self.condition.collateral
            || self.market.pools.len() != self.condition.outcomes.len()
        {
            return Err(PredictionError::CompleteSetMarket);
        }
        let books = self
            .condition
            .outcomes
            .iter()
            .map(|&outcome| {
                self.market
                    .pools
                    .iter()
                    .enumerate()
                    .find_map(|(index, pool)| match pool {
                        MarketPool::OrderBook(book)
                            if book.tokens == [outcome, token] && book.book.fee_bps == 0 =>
                        {
                            Some((PoolId(index as u32), book))
                        }
                        _ => None,
                    })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or(PredictionError::CompleteSetMarket)?;
        let lot = books[0].1.book.base_lot;
        if books.iter().any(|(_, book)| book.book.base_lot != lot) {
            return Err(PredictionError::CompleteSetMarket);
        }
        if books.len() > self.limits.max_pools || books.len() + 1 > self.limits.max_steps {
            return Ok(PredictionPlan::default());
        }
        let mut best = PredictionPlan::default();
        let mut best_score = NetValue::default();
        for direction in [Direction::BuyMerge, Direction::SplitSell] {
            let gas = match direction {
                Direction::BuyMerge => self.settlement_gas.merge_units,
                Direction::SplitSell => self.settlement_gas.split_units,
            };
            let Ok(cost) = self.charges.calculate_with_gas(
                Counts {
                    routes: 1,
                    pools: books.len(),
                    swaps: books.len(),
                },
                u128::from(gas),
            ) else {
                continue;
            };
            let Ok(available) = self.fee_funding.trading_capital(capital, cost) else {
                continue;
            };
            if let Some(plan) = self.scan(&books, lot, direction, available, cost.total) {
                let score = self.evaluate(&plan)?.net;
                if score > best_score {
                    best = plan;
                    best_score = score;
                }
            }
        }
        Ok(best)
    }

    fn scan(
        &self,
        books: &[(PoolId, &OrderBookPool)],
        lot: Amount,
        direction: Direction,
        available: Amount,
        fixed: Amount,
    ) -> Option<PredictionPlan> {
        let buying = matches!(direction, Direction::BuyMerge);
        let mut max_quantity = self.condition.locked_collateral;
        if !buying {
            let supply_room = Amount::MAX - self.condition.outstanding.iter().copied().max()?;
            let book_room = books
                .iter()
                .map(|(_, book)| Amount::MAX - book.balances[0])
                .min()?;
            max_quantity = (Amount::MAX - max_quantity)
                .min(supply_room)
                .min(book_room)
                .min(available);
        }
        let mut legs = books
            .iter()
            .map(|&(pool, book)| Leg {
                pool,
                book,
                levels: direction.levels(book),
                level: 0,
                consumed: Amount::ZERO,
                cash: Amount::ZERO,
            })
            .collect::<Vec<_>>();
        let max_lots = max_quantity / lot;
        let mut total_lots = Amount::ZERO;
        let mut profit = U384::ZERO;
        let mut cash_left = U384::from(available);
        let wallet_room = U384::from(Amount::MAX - available);
        // Asks rise and bids fall, so the marginal profit cannot improve after a breakpoint.
        'scan: while total_lots < max_lots {
            let mut price = U384::ZERO;
            let mut tranche = max_lots - total_lots;
            for leg in &legs {
                let Some(level) = leg.levels.get(leg.level) else {
                    break 'scan;
                };
                price += U384::from(level.price);
                tranche = tranche.min(level.lots - leg.consumed);
                if buying {
                    let cash_room = Amount::MAX - leg.book.balances[1] - leg.cash;
                    tranche = tranche.min(cash_room / level.price);
                }
            }
            let Some(margin) = direction.margin(U384::from(lot), price) else {
                break;
            };
            tranche = tranche.min(Amount::saturating_from((wallet_room - profit) / margin));
            if buying {
                tranche = tranche.min(Amount::saturating_from(cash_left / price));
                cash_left -= price * U384::from(tranche);
            }
            if tranche.is_zero() {
                break;
            }
            for leg in &mut legs {
                let level = leg.levels[leg.level];
                leg.cash += level.price * tranche;
                leg.consumed += tranche;
                if leg.consumed == level.lots {
                    leg.level += 1;
                    leg.consumed = Amount::ZERO;
                }
            }
            total_lots += tranche;
            profit += margin * U384::from(tranche);
        }
        if profit <= U384::from(fixed) {
            return None;
        }
        let amount = lot * total_lots;
        let mut plan = PredictionPlan::default();
        if !buying {
            plan.steps.push(PredictionStep::Split { amount });
        }
        plan.steps.extend(legs.into_iter().map(|leg| {
            let (token_in, amount_in, min_amount_out) = if buying {
                (self.condition.collateral, leg.cash, amount)
            } else {
                (leg.book.tokens[0], amount, leg.cash)
            };
            PredictionStep::Swap(Swap {
                pool: leg.pool,
                token_in,
                amount_in,
                min_amount_out,
            })
        }));
        if buying {
            plan.steps.push(PredictionStep::Merge { amount });
        }
        Some(plan)
    }
}

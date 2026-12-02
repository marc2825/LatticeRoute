use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::clmm::{ConcentratedState, Tick, TickWindow};
use crate::orderbook::PriceLevel;
use crate::{Amount, PoolId};

use super::{MarketError, MarketPool, MarketState};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SnapshotData")]
pub struct MarketSnapshot {
    revision: String,
    market: MarketState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotData {
    revision: String,
    market: MarketState,
}

impl TryFrom<SnapshotData> for MarketSnapshot {
    type Error = SnapshotError;

    fn try_from(data: SnapshotData) -> Result<Self, Self::Error> {
        Self::new(data.revision, data.market)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketDelta {
    pub base_revision: String,
    pub revision: String,
    pub updates: Vec<PoolUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolUpdate {
    pub pool: PoolId,
    pub change: PoolChange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PoolChange {
    ConstantProduct {
        reserves: [Amount; 2],
    },
    Concentrated {
        state: ConcentratedState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<WindowChange>,
    },
    OrderBook {
        balances: [Amount; 2],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bids: Option<DepthChange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asks: Option<DepthChange>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DepthChange {
    Edit { levels: Vec<PriceLevel> },
    Replace { levels: Vec<PriceLevel> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowChange {
    Replace { window: TickWindow },
    Edit { upsert: Vec<Tick>, remove: Vec<i32> },
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SnapshotError {
    #[error(transparent)]
    Market(#[from] MarketError),
    #[error("market revision must be nonempty and advance when applying an update")]
    Revision,
    #[error("delta base {actual:?} does not match current revision {expected:?}")]
    Stale { actual: String, expected: String },
    #[error("snapshot token and pool identities must be stable across a delta")]
    Topology,
    #[error("pool {0:?} occurs more than once in the delta")]
    DuplicatePool(PoolId),
    #[error("pool {0:?} does not exist in the snapshot")]
    UnknownPool(PoolId),
    #[error("invalid or repeated tick edit at {0}")]
    TickEdit(i32),
    #[error("invalid or repeated book edit at price {0}")]
    BookEdit(Amount),
}

impl MarketSnapshot {
    pub fn new(revision: String, market: MarketState) -> Result<Self, SnapshotError> {
        if revision.is_empty() {
            return Err(SnapshotError::Revision);
        }
        market.validate()?;
        Ok(Self { revision, market })
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn market(&self) -> &MarketState {
        &self.market
    }

    /// Compute changes for stable pool IDs and models between two snapshots.
    pub fn diff(&self, next: &Self) -> Result<MarketDelta, SnapshotError> {
        self.check_next_revision(&next.revision)?;
        if self.market.token_count != next.market.token_count
            || self.market.pools.len() != next.market.pools.len()
        {
            return Err(SnapshotError::Topology);
        }
        let mut updates = Vec::new();
        for (index, (old, new)) in self.market.pools.iter().zip(&next.market.pools).enumerate() {
            if old == new {
                continue;
            }
            updates.push(PoolUpdate {
                pool: PoolId(index as u32),
                change: pool_change(old, new)?,
            });
        }
        Ok(MarketDelta {
            base_revision: self.revision.clone(),
            revision: next.revision.clone(),
            updates,
        })
    }

    /// Stage and validate changed pools before committing the revision.
    pub fn apply(&mut self, delta: &MarketDelta) -> Result<(), SnapshotError> {
        let checked = self.check_delta(delta)?;
        self.install(delta, checked);
        Ok(())
    }

    /// Apply a delta and capture the inverse changes against the new revision.
    pub fn apply_with_undo(&mut self, delta: &MarketDelta) -> Result<MarketDelta, SnapshotError> {
        let checked = self.check_delta(delta)?;
        let mut updates = Vec::with_capacity(checked.len());
        for (index, advanced) in &checked {
            updates.push(PoolUpdate {
                pool: PoolId(*index as u32),
                change: pool_change(advanced, &self.market.pools[*index])?,
            });
        }
        let undo = MarketDelta {
            base_revision: delta.revision.clone(),
            revision: self.revision.clone(),
            updates,
        };
        self.install(delta, checked);
        Ok(undo)
    }

    fn check_delta(&self, delta: &MarketDelta) -> Result<Vec<(usize, MarketPool)>, SnapshotError> {
        if self.revision != delta.base_revision {
            return Err(SnapshotError::Stale {
                actual: delta.base_revision.clone(),
                expected: self.revision.clone(),
            });
        }
        self.check_next_revision(&delta.revision)?;
        let mut seen = HashSet::new();
        let mut checked = Vec::with_capacity(delta.updates.len());
        for update in &delta.updates {
            let index = update.pool.index();
            let mut pool = self
                .market
                .pools
                .get(index)
                .ok_or(SnapshotError::UnknownPool(update.pool))?
                .clone();
            if !seen.insert(update.pool) {
                return Err(SnapshotError::DuplicatePool(update.pool));
            }
            match (&mut pool, &update.change) {
                (MarketPool::ConstantProduct(pool), PoolChange::ConstantProduct { reserves }) => {
                    pool.reserves = *reserves;
                }
                (MarketPool::Concentrated(pool), PoolChange::Concentrated { state, window }) => {
                    pool.state = *state;
                    if let Some(window) = window {
                        apply_window(&mut pool.window, window)?;
                    }
                }
                (
                    MarketPool::OrderBook(pool),
                    PoolChange::OrderBook {
                        balances,
                        bids,
                        asks,
                    },
                ) => {
                    pool.balances = *balances;
                    apply_depth(&mut pool.book.bids, bids, true)?;
                    apply_depth(&mut pool.book.asks, asks, false)?;
                }
                _ => return Err(SnapshotError::Topology),
            }
            pool.validate(self.market.token_count, update.pool)?;
            checked.push((index, pool));
        }
        Ok(checked)
    }

    fn install(&mut self, delta: &MarketDelta, checked: Vec<(usize, MarketPool)>) {
        for (index, pool) in checked {
            self.market.pools[index] = pool;
        }
        self.revision.clone_from(&delta.revision);
    }

    fn check_next_revision(&self, revision: &str) -> Result<(), SnapshotError> {
        if revision.is_empty() || revision == self.revision {
            return Err(SnapshotError::Revision);
        }
        Ok(())
    }
}

fn pool_change(old: &MarketPool, new: &MarketPool) -> Result<PoolChange, SnapshotError> {
    match (old, new) {
        (MarketPool::ConstantProduct(a), MarketPool::ConstantProduct(b))
            if a.tokens == b.tokens && a.fee_bps == b.fee_bps =>
        {
            Ok(PoolChange::ConstantProduct {
                reserves: b.reserves,
            })
        }
        (MarketPool::Concentrated(a), MarketPool::Concentrated(b))
            if a.tokens == b.tokens
                && a.fee_ppm == b.fee_ppm
                && a.tick_spacing == b.tick_spacing =>
        {
            Ok(PoolChange::Concentrated {
                state: b.state,
                window: window_diff(&a.window, &b.window),
            })
        }
        (MarketPool::OrderBook(a), MarketPool::OrderBook(b))
            if a.tokens == b.tokens
                && a.book.base_lot == b.book.base_lot
                && a.book.fee_bps == b.book.fee_bps =>
        {
            Ok(PoolChange::OrderBook {
                balances: b.balances,
                bids: depth_diff(&a.book.bids, &b.book.bids),
                asks: depth_diff(&a.book.asks, &b.book.asks),
            })
        }
        _ => Err(SnapshotError::Topology),
    }
}

fn depth_diff(old: &[PriceLevel], new: &[PriceLevel]) -> Option<DepthChange> {
    if old == new {
        return None;
    }
    let mut previous: BTreeMap<_, _> = old.iter().map(|level| (level.price, level.lots)).collect();
    let mut changes: Vec<_> = new
        .iter()
        .filter(|level| previous.remove(&level.price) != Some(level.lots))
        .copied()
        .collect();
    changes.extend(previous.into_keys().map(|price| PriceLevel {
        price,
        lots: Amount::ZERO,
    }));
    if changes.len() > new.len() {
        Some(DepthChange::Replace {
            levels: new.to_vec(),
        })
    } else {
        Some(DepthChange::Edit { levels: changes })
    }
}

fn apply_depth(
    levels: &mut Vec<PriceLevel>,
    change: &Option<DepthChange>,
    descending: bool,
) -> Result<(), SnapshotError> {
    match change {
        None => Ok(()),
        Some(DepthChange::Edit { levels: edits }) => edit_depth(levels, edits, descending),
        Some(DepthChange::Replace { levels: next }) => {
            levels.clone_from(next);
            Ok(())
        }
    }
}

fn edit_depth(
    levels: &mut Vec<PriceLevel>,
    changes: &[PriceLevel],
    descending: bool,
) -> Result<(), SnapshotError> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut depth: BTreeMap<_, _> = levels.iter().map(|level| (level.price, *level)).collect();
    let mut seen = HashSet::new();
    for edit in changes {
        if !seen.insert(edit.price) {
            return Err(SnapshotError::BookEdit(edit.price));
        }
        if edit.lots.is_zero() {
            depth
                .remove(&edit.price)
                .ok_or(SnapshotError::BookEdit(edit.price))?;
        } else {
            depth.insert(edit.price, *edit);
        }
    }
    levels.clear();
    if descending {
        levels.extend(depth.into_values().rev());
    } else {
        levels.extend(depth.into_values());
    }
    Ok(())
}

fn window_diff(old: &TickWindow, new: &TickWindow) -> Option<WindowChange> {
    if old == new {
        return None;
    }
    if old.first_word != new.first_word || old.last_word != new.last_word {
        return Some(WindowChange::Replace {
            window: new.clone(),
        });
    }
    let upsert = new
        .ticks
        .iter()
        .filter(|tick| {
            old.ticks
                .binary_search_by_key(&tick.index, |previous| previous.index)
                .map_or(true, |index| {
                    old.ticks[index].liquidity_net != tick.liquidity_net
                })
        })
        .copied()
        .collect();
    let remove = old
        .ticks
        .iter()
        .filter(|tick| {
            new.ticks
                .binary_search_by_key(&tick.index, |next| next.index)
                .is_err()
        })
        .map(|tick| tick.index)
        .collect();
    Some(WindowChange::Edit { upsert, remove })
}

fn apply_window(window: &mut TickWindow, change: &WindowChange) -> Result<(), SnapshotError> {
    match change {
        WindowChange::Replace { window: next } => window.clone_from(next),
        WindowChange::Edit { upsert, remove } => {
            let mut ticks: BTreeMap<_, _> = window
                .ticks
                .iter()
                .map(|tick| (tick.index, *tick))
                .collect();
            let mut seen = HashSet::new();
            for index in remove {
                if ticks.remove(index).is_none() {
                    return Err(SnapshotError::TickEdit(*index));
                }
                seen.insert(*index);
            }
            for tick in upsert {
                if !seen.insert(tick.index) {
                    return Err(SnapshotError::TickEdit(tick.index));
                }
                ticks.insert(tick.index, *tick);
            }
            window.ticks = ticks.into_values().collect();
        }
    }
    Ok(())
}

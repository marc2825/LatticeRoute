use std::collections::BTreeMap;

use alloy_primitives::Address;
use latticeroute::{Amount, Market, TokenId, baseline::RouteVizBaseline};
use routeviz_core::algo::{Leg, Outcome};
use routeviz_core::pool::Pool;
use routeviz_core::token::{Token, TokenKind};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Dataset {
    pub n_tokens: usize,
    pub instances: Vec<Instance>,
}

#[derive(Deserialize)]
pub struct Instance {
    pub seed: u64,
    pub graph: RawGraph,
    #[serde(default)]
    pub queries: Vec<Query>,
    #[serde(default)]
    pub scans: Vec<Scan>,
}

#[derive(Deserialize)]
pub struct RawGraph {
    pub tokens: Vec<RawToken>,
    pools: Vec<RawPool>,
}

#[derive(Deserialize)]
pub struct RawToken {
    address: Address,
    symbol: String,
    pub decimals: u8,
    pub price: f64,
}

#[derive(Deserialize)]
struct RawPool {
    address: Address,
    a: Address,
    b: Address,
    ra: Amount,
    rb: Amount,
    fee_bps: u16,
}

impl RawGraph {
    pub fn into_baseline(self) -> Result<RouteVizBaseline, latticeroute::baseline::BaselineError> {
        let tokens = self
            .tokens
            .into_iter()
            .map(|t| Token {
                address: t.address,
                symbol: t.symbol,
                decimals: t.decimals,
                true_price_usd: t.price,
                kind: TokenKind::Spoke,
            })
            .collect();
        let pools = self
            .pools
            .into_iter()
            .map(|p| Pool {
                address: p.address,
                token_a: p.a,
                token_b: p.b,
                reserve_a: p.ra,
                reserve_b: p.rb,
                fee_bps: p.fee_bps,
                venue: String::new(),
            })
            .collect();
        RouteVizBaseline::from_routeviz(tokens, pools)
    }
}

#[derive(Deserialize)]
pub struct Query {
    pub src: Address,
    pub dst: Address,
    pub amount_in: Amount,
    pub frac_pm: u16,
    pub results: BTreeMap<String, RawResult>,
}

#[derive(Deserialize)]
pub struct Scan {
    pub entry: Address,
    #[serde(flatten)]
    pub result: RawResult,
}

/// Capital fixed from the snapshot before looking at a scan's outcome.
pub fn scan_capital(market: &Market, token: TokenId) -> Amount {
    market
        .pools
        .iter()
        .filter_map(|pool| {
            pool.tokens
                .iter()
                .position(|&candidate| candidate == token)
                .map(|side| pool.reserves[side])
        })
        .max()
        .unwrap_or(Amount::ZERO)
}

#[derive(Deserialize)]
pub struct RawResult {
    pub time_us: f64,
    #[serde(flatten)]
    pub outcome: RawOutcome,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RawOutcome {
    #[serde(alias = "found", alias = "split")]
    Route {
        amount_in: Amount,
        amount_out: Amount,
        legs: Vec<RawLeg>,
    },
    Cycle {
        amount_in: Amount,
        amount_out: Amount,
        cycle: Vec<Address>,
        pools: Vec<Address>,
    },
    None,
}

#[derive(Deserialize)]
pub struct RawLeg {
    path: Vec<Address>,
    pools: Vec<Address>,
    amount_in: Amount,
    amount_out: Amount,
}

impl From<RawOutcome> for Outcome {
    fn from(outcome: RawOutcome) -> Self {
        match outcome {
            RawOutcome::Route {
                amount_in,
                amount_out,
                legs,
            } => Self::FoundSplit {
                legs: legs
                    .into_iter()
                    .map(|leg| Leg {
                        path: leg.path,
                        pools_used: leg.pools,
                        amount_in: leg.amount_in,
                        amount_out: leg.amount_out,
                    })
                    .collect(),
                amount_in,
                amount_out,
                gas_cost: Amount::ZERO,
            },
            RawOutcome::Cycle {
                amount_in,
                amount_out,
                cycle,
                pools,
            } => Self::NegativeCycle {
                cycle,
                pools_used: pools,
                product_of_rates: 0.0,
                amount_in,
                cycle_output: amount_out,
                gas_cost: Amount::ZERO,
            },
            RawOutcome::None => Self::NoPath,
        }
    }
}

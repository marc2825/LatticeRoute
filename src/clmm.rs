//! Integer exact-input swaps through concentrated liquidity.
//!
//! The state and price equations follow the Uniswap v3 paper. See PROVENANCE.md.

use ruint::aliases::{U128, U512};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{Amount, TokenId};

const MIN_TICK: i32 = -887_272;
const MAX_TICK: i32 = 887_272;
const MIN_SQRT_PRICE: Amount = Amount::from_limbs([0x1_0002_76a3, 0, 0, 0]);
const MAX_SQRT_PRICE: Amount =
    Amount::from_limbs([0x5d95_1d52_6398_8d26, 0xefd1_fc6a_5064_8849, 0xfffd_8963, 0]);
const Q96: Amount = Amount::from_limbs([0, 1 << 32, 0, 0]);
const FEE_DENOMINATOR: u32 = 1_000_000;
const WORD_SIZE: i32 = 256;

// Round 2^128 * sqrt((10000 / 10001)^(2^i)) to the nearest integer.
const PRICE_FACTORS: [u128; 20] = [
    0xfffc_b933_bd6f_ad37_aa2d_162d_1a59_4001,
    0xfff9_7272_373d_4132_59a4_6990_580e_213a,
    0xfff2_e50f_5f65_6932_ef12_357c_f3c7_fdcc,
    0xffe5_caca_7e10_e4e6_1c36_24ea_a094_1cd0,
    0xffcb_9843_d60f_6159_c9db_5883_5c92_6644,
    0xff97_3b41_fa98_c081_472e_6896_dfb2_54c0,
    0xff2e_a164_66c9_6a38_43ec_78b3_26b5_2861,
    0xfe5d_ee04_6a99_a2a8_11c4_61f1_969c_3053,
    0xfcbe_86c7_900a_88ae_dcff_c83b_479a_a3a4,
    0xf987_a725_3ac4_1317_6f2b_074c_f781_5e54,
    0xf339_2b08_22b7_0005_940c_7a39_8e4b_70f3,
    0xe715_9475_a2c2_9b74_43b2_9c7f_a6e8_89d9,
    0xd097_f3bd_fd20_22b8_845a_d8f7_92aa_5825,
    0xa9f7_4646_2d87_0fdf_8a65_dc1f_90e0_61e5,
    0x70d8_69a1_56d2_a1b8_90bb_3df6_2baf_32f7,
    0x31be_135f_97d0_8fd9_8123_1505_542f_cfa6,
    0x09aa_508b_5b7a_84e1_c677_de54_f3e9_9bc9,
    0x005d_6af8_dedb_8119_6699_c329_225e_e604,
    0x0000_2216_e584_f5fa_1ea9_2604_1bed_fe98,
    0x0000_0000_048a_1703_91f7_dc42_444e_8fa2,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tick {
    pub index: i32,
    /// Signed change when crossing from a lower to a higher price.
    #[serde(with = "decimal_i128")]
    pub liquidity_net: i128,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TickWindow {
    /// Inclusive bounds in compressed 256-bit words, including empty words.
    pub first_word: i16,
    pub last_word: i16,
    /// Every initialized tick in the window, sorted by tick index.
    pub ticks: Vec<Tick>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConcentratedState {
    pub sqrt_price_x96: Amount,
    pub tick: i32,
    pub liquidity: U128,
    /// Actual token balances available for settlement.
    pub balances: [Amount; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConcentratedPool {
    pub tokens: [TokenId; 2],
    pub fee_ppm: u32,
    pub tick_spacing: u16,
    pub state: ConcentratedState,
    pub window: TickWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Quote {
    pub amount_out: Amount,
    /// Total fee debited in units of the input token, including per-step rounding.
    pub fee: Amount,
    pub state: ConcentratedState,
    pub initialized_ticks_crossed: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum ConcentratedError {
    #[error("invalid concentrated pool token pair, tick spacing or fee")]
    Metadata,
    #[error("token {0:?} is absent from the concentrated pool")]
    Token(TokenId),
    #[error("sqrt price and tick are inconsistent or outside the supported range")]
    Price,
    #[error("invalid tick window or its current tick is uncovered")]
    Window,
    #[error("invalid or out-of-order initialized tick {0}")]
    Tick(i32),
    #[error("liquidity underflows or overflows across tick {0}")]
    Liquidity(i32),
    #[error("exact-input swap requires uncaptured tick word {0}")]
    MissingWord(i32),
    #[error("price reaches the limit before settling the exact input")]
    PriceLimit,
    #[error("concentrated swap input must be positive and fit in a signed 256-bit integer")]
    Input,
    #[error("concentrated swap arithmetic or balances exceed their amount type")]
    Overflow,
    #[error("the concentrated pool holds {available} output units but the quote requires {output}")]
    OutputBalance { available: Amount, output: Amount },
}

impl ConcentratedPool {
    pub fn validate(&self) -> Result<(), ConcentratedError> {
        if self.tokens[0] == self.tokens[1]
            || self.tick_spacing == 0
            || self.fee_ppm >= FEE_DENOMINATOR
        {
            return Err(ConcentratedError::Metadata);
        }
        let spacing = i32::from(self.tick_spacing);
        let first = i32::from(self.window.first_word);
        let last = i32::from(self.window.last_word);
        if first > last || first < word_for(MIN_TICK, spacing) || last > word_for(MAX_TICK, spacing)
        {
            return Err(ConcentratedError::Window);
        }
        let at = self.state.tick;
        let price = self.state.sqrt_price_x96;
        if !(MIN_TICK..MAX_TICK).contains(&at)
            || !(MIN_SQRT_PRICE..MAX_SQRT_PRICE).contains(&price)
            || price < price_at(at)
            || price > price_at(at + 1)
        {
            return Err(ConcentratedError::Price);
        }
        let compressed = at.div_euclid(spacing);
        let covered = (first..=last).contains(&compressed.div_euclid(WORD_SIZE));
        // A downward swap can arrive exactly at the first word boundary.
        let lower_edge = first * WORD_SIZE * spacing;
        let at_lower_edge = at + 1 == lower_edge && price == price_at(at + 1);
        if !(covered || at_lower_edge) {
            return Err(ConcentratedError::Window);
        }
        let mut previous = MIN_TICK - 1;
        for tick in &self.window.ticks {
            let index = tick.index;
            if index <= previous
                || index > MAX_TICK
                || index % spacing != 0
                || !(first..=last).contains(&word_for(index, spacing))
            {
                return Err(ConcentratedError::Tick(index));
            }
            previous = index;
        }
        let split = self.window.ticks.partition_point(|tick| tick.index <= at);
        let (below, above) = self.window.ticks.split_at(split);
        let mut liquidity = self.state.liquidity;
        for tick in above {
            liquidity = cross(liquidity, *tick, false)?;
        }
        liquidity = self.state.liquidity;
        for tick in below.iter().rev() {
            liquidity = cross(liquidity, *tick, true)?;
        }
        Ok(())
    }

    /// Return the settlement of the entire input, or an error if coverage or liquidity is insufficient.
    pub fn quote_exact_input(
        &self,
        token_in: TokenId,
        amount: Amount,
    ) -> Result<Quote, ConcentratedError> {
        self.validate()?;
        let side = self
            .tokens
            .iter()
            .position(|&token| token == token_in)
            .ok_or(ConcentratedError::Token(token_in))?;
        self.quote_from(self.state, side, amount)
    }

    pub(crate) fn quote_from(
        &self,
        mut state: ConcentratedState,
        side: usize,
        amount: Amount,
    ) -> Result<Quote, ConcentratedError> {
        if amount.is_zero() || amount.bit(255) {
            return Err(ConcentratedError::Input);
        }
        let down = side == 0;
        let mut remaining = amount;
        let mut output = Amount::ZERO;
        let mut fee = Amount::ZERO;
        let mut crossed = 0;
        let available = state.balances[1 - side];
        state.balances[side] = state.balances[side]
            .checked_add(amount)
            .ok_or(ConcentratedError::Overflow)?;
        let limit = if down {
            MIN_SQRT_PRICE + Amount::from(1)
        } else {
            MAX_SQRT_PRICE - Amount::from(1)
        };
        while !remaining.is_zero() {
            let start = state.sqrt_price_x96;
            if (down && start <= limit) || (!down && start >= limit) {
                return Err(ConcentratedError::PriceLimit);
            }
            let (index, initialized) = self.next_tick(state.tick, down)?;
            let edge = price_at(index);
            let target = if down {
                edge.max(limit)
            } else {
                edge.min(limit)
            };
            let step = price_step(
                start,
                target,
                state.liquidity,
                down,
                remaining,
                self.fee_ppm,
            )?;
            remaining = remaining
                .checked_sub(step.input)
                .and_then(|left| left.checked_sub(step.fee))
                .ok_or(ConcentratedError::Overflow)?;
            output = output
                .checked_add(step.output)
                .ok_or(ConcentratedError::Overflow)?;
            if output > available {
                return Err(ConcentratedError::OutputBalance { available, output });
            }
            fee += step.fee;
            state.sqrt_price_x96 = step.price;
            if step.price == edge {
                if let Some(tick) = initialized {
                    state.liquidity = cross(state.liquidity, tick, down)?;
                    crossed += 1;
                }
                state.tick = index - i32::from(down);
            } else if step.price != start {
                let (lo, hi) = if down {
                    (index, state.tick + 1)
                } else {
                    (state.tick, index)
                };
                state.tick = tick_between(step.price, lo, hi);
            }
        }
        state.balances[1 - side] -= output;
        Ok(Quote {
            amount_out: output,
            fee,
            state,
            initialized_ticks_crossed: crossed,
        })
    }

    fn next_tick(
        &self,
        current: i32,
        down: bool,
    ) -> Result<(i32, Option<Tick>), ConcentratedError> {
        let spacing = i32::from(self.tick_spacing);
        let probe = current.div_euclid(spacing) + i32::from(!down);
        let word = probe.div_euclid(WORD_SIZE);
        if !(i32::from(self.window.first_word)..=i32::from(self.window.last_word)).contains(&word) {
            return Err(ConcentratedError::MissingWord(word));
        }
        let ticks = &self.window.ticks;
        let upper = ticks.partition_point(|tick| tick.index <= current);
        let initialized = if down {
            upper.checked_sub(1).and_then(|index| ticks.get(index))
        } else {
            ticks.get(upper)
        }
        .filter(|tick| word_for(tick.index, spacing) == word);
        if let Some(tick) = initialized {
            Ok((tick.index, Some(*tick)))
        } else {
            // Each word edge is a separate rounding step, even without an initialized tick.
            let boundary = word * WORD_SIZE + if down { 0 } else { WORD_SIZE - 1 };
            Ok(((boundary * spacing).clamp(MIN_TICK, MAX_TICK), None))
        }
    }
}

fn word_for(tick: i32, spacing: i32) -> i32 {
    tick.div_euclid(spacing).div_euclid(WORD_SIZE)
}

fn cross(liquidity: U128, tick: Tick, down: bool) -> Result<U128, ConcentratedError> {
    let magnitude = U128::from(tick.liquidity_net.unsigned_abs());
    let next = if (tick.liquidity_net < 0) ^ down {
        liquidity.checked_sub(magnitude)
    } else {
        liquidity.checked_add(magnitude)
    };
    next.ok_or(ConcentratedError::Liquidity(tick.index))
}

/// Encoded Q64.96 square-root price at a supported tick.
pub fn sqrt_price_at_tick(tick: i32) -> Result<Amount, ConcentratedError> {
    if !(MIN_TICK..=MAX_TICK).contains(&tick) {
        return Err(ConcentratedError::Price);
    }
    Ok(price_at(tick))
}

fn price_at(tick: i32) -> Amount {
    let mut bits = tick.unsigned_abs();
    let mut ratio = Amount::from_limbs([0, 0, 1, 0]);
    while bits != 0 {
        ratio = (ratio * Amount::from(PRICE_FACTORS[bits.trailing_zeros() as usize])) >> 128;
        bits &= bits - 1;
    }
    if tick > 0 {
        ratio = Amount::MAX / ratio;
    }
    ratio.div_ceil(Amount::from(1u64 << 32))
}

fn tick_between(price: Amount, mut low: i32, mut high: i32) -> i32 {
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if price_at(middle) <= price {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

struct Step {
    price: Amount,
    input: Amount,
    output: Amount,
    fee: Amount,
}

fn price_step(
    start: Amount,
    target: Amount,
    liquidity: U128,
    down: bool,
    budget: Amount,
    fee: u32,
) -> Result<Step, ConcentratedError> {
    let net_rate = U512::from(FEE_DENOMINATOR - fee);
    let available = Amount::from(U512::from(budget) * net_rate / U512::from(FEE_DENOMINATOR));
    let required = amount_delta(start, target, liquidity, down, true);
    let price = if available >= required {
        target
    } else {
        next_price(start, liquidity, available, down)?
    };
    let input = if price == target {
        required
    } else {
        amount_delta(start, price, liquidity, down, true)
    };
    let output = amount_delta(start, price, liquidity, !down, false);
    let fee = if price == target {
        Amount::from((U512::from(input) * U512::from(fee)).div_ceil(net_rate))
    } else {
        budget
            .checked_sub(input)
            .ok_or(ConcentratedError::Overflow)?
    };
    Ok(Step {
        price,
        input,
        output,
        fee,
    })
}

fn amount_delta(a: Amount, b: Amount, liquidity: U128, token_zero: bool, ceil: bool) -> Amount {
    let lower = U512::from(a.min(b));
    let upper = U512::from(a.max(b));
    let q = U512::from(Q96);
    let product = U512::from(liquidity) * (upper - lower);
    let (numerator, divisor) = if token_zero {
        (product * q, lower * upper)
    } else {
        (product, q)
    };
    Amount::from(if ceil {
        numerator.div_ceil(divisor)
    } else {
        numerator / divisor
    })
}

fn next_price(
    start: Amount,
    liquidity: U128,
    input: Amount,
    down: bool,
) -> Result<Amount, ConcentratedError> {
    if down {
        let scaled_liquidity = Amount::from(liquidity) << 96;
        if let Some(divisor) = input
            .checked_mul(start)
            .and_then(|p| p.checked_add(scaled_liquidity))
        {
            let numerator = U512::from(scaled_liquidity) * U512::from(start);
            Ok(Amount::from(numerator.div_ceil(U512::from(divisor))))
        } else {
            // The deployed arithmetic uses the reciprocal form when the 256-bit divisor overflows.
            let divisor = (scaled_liquidity / start)
                .checked_add(input)
                .ok_or(ConcentratedError::Overflow)?;
            Ok(scaled_liquidity.div_ceil(divisor))
        }
    } else {
        let change = (U512::from(input) * U512::from(Q96)) / U512::from(liquidity);
        let price = U512::from(start) + change;
        if price > U512::from(Amount::MAX) {
            return Err(ConcentratedError::Overflow);
        }
        Ok(Amount::from(price))
    }
}

mod decimal_i128 {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &i128, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i128, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

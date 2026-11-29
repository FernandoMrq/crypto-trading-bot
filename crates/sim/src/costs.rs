//! Execution costs: configuration, gas, and PancakeSwap V2 constant-product pricing.

use bot_core::{Amount, AmountError};
use serde::Deserialize;

const BPS: u128 = 10_000;
/// PancakeSwap V2 keeps 0.25% of the input: 9975 / 10000 reaches the curve.
const FEE_NUM: u128 = 9_975;

/// Parsed from `config/sim.toml`; every field is required.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimConfig {
    /// An intent decided at block N executes at N + `latency_blocks` (at least 1).
    pub latency_blocks: u64,
    /// Block-time estimate, used only when no delivered event shows the block.
    pub block_ms: i64,
    /// A block counts as passed by time alone `settle_grace_ms` after its estimated time.
    pub settle_grace_ms: i64,
    pub gas_price_wei: u64,
    pub gas_units: GasUnits,
    /// Tax per side when no snapshot measured it.
    pub unknown_tax_bps: u32,
    /// Snapshot `method` whose taxes and sellability are measured, not guessed.
    pub tax_method: String,
    /// Quote reserve below which a sell settles at zero (liquidity removed).
    pub liquidity_floor_quote: u64,
    /// Blocks after a sell's execution block in which other traders' sells still count
    /// as sellability evidence.
    pub sell_evidence_window_blocks: u64,
    pub min_sell_evidence: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GasUnits {
    pub buy: u64,
    pub sell: u64,
    pub approve: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GasOp {
    Buy,
    Sell,
    Approve,
}

impl SimConfig {
    pub fn from_toml(text: &str) -> Result<SimConfig, String> {
        let c: SimConfig = toml::from_str(text).map_err(|e| e.to_string())?;
        if c.latency_blocks == 0 {
            return Err(
                "latency_blocks must be at least 1: no execution in the decision block".into(),
            );
        }
        if c.block_ms <= 0 || c.settle_grace_ms < 0 {
            return Err("block_ms must be positive and settle_grace_ms not negative".into());
        }
        if u128::from(c.unknown_tax_bps) > BPS {
            return Err("unknown_tax_bps must be at most 10000".into());
        }
        if c.min_sell_evidence == 0 {
            return Err("min_sell_evidence must be at least 1".into());
        }
        Ok(c)
    }

    // shortcut: constant gas price, upgrade when collected block gas prices show it matters.
    pub fn gas_wei(&self, op: GasOp) -> Amount {
        let units = match op {
            GasOp::Buy => self.gas_units.buy,
            GasOp::Sell => self.gas_units.sell,
            GasOp::Approve => self.gas_units.approve,
        };
        Amount(u128::from(units) * u128::from(self.gas_price_wei))
    }
}

/// Output of a PancakeSwap V2 swap, as `getAmountOut`:
/// `in * 9975 * reserve_out / (reserve_in * 10000 + in * 9975)`, rounded down.
pub fn amount_out(
    amount_in: Amount,
    reserve_in: Amount,
    reserve_out: Amount,
) -> Result<Amount, AmountError> {
    let in_with_fee = amount_in
        .0
        .checked_mul(FEE_NUM)
        .ok_or(AmountError::Overflow)?;
    let den = reserve_in
        .0
        .checked_mul(BPS)
        .and_then(|r| r.checked_add(in_with_fee))
        .ok_or(AmountError::Overflow)?;
    if den == 0 {
        return Ok(Amount::ZERO);
    }
    Amount(in_with_fee).mul_div(reserve_out.0, den)
}

/// `amount` minus a `bps` tax, rounded down (against the bot).
pub fn after_tax(amount: Amount, bps: u32) -> Result<Amount, AmountError> {
    amount.mul_div(BPS.saturating_sub(u128::from(bps)), BPS)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn amount_out_matches_naive_math_and_rejects_overflow() {
        let naive = |i: u128, ri: u128, ro: u128| i * 9975 * ro / (ri * 10000 + i * 9975);
        for (i, ri, ro) in [
            (10_000, 1_000_000, 5_000_000),
            (1, 1, 1),
            (0, 5, 5),
            (999, 0, 7),
        ] {
            assert_eq!(
                amount_out(Amount(i), Amount(ri), Amount(ro)).unwrap(),
                Amount(naive(i, ri, ro))
            );
        }
        assert!(amount_out(Amount(u128::MAX), Amount(1), Amount(1)).is_err());
        assert_eq!(after_tax(Amount(1_000), 1_000).unwrap(), Amount(900));
        assert_eq!(after_tax(Amount(999), 10_000).unwrap(), Amount::ZERO);
    }

    #[test]
    fn config_file_parses_and_rejects_zero_latency() {
        let text = include_str!("../../../config/sim.toml");
        let c = SimConfig::from_toml(text).unwrap();

        assert_eq!(c.latency_blocks, 4);
        assert_eq!(
            c.gas_wei(GasOp::Approve),
            Amount(u128::from(c.gas_units.approve) * u128::from(c.gas_price_wei))
        );
        let zero = text.replace("latency_blocks = 4", "latency_blocks = 0");
        assert!(
            SimConfig::from_toml(&zero)
                .unwrap_err()
                .contains("latency_blocks")
        );
        assert!(SimConfig::from_toml(&format!("{text}\nextra = 1")).is_err());
    }
}

//! PancakeSwap V2 constant-product pricing, shared by the simulator and strategies.

use crate::{Amount, AmountError};

const BPS: u128 = 10_000;
/// PancakeSwap V2 keeps 0.25% of the input: 9975 / 10000 reaches the curve.
const FEE_NUM: u128 = 9_975;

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

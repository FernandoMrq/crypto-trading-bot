//! Lossless on-chain token amounts.
//!
//! Raw token amounts are unsigned 256-bit integers on chain. They never pass
//! through `f64`. `Amount` holds a `u128` and decodes 32-byte words strictly:
//! values above `u128::MAX` are rejected instead of wrapped. Products use a
//! 256-bit intermediate so `x * y / z` never overflows silently.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmountError {
    Overflow,
    InvalidDecimal(String),
}

impl fmt::Display for AmountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AmountError::Overflow => write!(f, "amount overflow"),
            AmountError::InvalidDecimal(s) => write!(f, "invalid decimal amount: {s}"),
        }
    }
}

impl std::error::Error for AmountError {}

/// A raw token amount in the token's smallest unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Amount(pub u128);

impl Amount {
    pub const ZERO: Amount = Amount(0);

    /// Decode a 32-byte big-endian word; rejects values above `u128::MAX`.
    pub fn from_be_bytes32(word: &[u8; 32]) -> Result<Self, AmountError> {
        if word[..16].iter().any(|b| *b != 0) {
            return Err(AmountError::Overflow);
        }
        let mut low = [0u8; 16];
        low.copy_from_slice(&word[16..]);
        Ok(Amount(u128::from_be_bytes(low)))
    }

    pub fn to_be_bytes32(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[16..].copy_from_slice(&self.0.to_be_bytes());
        out
    }

    pub fn checked_add(self, other: Amount) -> Result<Amount, AmountError> {
        self.0
            .checked_add(other.0)
            .map(Amount)
            .ok_or(AmountError::Overflow)
    }

    pub fn checked_sub(self, other: Amount) -> Option<Amount> {
        self.0.checked_sub(other.0).map(Amount)
    }

    /// `self * num / den` with a 256-bit intermediate, rounding down.
    pub fn mul_div(self, num: u128, den: u128) -> Result<Amount, AmountError> {
        if den == 0 {
            return Err(AmountError::Overflow);
        }
        let (hi, lo) = mul_u128(self.0, num);
        div_u256_by_u128(hi, lo, den).map(Amount)
    }

    /// Parse a decimal string such as `"1.5"` into raw units with `decimals` places.
    pub fn from_decimal_str(s: &str, decimals: u8) -> Result<Amount, AmountError> {
        let bad = || AmountError::InvalidDecimal(s.to_owned());
        let (int, frac) = match s.split_once('.') {
            Some((i, f)) => (i, f),
            None => (s, ""),
        };
        if int.is_empty() && frac.is_empty() {
            return Err(bad());
        }
        if !int.chars().all(|c| c.is_ascii_digit()) || !frac.chars().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        if frac.len() > decimals as usize {
            return Err(bad());
        }
        let scale = 10u128
            .checked_pow(decimals as u32)
            .ok_or(AmountError::Overflow)?;
        let int_v: u128 = if int.is_empty() {
            0
        } else {
            int.parse().map_err(|_| AmountError::Overflow)?
        };
        let frac_v: u128 = if frac.is_empty() {
            0
        } else {
            let padded = format!("{frac:0<width$}", width = decimals as usize);
            padded.parse().map_err(|_| AmountError::Overflow)?
        };
        int_v
            .checked_mul(scale)
            .and_then(|v| v.checked_add(frac_v))
            .map(Amount)
            .ok_or(AmountError::Overflow)
    }

    /// Lossy conversion for reports only; never feed the result back into trading math.
    pub fn to_f64_lossy(self, decimals: u8) -> f64 {
        self.0 as f64 / 10f64.powi(decimals as i32)
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Full 128x128 -> 256-bit product as (high, low).
fn mul_u128(a: u128, b: u128) -> (u128, u128) {
    let mask = u64::MAX as u128;
    let (a_hi, a_lo) = (a >> 64, a & mask);
    let (b_hi, b_lo) = (b >> 64, b & mask);
    let ll = a_lo * b_lo;
    let lh = a_lo * b_hi;
    let hl = a_hi * b_lo;
    let hh = a_hi * b_hi;
    let mid = (ll >> 64) + (lh & mask) + (hl & mask);
    let lo = (ll & mask) | ((mid & mask) << 64);
    let hi = hh + (lh >> 64) + (hl >> 64) + (mid >> 64);
    (hi, lo)
}

/// (hi:lo) / d, failing when the quotient does not fit in u128.
fn div_u256_by_u128(hi: u128, lo: u128, d: u128) -> Result<u128, AmountError> {
    if hi >= d {
        return Err(AmountError::Overflow);
    }
    // Restoring long division, one bit at a time; fine for the call rates here.
    let mut rem = hi;
    let mut q: u128 = 0;
    for i in (0..128).rev() {
        let carry = rem >> 127;
        rem = (rem << 1) | ((lo >> i) & 1);
        q <<= 1;
        if carry == 1 || rem >= d {
            rem = rem.wrapping_sub(d);
            q |= 1;
        }
    }
    Ok(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes32_round_trip_and_overflow() {
        let a = Amount(123_456_789_000_000_000_000);
        assert_eq!(Amount::from_be_bytes32(&a.to_be_bytes32()), Ok(a));
        let mut big = [0u8; 32];
        big[0] = 1;
        assert_eq!(Amount::from_be_bytes32(&big), Err(AmountError::Overflow));
    }

    #[test]
    fn mul_div_uses_wide_intermediate() {
        let a = Amount(u128::MAX / 2);
        assert_eq!(a.mul_div(4, 4), Ok(a));
        assert_eq!(Amount(10).mul_div(9975, 10000), Ok(Amount(9)));
        assert_eq!(Amount(u128::MAX).mul_div(2, 1), Err(AmountError::Overflow));
        assert_eq!(Amount(1).mul_div(1, 0), Err(AmountError::Overflow));
    }

    #[test]
    fn mul_div_matches_naive_for_small_values() {
        for a in [0u128, 1, 7, 1_000_003, u64::MAX as u128] {
            for n in [1u128, 3, 9975, u64::MAX as u128] {
                for d in [1u128, 7, 10000, u64::MAX as u128] {
                    let naive = a * n / d;
                    assert_eq!(Amount(a).mul_div(n, d), Ok(Amount(naive)));
                }
            }
        }
    }

    #[test]
    fn parses_decimal_strings() {
        assert_eq!(
            Amount::from_decimal_str("1.5", 18),
            Ok(Amount(1_500_000_000_000_000_000))
        );
        assert_eq!(
            Amount::from_decimal_str("0.01", 18),
            Ok(Amount(10u128.pow(16)))
        );
        assert_eq!(Amount::from_decimal_str("42", 0), Ok(Amount(42)));
        assert!(Amount::from_decimal_str("1.234", 2).is_err());
        assert!(Amount::from_decimal_str("-1", 18).is_err());
        assert!(Amount::from_decimal_str("1,5", 18).is_err());
        assert!(Amount::from_decimal_str("", 18).is_err());
        assert!(Amount::from_decimal_str("NaN", 18).is_err());
    }
}

//! The slow Bitcoin trend rule, the same as `btc_trend` in `research/confirm.py`.

/// The return horizons of the vote, in days.
pub const HORIZONS: [usize; 3] = [14, 28, 56];
/// Daily returns behind the swing.
const SWING_DAYS: usize = 30;
/// Above this daily swing the share shrinks.
const SWING_TARGET: f64 = 0.02;
/// Closes the rule needs: the longest horizon and its start.
pub const MIN_CLOSES: usize = 57;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trend {
    /// How many of the returns over `HORIZONS` are above zero.
    pub votes: u8,
    /// Share of the wallet to hold in BTC, from 0 to 1; the rest is USDT.
    pub share: f64,
}

/// `closes`: completed UTC daily BTCUSDT candles, oldest first, without a missing day.
pub fn btc_trend(closes: &[f64]) -> Option<Trend> {
    if closes.len() < MIN_CLOSES || closes.iter().any(|c| !(c.is_finite() && *c > 0.0)) {
        return None;
    }
    let last = closes.len() - 1;
    let votes = HORIZONS
        .iter()
        .filter(|&&days| closes[last] / closes[last - days] - 1.0 > 0.0)
        .count() as u8;
    let returns: Vec<f64> = closes[last - SWING_DAYS..]
        .windows(2)
        .map(|w| w[1] / w[0] - 1.0)
        .collect();
    let mean = returns.iter().sum::<f64>() / SWING_DAYS as f64;
    let spread = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>();
    let swing = (spread / SWING_DAYS as f64).sqrt();
    // A flat month has no swing: the division gives infinity and the cap of 1 applies.
    let share = f64::from(votes) / 3.0 * (SWING_TARGET / swing).min(1.0);
    Some(Trend { votes, share })
}

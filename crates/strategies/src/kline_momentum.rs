//! `kline_momentum`: a breakout rule on Binance klines, for exercising the engine.
//!
//! Replay only, and not a tradable strategy: the fill model prices PancakeSwap pairs, not
//! an exchange order book. Its intents name the synthetic market `kline:<symbol>:<interval>`,
//! so the simulator rejects them as an unknown pair. The report reads them as signals and
//! values each round trip at the bar closes with a fixed cost in bps, as an engine sanity
//! check.

use bot_core::{
    Amount, Context, Event, KLINE_PAIR_PREFIX, Kline, OrderIntent, PositionBook, Side, Strategy,
};

use crate::{Identity, KLINE_MOMENTUM, config_hash};

/// Prices and volumes carry at most 8 decimals on Binance.
const DECIMALS: u8 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KlineMomentumConfig {
    pub symbol: String,
    pub interval: String,
    /// Bars before the current one that set the breakout level and the average volume.
    pub lookback: usize,
    /// The signal is closed after this many bars.
    pub hold_bars: usize,
    /// Notional per signal, in wei-denominated units (for the report's arithmetic only).
    pub notional_wei: u128,
    /// Cost per side, charged by the report on each round trip.
    pub cost_bps: u32,
    pub expiry_ms: i64,
}

pub struct KlineMomentum {
    id: Identity,
    cfg: KlineMomentumConfig,
    pair: String,
    /// Bars seen since the entry signal; `None` while flat.
    held_bars: Option<usize>,
}

impl KlineMomentum {
    pub fn new(cfg: KlineMomentumConfig) -> Self {
        Self {
            id: Identity {
                name: KLINE_MOMENTUM,
                version: "1",
                config_hash: config_hash(&(KLINE_MOMENTUM, &cfg)),
            },
            pair: format!("{KLINE_PAIR_PREFIX}{}:{}", cfg.symbol, cfg.interval),
            cfg,
            held_bars: None,
        }
    }

    pub fn config_hash(&self) -> &str {
        &self.id.config_hash
    }

    fn intent(&self, side: Side, reason: String, event: &Event) -> OrderIntent {
        self.id.intent(
            side,
            (&self.pair, &self.cfg.symbol),
            reason,
            event,
            self.cfg.expiry_ms,
            (Amount(self.cfg.notional_wei), Amount::ZERO),
        )
    }
}

fn decimal(s: &str) -> Option<Amount> {
    Amount::from_decimal_str(s, DECIMALS).ok()
}

/// Close above every previous high and volume above the previous average.
fn breakout(newest: &Kline, previous: &[&Kline]) -> bool {
    let (Some(close), Some(volume)) = (decimal(&newest.close), decimal(&newest.volume)) else {
        return false;
    };
    let mut high = Amount::ZERO;
    let mut volume_sum = 0u128;
    for k in previous {
        let (Some(h), Some(v)) = (decimal(&k.high), decimal(&k.volume)) else {
            return false;
        };
        high = high.max(h);
        volume_sum = volume_sum.saturating_add(v.0);
    }
    close > high && volume.0.saturating_mul(previous.len() as u128) > volume_sum
}

impl Strategy for KlineMomentum {
    fn name(&self) -> &str {
        self.id.name
    }

    fn version(&self) -> &str {
        self.id.version
    }

    fn on_event(&mut self, ctx: &Context, _: &PositionBook, event: &Event) -> Vec<OrderIntent> {
        let Event::Kline(k) = event else {
            return Vec::new();
        };
        if k.symbol != self.cfg.symbol || k.interval != self.cfg.interval {
            return Vec::new();
        }
        if let Some(held) = &mut self.held_bars {
            *held += 1;
            if *held < self.cfg.hold_bars {
                return Vec::new();
            }
            self.held_bars = None;
            return vec![self.intent(
                Side::Sell,
                format!("hold_bars={}", self.cfg.hold_bars),
                event,
            )];
        }
        let Some(window) = ctx.klines(&k.symbol, &k.interval) else {
            return Vec::new();
        };
        let n = self.cfg.lookback;
        if n == 0 || window.len() <= n {
            return Vec::new();
        }
        let previous: Vec<&Kline> = window.iter().rev().skip(1).take(n).collect();
        if !breakout(k, &previous) {
            return Vec::new();
        }
        self.held_bars = Some(0);
        vec![self.intent(
            Side::Buy,
            format!("breakout lookback={n} close={}", k.close),
            event,
        )]
    }
}

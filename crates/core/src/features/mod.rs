//! Model inputs as pure functions of the strategy [`Context`].
//!
//! Training (through the replay feed) and live trading both call [`FeatureSet::compute`]
//! on the `Context` they are handed, so they share one implementation and inherit the
//! no-lookahead guarantee of `Context`. A value that cannot be computed from complete,
//! fresh data is `None` ("missing"), never zero.

mod manifest;
mod market;
mod new_pair;

use std::collections::BTreeMap;

pub use manifest::{FeatureManifest, FeatureSpec};

use crate::{Context, Event, PairState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureConfig {
    /// Quote token (WBNB) of the pairs that get decision points.
    pub quote_token: String,
    /// Ages after pair creation, ascending, at which a decision point is taken.
    pub decision_ages_ms: Vec<i64>,
    /// Windows of the swap, volume and reserve-change features.
    pub windows_ms: Vec<i64>,
    /// Klines symbols of the market features, e.g. `BNBUSDT`, `BTCUSDT`.
    pub market_symbols: Vec<String>,
    /// Klines interval of the market features, e.g. `1m`.
    pub kline_interval: String,
    /// Window lengths of the market features, in bars.
    pub kline_windows: Vec<u32>,
    /// Snapshot methods in id order; `snapshot_method` is the index of the latest one.
    pub snapshot_methods: Vec<String>,
}

impl FeatureConfig {
    pub fn validate(&self) -> Result<(), String> {
        let ascending = |v: &[i64]| !v.is_empty() && v[0] > 0 && v.windows(2).all(|w| w[0] < w[1]);
        if self.quote_token.is_empty() {
            return Err("quote_token must not be empty".into());
        }
        if !ascending(&self.decision_ages_ms) || !ascending(&self.windows_ms) {
            return Err("decision_ages_ms and windows_ms must be positive and ascending".into());
        }
        if self.kline_windows.contains(&0) || interval_ms(&self.kline_interval).is_none() {
            return Err("kline_windows must be positive and kline_interval like 1m".into());
        }
        Ok(())
    }

    fn canonical(&self) -> String {
        format!(
            "quote_token={}\nages_ms={:?}\nwindows_ms={:?}\nsymbols={:?}\ninterval={}\nkline_windows={:?}\nmethods={:?}",
            self.quote_token.to_lowercase(),
            self.decision_ages_ms,
            self.windows_ms,
            self.market_symbols,
            self.kline_interval,
            self.kline_windows,
            self.snapshot_methods,
        )
    }
}

/// `1m`, `5m`, `1h`, `30s`, `1d` in milliseconds.
pub(crate) fn interval_ms(s: &str) -> Option<i64> {
    let (n, unit) = s.split_at(s.len().checked_sub(1)?);
    let unit = match unit {
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    n.parse::<i64>().ok().filter(|n| *n > 0)?.checked_mul(unit)
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    NewPair(new_pair::Feature),
    Market(market::Feature),
}

pub struct FeatureSet {
    config: FeatureConfig,
    kinds: Vec<Kind>,
    manifest: FeatureManifest,
}

impl FeatureSet {
    pub fn new(config: FeatureConfig) -> Result<Self, String> {
        config.validate()?;
        let (mut kinds, mut specs) = (Vec::new(), Vec::new());
        for (spec, f) in new_pair::features(&config) {
            kinds.push(Kind::NewPair(f));
            specs.push(spec);
        }
        for (spec, f) in market::features(&config) {
            kinds.push(Kind::Market(f));
            specs.push(spec);
        }
        let manifest = FeatureManifest {
            config: config.canonical(),
            specs,
        };
        Ok(Self {
            config,
            kinds,
            manifest,
        })
    }

    pub fn config(&self) -> &FeatureConfig {
        &self.config
    }

    pub fn manifest(&self) -> &FeatureManifest {
        &self.manifest
    }

    /// One value per manifest entry, in order, for `pair` as `ctx` sees it now.
    pub fn compute(&self, ctx: &Context, pair: &PairState) -> Vec<Option<f64>> {
        self.kinds
            .iter()
            .map(|k| match k {
                Kind::NewPair(f) => new_pair::eval(f, ctx, pair, &self.config),
                Kind::Market(f) => market::eval(f, ctx, &self.config),
            })
            .collect()
    }
}

/// A pair at one of the configured ages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionPoint {
    pub pair: String,
    pub age_index: usize,
}

/// Decides when a pair reaches each configured age: on the first tick at or after it.
/// Training and live trading use the same rule, so a row means the same thing in both.
pub struct DecisionClock {
    ages_ms: Vec<i64>,
    quote_token: String,
    next: BTreeMap<String, usize>,
}

impl DecisionClock {
    pub fn new(config: &FeatureConfig) -> Self {
        Self {
            ages_ms: config.decision_ages_ms.clone(),
            quote_token: config.quote_token.to_lowercase(),
            next: BTreeMap::new(),
        }
    }

    /// Points reached by `event`, in pair order, at most one per pair and age. Only a
    /// `Tick` can reach one, so a decision never depends on which data row came last.
    pub fn due(&mut self, ctx: &Context, event: &Event) -> Vec<DecisionPoint> {
        if !matches!(event, Event::Tick { .. }) {
            return Vec::new();
        }
        self.next.retain(|pair, _| ctx.pair(pair).is_some());
        let mut out = Vec::new();
        for state in ctx.pairs() {
            let p = state.pair();
            let against_quote = [&p.token0, &p.token1]
                .iter()
                .any(|t| t.eq_ignore_ascii_case(&self.quote_token));
            if !against_quote {
                continue;
            }
            let age = ctx.now_ms() - p.available_at_ms;
            let next = self.next.entry(p.pair.clone()).or_insert(0);
            while *next < self.ages_ms.len() && age >= self.ages_ms[*next] {
                out.push(DecisionPoint {
                    pair: p.pair.clone(),
                    age_index: *next,
                });
                *next += 1;
            }
        }
        out
    }
}

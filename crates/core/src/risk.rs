//! Fail-closed risk review between a strategy and execution.
//!
//! Every buy must pass every check; a missing input is a failed check, and nothing
//! approves by default. Limits live in [`RiskConfig`], which the engine owns: no
//! `OrderIntent` field or strategy output can change them. Sells are never blocked by
//! market, exposure, or loss rules, so the bot can always try to exit; they are only
//! checked for structure (a position exists and is at least the amount sold).
//!
//! Sellability evidence is weak: router-mediated sells hide the real seller, so a
//! creator selling through the router still looks like another address. Live trading
//! will require a `Sellable::Yes` snapshot (plan 4).

use std::collections::BTreeSet;

use crate::{Context, OrderIntent, PairEventKind, PairState, PositionBook, Sellable, Side};

const DAY_MS: i64 = 86_400_000;
const BPS: u32 = 10_000;

/// Every limit is inclusive: a value exactly at the limit passes, one unit over fails
/// (`min_*` limits: exactly at passes, one under fails).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskConfig {
    pub rule_version: String,
    pub max_spend_per_trade_wei: u128,
    pub max_open_positions: usize,
    pub max_exposure_per_token_wei: u128,
    pub daily_loss_limit_wei: u128,
    pub max_data_age_ms: i64,
    pub min_quote_liquidity_wei: u128,
    pub max_tax_bps: u32,
    /// Tax assumed when no snapshot of `tax_method` measured it (mirrors the sim's).
    pub unknown_tax_bps: u32,
    pub tax_method: String,
    pub min_observed_sells: usize,
    pub intent_expiry_max_ms: i64,
}

/// Operator-controlled state; not reachable from a strategy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RiskState {
    pub kill_switch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    KillSwitch,
    DailyLossLock,
    MaxSpend,
    RiskBudget,
    Expiry,
    MaxOpenPositions,
    TokenExposure,
    MissingData,
    StaleData,
    LowLiquidity,
    HighTax,
    NoSellEvidence,
    NoPosition,
    SellTooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub rule: &'static str,
    /// What was compared, as text.
    pub value: String,
    pub limit: String,
    pub pass: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskDecision {
    pub approved: bool,
    pub rule_version: String,
    /// The first failed check's reason; `None` when approved.
    pub reason: Option<RejectReason>,
    pub checks: Vec<Check>,
    /// The intent this decision is about; an executor refuses the decision for any other.
    pub intent: OrderIntent,
}

#[derive(Debug, Clone)]
pub struct RiskEngine {
    config: RiskConfig,
    /// UTC day start of the day buys are locked for.
    locked_day: Option<i64>,
}

#[derive(Default)]
struct Review {
    checks: Vec<Check>,
    reason: Option<RejectReason>,
}

impl Review {
    fn check(
        &mut self,
        rule: &'static str,
        reason: RejectReason,
        value: impl ToString,
        limit: impl ToString,
        pass: bool,
    ) {
        if !pass && self.reason.is_none() {
            self.reason = Some(reason);
        }
        self.checks.push(Check {
            rule,
            value: value.to_string(),
            limit: limit.to_string(),
            pass,
        });
    }
}

impl RiskEngine {
    pub fn new(config: RiskConfig) -> Self {
        Self {
            config,
            locked_day: None,
        }
    }

    pub fn config(&self) -> &RiskConfig {
        &self.config
    }

    /// Reviews `intent` against the state `ctx` and `book` show now. All checks run, so
    /// the decision lists every value compared, not only the first failure.
    pub fn review(
        &mut self,
        ctx: &Context,
        book: &PositionBook,
        intent: &OrderIntent,
        state: &RiskState,
    ) -> RiskDecision {
        let mut r = Review::default();
        match intent.side {
            Side::Sell => self.review_sell(book, intent, &mut r),
            Side::Buy => self.review_buy(ctx, book, intent, state, &mut r),
        }
        RiskDecision {
            approved: r.reason.is_none(),
            rule_version: self.config.rule_version.clone(),
            reason: r.reason,
            checks: r.checks,
            intent: intent.clone(),
        }
    }

    fn review_sell(&self, book: &PositionBook, intent: &OrderIntent, r: &mut Review) {
        let held = book.position(&intent.pair).map(|p| p.amount);
        r.check(
            "position_exists",
            RejectReason::NoPosition,
            held.is_some(),
            "true",
            held.is_some(),
        );
        if let Some(held) = held {
            r.check(
                "sell_amount",
                RejectReason::SellTooLarge,
                intent.max_spend,
                held,
                intent.max_spend <= held,
            );
        }
    }

    fn review_buy(
        &mut self,
        ctx: &Context,
        book: &PositionBook,
        intent: &OrderIntent,
        state: &RiskState,
        r: &mut Review,
    ) {
        let c = &self.config;
        let now = ctx.now_ms();
        let spend = intent.max_spend.0;

        r.check(
            "kill_switch",
            RejectReason::KillSwitch,
            state.kill_switch,
            "false",
            !state.kill_switch,
        );

        let day_start = now - now.rem_euclid(DAY_MS);
        let loss = (-book.realized_since(day_start)).max(0).unsigned_abs();
        if loss >= c.daily_loss_limit_wei {
            self.locked_day = Some(day_start);
        }
        r.check(
            "daily_loss",
            RejectReason::DailyLossLock,
            format!("loss={loss} locked={}", self.locked_day == Some(day_start)),
            format!("< {}", c.daily_loss_limit_wei),
            self.locked_day != Some(day_start),
        );

        r.check(
            "max_spend",
            RejectReason::MaxSpend,
            spend,
            c.max_spend_per_trade_wei,
            spend <= c.max_spend_per_trade_wei,
        );
        r.check(
            "risk_budget",
            RejectReason::RiskBudget,
            spend,
            intent.risk_budget,
            intent.max_spend <= intent.risk_budget,
        );
        let ttl = intent.expiry_ms.saturating_sub(now);
        r.check(
            "intent_expiry",
            RejectReason::Expiry,
            ttl,
            format!("1..={}", c.intent_expiry_max_ms),
            ttl > 0 && ttl <= c.intent_expiry_max_ms,
        );

        let mut involved: BTreeSet<&str> = book.positions().map(|p| p.pair.as_str()).collect();
        involved.extend(book.pending().iter().map(|o| o.intent.pair.as_str()));
        let open = involved.len() + usize::from(!involved.contains(intent.pair.as_str()));
        r.check(
            "max_open_positions",
            RejectReason::MaxOpenPositions,
            open,
            c.max_open_positions,
            open <= c.max_open_positions,
        );

        let held: u128 = book
            .positions()
            .filter(|p| p.token == intent.token)
            .map(|p| p.cost.0)
            .sum();
        let pending: u128 = book
            .pending()
            .iter()
            .filter(|o| o.intent.side == Side::Buy && o.intent.token == intent.token)
            .map(|o| o.intent.max_spend.0)
            .sum();
        let exposure = held.saturating_add(pending).saturating_add(spend);
        r.check(
            "token_exposure",
            RejectReason::TokenExposure,
            exposure,
            c.max_exposure_per_token_wei,
            exposure <= c.max_exposure_per_token_wei,
        );

        let Some(pair) = ctx.pair(&intent.pair) else {
            r.check(
                "pair_data",
                RejectReason::MissingData,
                "no pair state",
                "present",
                false,
            );
            return;
        };
        r.check(
            "pair_fresh",
            RejectReason::StaleData,
            pair.is_stale(),
            "false",
            !pair.is_stale(),
        );
        let (Some((r0, r1)), Some(at)) = (pair.reserves(), pair.reserves_cursor()) else {
            r.check(
                "reserves",
                RejectReason::MissingData,
                "no reserves",
                "present",
                false,
            );
            return;
        };
        let age = now.saturating_sub(at.available_at_ms);
        r.check(
            "data_age_ms",
            RejectReason::StaleData,
            age,
            c.max_data_age_ms,
            age <= c.max_data_age_ms,
        );
        let token_is_0 = pair.pair().token0 == intent.token;
        let quote = if token_is_0 { r1 } else { r0 };
        r.check(
            "quote_liquidity",
            RejectReason::LowLiquidity,
            quote,
            format!(">= {}", c.min_quote_liquidity_wei),
            quote.0 >= c.min_quote_liquidity_wei,
        );

        let (tax_bps, measured) = measured_tax_bps(pair, &c.tax_method, c.unknown_tax_bps);
        r.check(
            "max_tax_bps",
            RejectReason::HighTax,
            format!("{tax_bps} measured={measured}"),
            c.max_tax_bps,
            tax_bps <= c.max_tax_bps,
        );

        let SellEvidence {
            sellable,
            observed,
            enough: evidence,
        } = sell_evidence(ctx, pair, token_is_0, c.min_observed_sells);
        r.check(
            "sell_evidence",
            RejectReason::NoSellEvidence,
            format!("sellable={} observed_sells={observed}", sellable.as_str()),
            format!("yes or observed >= {}", c.min_observed_sells),
            evidence,
        );
    }
}

/// Worst of buy and sell tax in bps from the pair's latest snapshot when its `method`
/// is `tax_method`, else `unknown_tax_bps` per side; and whether it was measured.
pub fn measured_tax_bps(pair: &PairState, tax_method: &str, unknown_tax_bps: u32) -> (u32, bool) {
    let measured = pair.snapshot().filter(|s| s.method == tax_method);
    let tax = |v: Option<u32>| v.unwrap_or(unknown_tax_bps).min(BPS);
    (
        tax(measured.and_then(|s| s.buy_tax_bps)).max(tax(measured.and_then(|s| s.sell_tax_bps))),
        measured.is_some(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SellEvidence {
    pub sellable: Sellable,
    /// Swaps selling the token for the quote by someone other than its creator or owner.
    pub observed: usize,
    /// A `Yes` snapshot, or no `No` snapshot and at least the required observed sells.
    pub enough: bool,
}

/// The rule the risk engine applies to a buy, shared with strategies that filter on it.
pub fn sell_evidence(
    ctx: &Context,
    pair: &PairState,
    token_is_0: bool,
    min_observed_sells: usize,
) -> SellEvidence {
    let snap = pair.snapshot();
    let sellable = snap.map_or(Sellable::Unknown, |s| s.sellable);
    let excluded: Vec<String> = snap
        .into_iter()
        .flat_map(|s| [s.creator.as_deref(), s.owner.as_deref()])
        .flatten()
        .map(str::to_lowercase)
        .collect();
    let is_excluded = |a: &str| excluded.contains(&a.to_lowercase());
    let observed = pair
        .swaps()
        .iter()
        .filter(|e| e.cursor() <= ctx.cursor())
        .filter(|e| match &e.kind {
            PairEventKind::Swap {
                sender,
                to,
                amount0_in,
                amount1_in,
                amount0_out,
                amount1_out,
            } => {
                let sold = if token_is_0 {
                    amount0_in.0 > 0 && amount1_out.0 > 0
                } else {
                    amount1_in.0 > 0 && amount0_out.0 > 0
                };
                sold && !is_excluded(sender) && !is_excluded(to)
            }
            _ => false,
        })
        .count();
    SellEvidence {
        sellable,
        observed,
        enough: sellable == Sellable::Yes
            || (sellable != Sellable::No && observed >= min_observed_sells),
    }
}

//! The risk engine as the `Approver` of a run, recording every decision.

use bot_core::{
    Context, Cursor, OrderIntent, PositionBook, RejectReason, RiskConfig, RiskDecision, RiskEngine,
    RiskState,
};
use serde::Deserialize;

use crate::Approver;

pub struct RiskApprover {
    engine: RiskEngine,
    state: RiskState,
    decisions: Vec<(Cursor, RiskDecision)>,
}

impl RiskApprover {
    pub fn new(config: RiskConfig) -> Self {
        Self {
            engine: RiskEngine::new(config),
            state: RiskState::default(),
            decisions: Vec::new(),
        }
    }

    /// Operator control; strategies never see the approver.
    pub fn set_kill_switch(&mut self, on: bool) {
        self.state.kill_switch = on;
    }
}

impl Approver for RiskApprover {
    fn review(
        &mut self,
        ctx: &Context,
        book: &PositionBook,
        intent: &OrderIntent,
    ) -> Result<(), String> {
        let d = self.engine.review(ctx, book, intent, &self.state);
        let verdict = match d.reason {
            None => Ok(()),
            Some(reason) => Err(format!("risk: {}", reason_text(reason))),
        };
        self.decisions.push((ctx.cursor(), d));
        verdict
    }

    fn take_decisions(&mut self) -> Vec<(Cursor, RiskDecision)> {
        std::mem::take(&mut self.decisions)
    }
}

fn reason_text(r: RejectReason) -> String {
    format!("{r:?}")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RiskFile {
    rule_version: String,
    max_spend_per_trade_wei: u64,
    max_open_positions: usize,
    max_exposure_per_token_wei: u64,
    daily_loss_limit_wei: u64,
    max_data_age_ms: i64,
    min_quote_liquidity_wei: u64,
    max_tax_bps: u32,
    unknown_tax_bps: u32,
    tax_method: String,
    min_observed_sells: usize,
    intent_expiry_max_ms: i64,
}

/// Parses `config/risk.toml`; unknown or missing fields are errors.
pub fn risk_config_from_toml(text: &str) -> Result<RiskConfig, String> {
    let f: RiskFile = toml::from_str(text).map_err(|e| e.to_string())?;
    if f.min_observed_sells == 0 || f.max_open_positions == 0 {
        return Err("min_observed_sells and max_open_positions must be at least 1".into());
    }
    if f.max_data_age_ms < 0 || f.intent_expiry_max_ms <= 0 {
        return Err("max_data_age_ms must not be negative; intent_expiry_max_ms positive".into());
    }
    if f.max_tax_bps > 10_000 || f.unknown_tax_bps > 10_000 {
        return Err("tax limits must be at most 10000 bps".into());
    }
    Ok(RiskConfig {
        rule_version: f.rule_version,
        max_spend_per_trade_wei: f.max_spend_per_trade_wei.into(),
        max_open_positions: f.max_open_positions,
        max_exposure_per_token_wei: f.max_exposure_per_token_wei.into(),
        daily_loss_limit_wei: f.daily_loss_limit_wei.into(),
        max_data_age_ms: f.max_data_age_ms,
        min_quote_liquidity_wei: f.min_quote_liquidity_wei.into(),
        max_tax_bps: f.max_tax_bps,
        unknown_tax_bps: f.unknown_tax_bps,
        tax_method: f.tax_method,
        min_observed_sells: f.min_observed_sells,
        intent_expiry_max_ms: f.intent_expiry_max_ms,
    })
}

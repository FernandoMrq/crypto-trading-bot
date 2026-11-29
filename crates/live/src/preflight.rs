//! Live configuration and every check that runs before a transaction is built, in the order they
//! run. Any failure is a [`Refusal`] and ends the intent; the executor records it.

use std::fmt;
use std::path::Path;

use bot_core::{OrderIntent, Side};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::chain::{self, Rpc};
use crate::keystore::Address;
use crate::pancake::{self, BSC_CHAIN_ID, Draft, Kind};
use crate::tx::keccak;

const BPS: u32 = 10_000;
/// A swap that expires sooner than this cannot be signed, sent and mined in time.
pub const MIN_TTL_MS: i64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Submission {
    Public,
    Private,
}

impl Submission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}

/// `config/live.toml`. Amounts are wei. Disabled and uncapped-by-default is impossible: the file
/// ships with `enabled = false`, and sending also needs the gate token that `live-gate` issues.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveConfig {
    pub enabled: bool,
    /// Issued by the live gate once its checklist holds; binds the caps below (see
    /// [`LiveConfig::expected_gate_token`]), so raising a cap invalidates it.
    #[serde(default)]
    pub gate_token: String,
    pub chain_id: u64,
    /// The funded wallet. Signing refuses unless the decrypted key derives exactly this address.
    #[serde(default)]
    pub wallet_address: String,
    pub submission: Submission,
    pub max_spend_per_trade_wei: u64,
    pub max_wallet_balance_wei: u64,
    /// BNB that must remain after a buy so an open position can always be sold.
    pub gas_reserve_wei: u64,
    pub max_gas_price_wei: u64,
    pub max_gas_limit: u64,
    pub swap_gas_limit: u64,
    pub approve_gas_limit: u64,
    pub max_slippage_bps: u32,
}

impl LiveConfig {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| format!("live config: {e}"))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        Self::from_toml(
            &std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?,
        )
    }

    /// Hex of a keccak over every value a cap or identity depends on. It is a tamper-evident
    /// binding, not a secret: the live gate prints it only after its checklist passes.
    pub fn expected_gate_token(&self) -> String {
        let text = format!(
            "cryptobot-live-gate-v1|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.chain_id,
            self.wallet_address.to_ascii_lowercase(),
            self.submission.as_str(),
            self.max_spend_per_trade_wei,
            self.max_wallet_balance_wei,
            self.gas_reserve_wei,
            self.max_gas_price_wei,
            self.max_gas_limit,
            self.swap_gas_limit,
            self.approve_gas_limit,
            self.max_slippage_bps,
            self.enabled,
        );
        hex::encode(keccak(text.as_bytes()))
    }

    /// Every reason this configuration cannot send, or `Ok` with the wallet address it names.
    pub fn check_enabled(&self) -> Result<Address, Refusal> {
        if !self.enabled {
            return Err(Refusal::new(
                "disabled",
                "live trading is disabled: config/live.toml has enabled = false",
            ));
        }
        if self.gate_token.is_empty() || self.gate_token != self.expected_gate_token() {
            return Err(Refusal::new(
                "disabled",
                "the live gate has not approved this configuration (gate_token missing or stale)",
            ));
        }
        if self.chain_id != BSC_CHAIN_ID {
            return Err(Refusal::new(
                "chain",
                format!("chain_id must be {BSC_CHAIN_ID}"),
            ));
        }
        if self.max_spend_per_trade_wei == 0
            || self.max_wallet_balance_wei == 0
            || self.max_gas_price_wei == 0
            || self.max_gas_limit == 0
            || self.max_slippage_bps == 0
            || self.max_slippage_bps >= BPS
            || self.swap_gas_limit == 0
            || self.approve_gas_limit == 0
            || self.swap_gas_limit > self.max_gas_limit
            || self.approve_gas_limit > self.max_gas_limit
        {
            return Err(Refusal::new(
                "config",
                "caps must be set, nonzero and consistent",
            ));
        }
        Address::from_hex(&self.wallet_address)
            .map_err(|_| Refusal::new("config", "wallet_address is not an address"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Short stable code, written to the journal.
    pub code: &'static str,
    pub detail: String,
}

impl Refusal {
    pub fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    fn provider(e: String) -> Self {
        Self::new("provider", e)
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "refused ({}): {}", self.code, self.detail)
    }
}

impl std::error::Error for Refusal {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Approve,
    Swap,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Swap => "swap",
        }
    }
}

/// A transaction that passed every check, ready for a nonce and a signature.
#[derive(Debug, Clone)]
pub struct Plan {
    pub draft: Draft,
    pub gas_price: u128,
    pub valid_until_ms: i64,
    /// Journal "plan" object: the expected side of the expected-versus-actual comparison.
    pub expected: Value,
}

fn parse_token(s: &str) -> Result<Address, Refusal> {
    Address::from_hex(s).map_err(|_| Refusal::new("intent", "intent token is not an address"))
}

fn word(data: &[u8], i: usize) -> Result<u128, Refusal> {
    data.get(i * 32..i * 32 + 32)
        .and_then(|w| <[u8; 32]>::try_from(w).ok())
        .and_then(|w| bot_core::Amount::from_be_bytes32(&w).ok())
        .map(|a| a.0)
        .ok_or_else(|| Refusal::new("reserves", "unexpected contract answer"))
}

/// Verifies `pair` is the factory's pair for `token` and WBNB, and returns
/// `(reserve of WBNB, reserve of token)` as of the latest block.
async fn reserves(
    rpc: &impl Rpc,
    pair: &Address,
    token: &Address,
) -> Result<(u128, u128), Refusal> {
    let get = pancake::view_call(pancake::SEL_GET_PAIR, &[token, &pancake::wbnb()]);
    let listed = chain::view(rpc, &pancake::factory(), &get)
        .await
        .map_err(Refusal::provider)?;
    if listed.get(12..32) != Some(pair.as_bytes()) {
        return Err(Refusal::new(
            "reserves",
            "intent pair is not the factory pair for this token",
        ));
    }
    let r = chain::view(rpc, pair, &pancake::SEL_GET_RESERVES)
        .await
        .map_err(Refusal::provider)?;
    let t0 = chain::view(rpc, pair, &pancake::SEL_TOKEN0)
        .await
        .map_err(Refusal::provider)?;
    let (r0, r1) = (word(&r, 0)?, word(&r, 1)?);
    let token_is_0 = t0.get(12..32) == Some(token.as_bytes());
    let (rb, rt) = if token_is_0 { (r1, r0) } else { (r0, r1) };
    if rb == 0 || rt == 0 {
        return Err(Refusal::new("reserves", "pair has an empty reserve"));
    }
    Ok((rb, rt))
}

async fn token_view(
    rpc: &impl Rpc,
    token: &Address,
    sel: [u8; 4],
    args: &[&Address],
) -> Result<u128, Refusal> {
    let out = chain::view(rpc, token, &pancake::view_call(sel, args))
        .await
        .map_err(Refusal::provider)?;
    word(&out, 0)
}

/// Runs the read-only checks and builds the transaction. Order: intent shape and deadline, caps,
/// gas price, wallet balance, fresh reserves and the minimum output, token balance and allowance,
/// then the allowlist over the final calldata.
pub async fn plan(
    cfg: &LiveConfig,
    rpc: &impl Rpc,
    wallet: &Address,
    intent: &OrderIntent,
    step: Step,
    tax_bps: u32,
    now_ms: i64,
) -> Result<Plan, Refusal> {
    let token = parse_token(&intent.token)?;
    let pair = Address::from_hex(&intent.pair)
        .map_err(|_| Refusal::new("intent", "intent pair is not an address"))?;
    let buy = intent.side == Side::Buy;
    if buy && step == Step::Approve {
        return Err(Refusal::new("intent", "a buy needs no approval"));
    }
    let remaining = intent.expiry_ms - now_ms;
    if remaining < MIN_TTL_MS {
        return Err(Refusal::new(
            "expired",
            format!("intent expires in {remaining} ms"),
        ));
    }
    // Rounded down, so the on-chain deadline is never later than the intent's own expiry.
    let deadline_secs = u64::try_from(intent.expiry_ms / 1000)
        .map_err(|_| Refusal::new("intent", "negative expiry"))?;
    let amount = intent.max_spend.0;
    if amount == 0 {
        return Err(Refusal::new("intent", "nothing to trade"));
    }
    if buy && amount > u128::from(cfg.max_spend_per_trade_wei) {
        return Err(Refusal::new(
            "cap",
            format!(
                "spend {amount} exceeds the per-trade cap {}",
                cfg.max_spend_per_trade_wei
            ),
        ));
    }

    let gas_limit = if step == Step::Approve {
        cfg.approve_gas_limit
    } else {
        cfg.swap_gas_limit
    };
    if gas_limit > cfg.max_gas_limit {
        return Err(Refusal::new("gas", "gas limit exceeds the cap"));
    }
    let gas_price = chain::gas_price(rpc).await.map_err(Refusal::provider)?;
    if gas_price > u128::from(cfg.max_gas_price_wei) {
        return Err(Refusal::new(
            "gas",
            format!(
                "gas price {gas_price} exceeds the cap {}",
                cfg.max_gas_price_wei
            ),
        ));
    }
    let gas_cost = gas_price * u128::from(gas_limit);

    let balance = chain::balance(rpc, wallet)
        .await
        .map_err(Refusal::provider)?;
    if buy {
        if balance > u128::from(cfg.max_wallet_balance_wei) {
            return Err(Refusal::new(
                "balance",
                format!(
                    "wallet holds {balance}, above the maximum {}",
                    cfg.max_wallet_balance_wei
                ),
            ));
        }
        let need = amount + gas_cost + u128::from(cfg.gas_reserve_wei);
        if balance < need {
            return Err(Refusal::new(
                "balance",
                format!("wallet holds {balance}; spend, gas and the reserve need {need}"),
            ));
        }
    } else if balance < gas_cost {
        return Err(Refusal::new("balance", "not enough BNB to pay gas"));
    }

    let draft;
    let mut expected = json!({"token": token.to_lower_hex(), "gas_limit": gas_limit,
        "gas_price": gas_price.to_string(), "deadline_secs": deadline_secs});
    if buy {
        let (rb, rt) = reserves(rpc, &pair, &token).await?;
        let q = pancake::quote(
            true,
            amount,
            rb,
            rt,
            tax_bps,
            cfg.max_slippage_bps,
            intent.min_receive.0,
        )
        .map_err(|e| Refusal::new("reserves", e))?;
        draft = pancake::buy(&token, wallet, amount, q.min_out, deadline_secs, gas_limit);
        expected["spend"] = json!(amount.to_string());
        expected["expected_out"] = json!(q.expected_out.to_string());
        expected["min_out"] = json!(q.min_out.to_string());
        expected["reserve_bnb"] = json!(rb.to_string());
        expected["reserve_token"] = json!(rt.to_string());
        expected["tax_bps"] = json!(tax_bps);
    } else {
        let held = token_view(rpc, &token, pancake::SEL_BALANCE_OF, &[wallet]).await?;
        if held < amount {
            return Err(Refusal::new(
                "balance",
                format!("wallet holds {held} tokens, selling {amount}"),
            ));
        }
        if step == Step::Approve {
            draft = pancake::approve(&token, amount, gas_limit);
        } else {
            let allowed = token_view(
                rpc,
                &token,
                pancake::SEL_ALLOWANCE,
                &[wallet, &pancake::router()],
            )
            .await?;
            if allowed < amount {
                return Err(Refusal::new(
                    "allowance",
                    format!("router is approved for {allowed}, selling {amount}"),
                ));
            }
            let (rb, rt) = reserves(rpc, &pair, &token).await?;
            let q = pancake::quote(
                false,
                amount,
                rt,
                rb,
                tax_bps,
                cfg.max_slippage_bps,
                intent.min_receive.0,
            )
            .map_err(|e| Refusal::new("reserves", e))?;
            draft = pancake::sell(&token, wallet, amount, q.min_out, deadline_secs, gas_limit);
            expected["amount_in"] = json!(amount.to_string());
            expected["expected_out"] = json!(q.expected_out.to_string());
            expected["min_out"] = json!(q.min_out.to_string());
            expected["reserve_bnb"] = json!(rb.to_string());
            expected["reserve_token"] = json!(rt.to_string());
            expected["tax_bps"] = json!(tax_bps);
        }
    }
    let decoded =
        pancake::check(&draft, wallet, &token).map_err(|e| Refusal::new("allowlist", e))?;
    if draft.kind == Kind::Approve && decoded.amount != amount {
        return Err(Refusal::new(
            "allowlist",
            "approval is not for the exact sell amount",
        ));
    }
    Ok(Plan {
        draft,
        gas_price,
        valid_until_ms: intent.expiry_ms,
        expected,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    pub(crate) const CONFIG: &str = r#"
enabled = true
chain_id = 56
wallet_address = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
submission = "public"
max_spend_per_trade_wei = 10000000000000000
max_wallet_balance_wei = 100000000000000000
gas_reserve_wei = 5000000000000000
max_gas_price_wei = 5000000000
max_gas_limit = 500000
swap_gas_limit = 350000
approve_gas_limit = 70000
max_slippage_bps = 500
"#;

    #[test]
    fn shipped_config_is_disabled_and_refuses() {
        let text = include_str!("../../../config/live.toml");
        let cfg = LiveConfig::from_toml(text).unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.check_enabled().unwrap_err().code, "disabled");
    }

    #[test]
    fn enabled_without_the_gate_token_still_refuses() {
        let cfg = LiveConfig::from_toml(CONFIG).unwrap();
        assert_eq!(cfg.check_enabled().unwrap_err().code, "disabled");
        let mut ok = cfg.clone();
        ok.gate_token = cfg.expected_gate_token();
        assert!(ok.check_enabled().is_ok());
    }

    #[test]
    fn raising_a_cap_invalidates_the_gate_token() {
        let mut cfg = LiveConfig::from_toml(CONFIG).unwrap();
        cfg.gate_token = cfg.expected_gate_token();
        cfg.max_spend_per_trade_wei += 1;
        assert_eq!(cfg.check_enabled().unwrap_err().code, "disabled");
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(LiveConfig::from_toml(&format!("{CONFIG}\nmax_spend_wei = 1")).is_err());
    }
}

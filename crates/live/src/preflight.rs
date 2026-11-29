//! Live configuration and every check that runs before a transaction is built, in the order they
//! run. Any failure is a [`Refusal`] and ends the intent; the executor records it.

use std::fmt;
use std::path::Path;

use bot_core::{OrderIntent, Side};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::chain::{self, Rpc};
use crate::keystore::Address;
use crate::pancake::{self, BSC_CHAIN_ID, Draft, Kind};
use crate::tx::keccak;

const BPS: u32 = 10_000;
/// A swap that expires sooner than this cannot be signed, sent and mined in time.
pub const MIN_TTL_MS: i64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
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

fn default_max_tax_bps() -> u32 {
    500
}
fn default_max_ttl_ms() -> i64 {
    60_000
}
fn default_confirm_blocks() -> u64 {
    15
}

/// `config/live.toml`. Amounts are wei. Disabled and uncapped-by-default is impossible: the file
/// ships with `enabled = false`, and sending also needs `gate_signature`, the operator's approval.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveConfig {
    pub enabled: bool,
    /// EIP-191 signature by the bot wallet over [`LiveConfig::gate_digest`], which covers every
    /// other field of this file: `cryptobot live approve` makes it (it needs the keystore
    /// password), and any change to the file invalidates it.
    #[serde(default)]
    pub gate_signature: String,
    pub chain_id: u64,
    /// The funded wallet. Signing refuses unless the decrypted key derives exactly this address.
    #[serde(default)]
    pub wallet_address: String,
    pub submission: Submission,
    /// The one endpoint transactions are sent to: no retry, no failover. For `private` it must not
    /// be one of `read_urls`' hosts.
    pub submit_url: String,
    /// Endpoints for every chain read, tried in order. No credentials in this file.
    pub read_urls: Vec<String>,
    /// Journal directory (`~/` is the home directory).
    pub journal_dir: String,
    /// Kill-switch directory, shared with `cryptobot stop` (`~/` is the home directory).
    pub kill_switch_dir: String,
    pub max_spend_per_trade_wei: u64,
    pub max_wallet_balance_wei: u64,
    /// BNB that must remain after a buy so an open position can always be sold.
    pub gas_reserve_wei: u64,
    /// Cap for a cancel; swaps and approvals stay under 8/9 of it so a cancel's bump fits.
    pub max_gas_price_wei: u64,
    pub max_gas_limit: u64,
    pub swap_gas_limit: u64,
    pub approve_gas_limit: u64,
    pub max_slippage_bps: u32,
    /// Highest token tax a swap may be quoted with.
    #[serde(default = "default_max_tax_bps")]
    pub max_tax_bps: u32,
    /// Buys stop once the UTC day's net BNB outflow in the journal (spend and gas, less sell
    /// proceeds) plus the next spend would exceed this.
    pub daily_loss_wei: u64,
    /// Longest an intent may still have to live when it reaches the executor.
    #[serde(default = "default_max_ttl_ms")]
    pub max_ttl_ms: i64,
    /// A receipt counts once it is this deep and at or below the finalized block.
    #[serde(default = "default_confirm_blocks")]
    pub confirm_blocks: u64,
    /// sha256 of the plan 3 holdout verdict file the approval relies on.
    #[serde(default)]
    pub verdict_sha256: String,
    /// sha256 of the signed live-enablement checklist.
    #[serde(default)]
    pub checklist_sha256: String,
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn home_path(p: &str) -> Result<std::path::PathBuf, Refusal> {
    match p.strip_prefix("~/") {
        None => Ok(p.into()),
        Some(rest) => std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| Path::new(&h).join(rest))
            .ok_or_else(|| Refusal::new("config", "cannot find the home directory")),
    }
}

/// `keccak("\x19Ethereum Signed Message:\n32" || digest)`, what a wallet's `personal_sign` signs.
fn eip191(digest: &[u8; 32]) -> [u8; 32] {
    let mut msg = b"\x19Ethereum Signed Message:\n32".to_vec();
    msg.extend_from_slice(digest);
    keccak(&msg)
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

    pub fn journal_path(&self) -> Result<std::path::PathBuf, Refusal> {
        home_path(&self.journal_dir)
    }

    pub fn kill_switch_path(&self) -> Result<std::path::PathBuf, Refusal> {
        home_path(&self.kill_switch_dir)
    }

    /// keccak over a canonical text of every field except `gate_signature`: one `key=value` line
    /// per field in key order, values as JSON, the wallet lowercased. Defaults count with their
    /// value, and `deny_unknown_fields` leaves nothing in the file outside the digest.
    pub fn gate_digest(&self) -> [u8; 32] {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        let mut text = String::from("cryptobot-live-gate-v2\n");
        if let Some(map) = v.as_object_mut() {
            map.remove("gate_signature");
            map.insert(
                "wallet_address".into(),
                json!(self.wallet_address.to_ascii_lowercase()),
            );
            let mut fields: Vec<_> = map.iter().collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            for (k, val) in fields {
                text.push_str(&format!("{k}={val}\n"));
            }
        }
        keccak(text.as_bytes())
    }

    /// Every reason this configuration cannot send, or `Ok` with the wallet address it names.
    pub fn check_enabled(&self) -> Result<Address, Refusal> {
        if !self.enabled {
            return Err(Refusal::new(
                "disabled",
                "live trading is disabled: config/live.toml has enabled = false",
            ));
        }
        let wallet = self.validate()?;
        if !self.signed_by(&wallet) {
            return Err(Refusal::new(
                "disabled",
                "the operator has not approved this exact configuration (gate_signature missing \
                 or stale; run `cryptobot live approve`)",
            ));
        }
        Ok(wallet)
    }

    fn signed_by(&self, wallet: &Address) -> bool {
        let sig = self.gate_signature.trim_start_matches("0x");
        let Some(sig) = hex::decode(sig).ok().filter(|s| s.len() == 65) else {
            return false;
        };
        let Ok(rs) = <[u8; 64]>::try_from(&sig[..64]) else {
            return false;
        };
        let odd = match sig[64] {
            27 | 0 => false,
            28 | 1 => true,
            _ => return false,
        };
        crate::keystore::recover(&eip191(&self.gate_digest()), &rs, odd) == Some(*wallet)
    }

    /// Every check except `enabled` and the approval; `Ok` with the configured wallet.
    pub fn validate(&self) -> Result<Address, Refusal> {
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
            || self.max_tax_bps >= BPS
            || self.daily_loss_wei == 0
            || self.max_ttl_ms < MIN_TTL_MS
            || self.confirm_blocks == 0
        {
            return Err(Refusal::new(
                "config",
                "caps must be set, nonzero and consistent",
            ));
        }
        if !is_sha256_hex(&self.verdict_sha256) || !is_sha256_hex(&self.checklist_sha256) {
            return Err(Refusal::new(
                "config",
                "verdict_sha256 and checklist_sha256 must be sha256 hex digests",
            ));
        }
        if self.journal_dir.is_empty() || self.kill_switch_dir.is_empty() {
            return Err(Refusal::new(
                "config",
                "journal_dir and kill_switch_dir must be set",
            ));
        }
        let https = |u: &str| u.starts_with("https://") && !chain::host(u).is_empty();
        if !https(&self.submit_url)
            || self.read_urls.is_empty()
            || !self.read_urls.iter().all(|u| https(u))
        {
            return Err(Refusal::new(
                "config",
                "submit_url and read_urls must be https endpoints",
            ));
        }
        let submit_host = chain::host(&self.submit_url);
        if self.submission == Submission::Private
            && self.read_urls.iter().any(|u| chain::host(u) == submit_host)
        {
            return Err(Refusal::new(
                "config",
                format!(
                    "private submission to {submit_host}, which is also a public read endpoint"
                ),
            ));
        }
        Address::from_hex(&self.wallet_address)
            .map_err(|_| Refusal::new("config", "wallet_address is not an address"))
    }

    /// Gas price cap for swaps and approvals: low enough that the cancel's 12.5% + 1 wei bump of
    /// it still fits `max_gas_price_wei`.
    pub fn swap_gas_price_cap(&self) -> u128 {
        u128::from(self.max_gas_price_wei).saturating_sub(1) * 8 / 9
    }
}

/// The operator's approval of `cfg`: the bot wallet's EIP-191 signature over
/// [`LiveConfig::gate_digest`], as `0x` hex of `r || s || v`. Refuses an invalid configuration or
/// a wallet that is not the configured one. The prefix keeps this from ever being a transaction
/// signature.
pub fn approve(cfg: &LiveConfig, wallet: &crate::keystore::Wallet) -> Result<String, Refusal> {
    if cfg.validate()? != wallet.address() {
        return Err(Refusal::new(
            "wallet",
            "the unlocked key is not the wallet address in the live config",
        ));
    }
    let (rs, odd) = wallet
        .sign_digest(&eip191(&cfg.gate_digest()))
        .map_err(|_| Refusal::new("wallet", "signing failed"))?;
    Ok(format!("0x{}{:02x}", hex::encode(rs), 27 + u8::from(odd)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Short stable code, written to the journal.
    pub code: &'static str,
    pub detail: String,
}

impl Refusal {
    /// URLs in `detail` are cut to scheme and host: refusals reach the journal and the terminal.
    pub fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: chain::redact_urls(&detail.into()),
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

/// The calldata, read back by the allowlist, must say exactly what the builder was asked for
/// (an approval: the exact sell amount), and a swap's deadline must not have passed.
fn cross_check(
    got: &pancake::Decoded,
    want: &pancake::Decoded,
    swap: bool,
    now_ms: i64,
) -> Result<(), Refusal> {
    if got != want {
        return Err(Refusal::new(
            "allowlist",
            format!("calldata reads back as {got:?}, built from {want:?}"),
        ));
    }
    let now_secs = u64::try_from(now_ms.max(0) / 1000).unwrap_or(u64::MAX);
    if swap && got.deadline_secs < now_secs {
        return Err(Refusal::new("allowlist", "the swap deadline has passed"));
    }
    Ok(())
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
    let remaining = intent.expiry_ms.saturating_sub(now_ms);
    if remaining < MIN_TTL_MS {
        return Err(Refusal::new(
            "expired",
            format!("intent expires in {remaining} ms"),
        ));
    }
    if remaining > cfg.max_ttl_ms {
        return Err(Refusal::new(
            "ttl",
            format!(
                "intent lives {remaining} ms, above max_ttl_ms {}",
                cfg.max_ttl_ms
            ),
        ));
    }
    if tax_bps > cfg.max_tax_bps {
        return Err(Refusal::new(
            "tax",
            format!(
                "token tax {tax_bps} bps is above max_tax_bps {}",
                cfg.max_tax_bps
            ),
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
    if gas_price > cfg.swap_gas_price_cap() {
        return Err(Refusal::new(
            "gas",
            format!(
                "gas price {gas_price} exceeds the cap {} (8/9 of max_gas_price_wei, room for a cancel)",
                cfg.swap_gas_price_cap()
            ),
        ));
    }
    let gas_cost = gas_price.saturating_mul(u128::from(gas_limit));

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
        let need = amount
            .saturating_add(gas_cost)
            .saturating_add(u128::from(cfg.gas_reserve_wei));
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
    let mut min_out = 0u128;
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
        min_out = q.min_out;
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
            min_out = q.min_out;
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
    let swap = draft.kind != Kind::Approve;
    cross_check(
        &decoded,
        &pancake::Decoded {
            amount,
            min_out,
            deadline_secs: if swap { deadline_secs } else { 0 },
        },
        swap,
        now_ms,
    )?;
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

    use crate::keystore::Wallet;

    const CONFIG: &str = r#"
enabled = true
chain_id = 56
wallet_address = "WALLET"
submission = "public"
submit_url = "https://submit.example"
read_urls = ["https://read1.example", "https://read2.example"]
journal_dir = "/tmp/journal"
kill_switch_dir = "/tmp/kill"
max_spend_per_trade_wei = 10000000000000000
max_wallet_balance_wei = 100000000000000000
gas_reserve_wei = 5000000000000000
max_gas_price_wei = 5000000000
max_gas_limit = 500000
swap_gas_limit = 350000
approve_gas_limit = 70000
max_slippage_bps = 500
daily_loss_wei = 50000000000000000
verdict_sha256 = "1111111111111111111111111111111111111111111111111111111111111111"
checklist_sha256 = "2222222222222222222222222222222222222222222222222222222222222222"
"#;

    fn wallet() -> Wallet {
        Wallet::from_test_key([7; 32])
    }

    fn config() -> LiveConfig {
        LiveConfig::from_toml(&CONFIG.replace("WALLET", &wallet().address().to_lower_hex()))
            .unwrap()
    }

    fn approved(cfg: &LiveConfig) -> LiveConfig {
        let mut out = cfg.clone();
        out.gate_signature = approve(cfg, &wallet()).unwrap();
        out
    }

    #[test]
    fn shipped_config_is_disabled_and_refuses() {
        let text = include_str!("../../../config/live.toml");
        let cfg = LiveConfig::from_toml(text).unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.check_enabled().unwrap_err().code, "disabled");
        assert_eq!(
            (cfg.max_tax_bps, cfg.max_ttl_ms, cfg.confirm_blocks),
            (500, 60_000, 15)
        );
    }

    #[test]
    fn only_the_wallets_own_signature_over_this_config_approves_it() {
        let cfg = config();
        assert_eq!(cfg.check_enabled().unwrap_err().code, "disabled");
        assert!(approved(&cfg).check_enabled().is_ok());

        // the old unkeyed token (a hash anyone can compute) is not an approval
        let mut forged = cfg.clone();
        forged.gate_signature = hex::encode(cfg.gate_digest());
        assert_eq!(forged.check_enabled().unwrap_err().code, "disabled");
        // a signature by another key over the same digest is not either
        let mut other = cfg.clone();
        let (rs, odd) = Wallet::from_test_key([8; 32])
            .sign_digest(&eip191(&cfg.gate_digest()))
            .unwrap();
        other.gate_signature = format!("0x{}{:02x}", hex::encode(rs), 27 + u8::from(odd));
        assert_eq!(other.check_enabled().unwrap_err().code, "disabled");
        // and the wallet refuses to approve a config naming another wallet
        let mut elsewhere = cfg.clone();
        elsewhere.wallet_address = "0x1111111111111111111111111111111111111111".into();
        assert_eq!(approve(&elsewhere, &wallet()).unwrap_err().code, "wallet");
    }

    #[test]
    fn any_change_to_the_config_invalidates_the_approval() {
        let base = approved(&config());
        type Edit = fn(&mut LiveConfig);
        let edits: [(&str, Edit); 20] = [
            ("chain_id", |c| c.chain_id = 97),
            ("wallet", |c| {
                c.wallet_address = "0x1111111111111111111111111111111111111111".into()
            }),
            ("submission", |c| c.submission = Submission::Private),
            ("submit_url", |c| {
                c.submit_url = "https://other.example".into()
            }),
            ("read_urls", |c| {
                c.read_urls.push("https://read3.example".into())
            }),
            ("journal_dir", |c| c.journal_dir = "/tmp/elsewhere".into()),
            ("kill_switch_dir", |c| c.kill_switch_dir = "/tmp/k2".into()),
            ("spend", |c| c.max_spend_per_trade_wei += 1),
            ("balance", |c| c.max_wallet_balance_wei += 1),
            ("reserve", |c| c.gas_reserve_wei -= 1),
            ("gas price", |c| c.max_gas_price_wei += 1),
            ("gas limit", |c| c.max_gas_limit += 1),
            ("swap gas", |c| c.swap_gas_limit -= 1),
            ("approve gas", |c| c.approve_gas_limit -= 1),
            ("slippage", |c| c.max_slippage_bps += 1),
            ("tax", |c| c.max_tax_bps += 1),
            ("daily loss", |c| c.daily_loss_wei += 1),
            ("ttl", |c| c.max_ttl_ms += 1),
            ("verdict", |c| c.verdict_sha256 = "3".repeat(64)),
            ("checklist", |c| c.checklist_sha256 = "4".repeat(64)),
        ];
        for (name, edit) in edits {
            let mut c = base.clone();
            edit(&mut c);
            assert!(
                c.check_enabled().is_err(),
                "{name} did not invalidate the approval"
            );
        }
        let mut c = base.clone();
        c.confirm_blocks = 16;
        assert!(c.check_enabled().is_err(), "confirm_blocks");
        let mut c = base;
        c.enabled = false;
        assert!(c.check_enabled().is_err());
    }

    #[test]
    fn private_submission_to_a_public_read_host_is_refused() {
        let mut cfg = config();
        cfg.submission = Submission::Private;
        cfg.submit_url = "https://READ2.example/private".into();
        assert_eq!(cfg.validate().unwrap_err().code, "config");
        cfg.submit_url = "https://relay.example".into();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn missing_evidence_hashes_or_endpoints_are_refused() {
        let mut cfg = config();
        cfg.verdict_sha256 = String::new();
        assert_eq!(cfg.validate().unwrap_err().code, "config");
        let mut cfg = config();
        cfg.read_urls.clear();
        assert_eq!(cfg.validate().unwrap_err().code, "config");
        let mut cfg = config();
        cfg.daily_loss_wei = 0;
        assert_eq!(cfg.validate().unwrap_err().code, "config");
    }

    #[test]
    fn the_swap_gas_cap_leaves_room_for_a_cancel_bump() {
        for max in [1u64, 9, 10, 1_000_000_007, 5_000_000_000] {
            let mut cfg = config();
            cfg.max_gas_price_wei = max;
            let p = cfg.swap_gas_price_cap();
            // the cancel bids p + p/8 + 1, which must stay <= max
            assert!(p + p / 8 < u128::from(max), "max {max}: swap cap {p}");
        }
    }

    #[test]
    fn a_calldata_readback_that_differs_or_a_passed_deadline_is_refused() {
        let want = pancake::Decoded {
            amount: 10,
            min_out: 5,
            deadline_secs: 100,
        };
        assert!(cross_check(&want, &want, true, 99_000).is_ok());
        for got in [
            pancake::Decoded {
                amount: 11,
                ..want.clone()
            },
            pancake::Decoded {
                min_out: 4,
                ..want.clone()
            },
            pancake::Decoded {
                deadline_secs: 101,
                ..want.clone()
            },
        ] {
            assert_eq!(
                cross_check(&got, &want, true, 99_000).unwrap_err().code,
                "allowlist"
            );
        }
        assert_eq!(
            cross_check(&want, &want, true, 101_000).unwrap_err().code,
            "allowlist"
        );
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(LiveConfig::from_toml(&format!("{CONFIG}\nmax_spend_wei = 1")).is_err());
        assert!(LiveConfig::from_toml(&format!("{CONFIG}\ngate_token = \"x\"")).is_err());
    }
}

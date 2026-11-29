//! The only code in the workspace that can broadcast a transaction.
//!
//! [`Executor::start`] refuses unless the live configuration is enabled and gate-approved, the
//! decrypted wallet is the configured address, the chain is BSC (56) and the router and factory
//! bytecode are the pinned ones. [`Executor::submit`] then runs the send checklist, in this order:
//!
//! 1. buys only: the kill switch is clear;
//! 2. the risk decision is `approved` and is the decision for exactly this intent;
//! 3. the idempotency key is new, and no earlier transaction is unresolved;
//! 4. buys only: the UTC day's net BNB outflow in the journal plus this spend is within
//!    `daily_loss_wei`;
//! 5. preflight (`preflight::plan`): deadline and `max_ttl_ms`, token tax (the measured one when the
//!    order carries a snapshot), caps, gas price, balances, fresh reserves and the minimum output,
//!    allowance, allowlist and read-back over the final calldata;
//! 6. `prepared` is journaled; the nonce is taken from the chain and must be the journal's next;
//! 7. the transaction is signed, its signer recovered and compared with the wallet, and it is
//!    `eth_call`-simulated with exactly its own fields;
//! 8. `signed` (nonce, hash, raw bytes) is journaled and fsynced;
//! 9. buys only: the kill switch and the deadline are checked once more;
//! 10. broadcast once through the submission endpoint, and `submitted` (with `public` or
//!     `private`) is journaled. There is no other endpoint to fall back to.
//!
//! Any refusal before step 8 is journaled as `failed` with its reason and sends nothing. Every
//! reason has its URLs cut to scheme and host.

use std::fmt;

use bot_core::{OrderIntent, RiskDecision, Side, TokenSnapshot};
use exec::{Clock, KillSwitch};
use serde_json::{Value, json};

use crate::chain::{self, CallSpec, Rpc};
use crate::keystore::{Address, Wallet};
use crate::nonce::{Journal, JournalError, Record, State, intent_key};
use crate::pancake::{self, BSC_CHAIN_ID, Draft, Kind};
use crate::preflight::{self, LiveConfig, Refusal, Step, Submission};
use crate::reconcile::GRACE_MS;
use crate::tx::{LegacyTx, keccak};

/// What the executor needs to run one step of one intent.
pub struct Order<'a> {
    pub intent: &'a OrderIntent,
    pub decision: &'a RiskDecision,
    pub step: Step,
    /// The pair's latest token snapshot. A measured tax in it (worst of buy and sell) is used
    /// instead of `tax_bps`.
    pub snapshot: Option<&'a TokenSnapshot>,
    /// Token tax to assume when the snapshot measured none (the configured unknown default).
    pub tax_bps: u32,
}

impl Order<'_> {
    /// The measured tax when there is one, so a caller can never quote looser than measured.
    fn tax_bps(&self) -> u32 {
        let s = self.snapshot;
        s.and_then(|s| s.buy_tax_bps)
            .into_iter()
            .chain(s.and_then(|s| s.sell_tax_bps))
            .max()
            .unwrap_or(self.tax_bps)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    pub key: String,
    pub tx_hash: String,
    pub nonce: u64,
    pub mode: Submission,
}

#[derive(Debug)]
pub enum SubmitError {
    /// Nothing was sent.
    Refused(Refusal),
    /// The broadcast may or may not have reached the chain; the entry is `unknown` and only
    /// reconciliation resolves it. Never retry blindly.
    Uncertain {
        key: String,
        detail: String,
    },
    Journal(JournalError),
    Signing,
}

impl fmt::Display for SubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(r) => r.fmt(f),
            Self::Uncertain { key, detail } => {
                write!(
                    f,
                    "broadcast of {key} is uncertain ({detail}); reconcile before anything else"
                )
            }
            Self::Journal(e) => e.fmt(f),
            Self::Signing => write!(f, "signing failed"),
        }
    }
}

impl std::error::Error for SubmitError {}

impl From<JournalError> for SubmitError {
    fn from(e: JournalError) -> Self {
        Self::Journal(e)
    }
}

impl From<Refusal> for SubmitError {
    fn from(r: Refusal) -> Self {
        Self::Refused(r)
    }
}

/// Bytecode hashes the router and factory must have, as lowercase hex. Outside the `test-hooks`
/// feature only the mainnet pins exist.
#[derive(Debug, Clone)]
pub struct Anchors {
    router: String,
    factory: String,
}

impl Anchors {
    fn mainnet() -> Self {
        Self {
            router: pancake::ROUTER_CODE_HASH.to_owned(),
            factory: pancake::FACTORY_CODE_HASH.to_owned(),
        }
    }

    /// Other pins, for a test chain that is not BSC.
    #[cfg(feature = "test-hooks")]
    pub fn new(router: String, factory: String) -> Self {
        Self { router, factory }
    }
}

pub struct Executor<R, S, C> {
    cfg: LiveConfig,
    wallet: Wallet,
    reader: R,
    submitter: S,
    clock: C,
    kill: KillSwitch,
    journal: Journal,
}

fn intent_json(i: &OrderIntent) -> Value {
    json!({
        "side": match i.side { Side::Buy => "buy", Side::Sell => "sell" },
        "pair": i.pair, "token": i.token, "strategy": i.strategy,
        "strategy_version": i.strategy_version, "config_hash": i.config_hash,
        "input_cursor": {"available_at_ms": i.input_cursor.available_at_ms, "seq": i.input_cursor.seq},
        "expiry_ms": i.expiry_ms, "max_spend": i.max_spend.to_string(),
        "min_receive": i.min_receive.to_string(),
    })
}

fn is_already_known(e: &str) -> bool {
    let e = e.to_ascii_lowercase();
    ["already known", "known transaction", "already exists"]
        .iter()
        .any(|k| e.contains(k))
}

/// Error text fit for the journal: URLs cut to scheme and host, at most 300 characters.
fn short(s: &str) -> String {
    chain::redact_urls(s).chars().take(300).collect()
}

const DAY_MS: i64 = 86_400_000;

/// Net BNB that left the wallet through journaled transactions resolved since `since_ms`: buy
/// spends and gas, less sell proceeds. An open position counts as lost until it is sold.
fn net_outflow_since(journal: &Journal, since_ms: i64) -> u128 {
    let n = |v: &Value| v.as_str().and_then(|s| s.parse::<u128>().ok()).unwrap_or(0);
    let (mut out, mut back) = (0u128, 0u128);
    for e in journal.entries().filter(|e| e.at_ms >= since_ms) {
        let Some(fill) = &e.fill else { continue };
        out = out.saturating_add(n(&fill["gas_wei"]));
        if fill["success"] != true || e.step.as_deref() != Some("swap") {
            continue;
        }
        match e.intent.as_ref().and_then(|i| i["side"].as_str()) {
            Some("buy") => out = out.saturating_add(e.plan.as_ref().map_or(0, |p| n(&p["spend"]))),
            _ => back = back.saturating_add(n(&fill["bnb_out"])),
        }
    }
    out.saturating_sub(back)
}

impl<R: Rpc, S: Rpc, C: Clock> Executor<R, S, C> {
    /// Refuses to start unless everything the module doc lists holds.
    pub async fn start(
        cfg: LiveConfig,
        wallet: Wallet,
        reader: R,
        submitter: S,
        clock: C,
        kill: KillSwitch,
        journal: Journal,
    ) -> Result<Self, Refusal> {
        Self::start_inner(
            cfg,
            wallet,
            reader,
            submitter,
            clock,
            kill,
            journal,
            Anchors::mainnet(),
        )
        .await
    }

    /// [`Executor::start`] with other bytecode anchors, for tests whose chain is not BSC.
    #[cfg(feature = "test-hooks")]
    #[allow(clippy::too_many_arguments)]
    pub async fn start_with(
        cfg: LiveConfig,
        wallet: Wallet,
        reader: R,
        submitter: S,
        clock: C,
        kill: KillSwitch,
        journal: Journal,
        anchors: Anchors,
    ) -> Result<Self, Refusal> {
        Self::start_inner(
            cfg, wallet, reader, submitter, clock, kill, journal, anchors,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_inner(
        cfg: LiveConfig,
        wallet: Wallet,
        reader: R,
        submitter: S,
        clock: C,
        kill: KillSwitch,
        journal: Journal,
        anchors: Anchors,
    ) -> Result<Self, Refusal> {
        let configured = cfg.check_enabled()?;
        if configured != wallet.address() {
            return Err(Refusal::new(
                "wallet",
                "the decrypted key is not the wallet address in config/live.toml",
            ));
        }
        if journal.path().parent() != Some(cfg.journal_path()?.as_path())
            || kill.dir() != cfg.kill_switch_path()?.as_path()
        {
            return Err(Refusal::new(
                "config",
                "the journal or kill-switch directory is not the approved one",
            ));
        }
        let provider = |e: String| Refusal::new("provider", short(&e));
        for (name, id) in [
            ("read", chain::chain_id(&reader).await.map_err(provider)?),
            (
                "submission",
                chain::chain_id(&submitter).await.map_err(provider)?,
            ),
        ] {
            if id != BSC_CHAIN_ID {
                return Err(Refusal::new(
                    "chain",
                    format!("the {name} endpoint reports chain id {id}, not {BSC_CHAIN_ID}"),
                ));
            }
        }
        for (what, addr, want) in [
            ("router", pancake::router(), &anchors.router),
            ("factory", pancake::factory(), &anchors.factory),
        ] {
            let got = hex::encode(keccak(
                &chain::code(&reader, &addr).await.map_err(provider)?,
            ));
            if !got.eq_ignore_ascii_case(want) {
                return Err(Refusal::new(
                    "chain",
                    format!("the {what} bytecode is not the pinned one"),
                ));
            }
        }
        Ok(Self {
            cfg,
            wallet,
            reader,
            submitter,
            clock,
            kill,
            journal,
        })
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// For crash tests: [`Journal::crash_after`].
    #[cfg(feature = "test-hooks")]
    pub fn journal_mut(&mut self) -> &mut Journal {
        &mut self.journal
    }

    pub fn address(&self) -> Address {
        self.wallet.address()
    }

    /// Resolves unresolved journal entries against the chain. Never sends.
    pub async fn reconcile(
        &mut self,
    ) -> Result<Vec<crate::reconcile::Report>, crate::reconcile::ReconcileError> {
        let now = self.clock.now_ms();
        crate::reconcile::reconcile(
            &mut self.journal,
            &self.reader,
            &self.wallet.address(),
            &self.kill,
            self.cfg.confirm_blocks,
            now,
        )
        .await
    }

    /// Runs the send checklist for one step of `order.intent` and, if it all holds, broadcasts.
    pub async fn submit(&mut self, order: &Order<'_>) -> Result<Submitted, SubmitError> {
        let key = intent_key(order.intent, order.step.as_str());
        if let Some(e) = self.journal.get(&key) {
            return Err(
                Refusal::new("duplicate", format!("{key} is already {:?}", e.state)).into(),
            );
        }
        if let Some(e) = self.journal.open_entries().first() {
            return Err(Refusal::new(
                "busy",
                format!("{} is {:?}; reconcile first", e.key, e.state),
            )
            .into());
        }
        let now = self.clock.now_ms();
        let buy = order.intent.side == Side::Buy;
        let plan = match self.checks(order, buy, now).await {
            Ok(p) => p,
            Err(r) => return Err(self.refuse(&key, Some(order), r, now).await),
        };
        let mut rec = Record::new(&key, State::Prepared, now);
        rec.step = Some(order.step.as_str().to_owned());
        rec.intent = Some(intent_json(order.intent));
        rec.plan = Some(plan.expected.clone());
        rec.valid_until_ms = Some(plan.valid_until_ms);
        self.journal.append(rec)?;
        let nonce = match self.next_nonce().await {
            Ok(n) => n,
            Err(r) => return Err(self.refuse(&key, None, r, now).await),
        };
        self.broadcast(
            &key,
            &plan.draft,
            plan.gas_price,
            nonce,
            plan.valid_until_ms,
            buy,
        )
        .await
    }

    async fn checks(
        &self,
        order: &Order<'_>,
        buy: bool,
        now: i64,
    ) -> Result<preflight::Plan, Refusal> {
        if buy && self.kill.is_set() {
            return Err(Refusal::new(
                "kill_switch",
                "the kill switch is set; buys are stopped",
            ));
        }
        if !order.decision.approved {
            return Err(Refusal::new(
                "risk",
                format!("risk decision is not approved: {:?}", order.decision.reason),
            ));
        }
        if order.decision.intent != *order.intent {
            return Err(Refusal::new(
                "risk",
                "the risk decision was made for another intent",
            ));
        }
        if order
            .snapshot
            .is_some_and(|s| !s.token.eq_ignore_ascii_case(&order.intent.token))
        {
            return Err(Refusal::new("tax", "the snapshot is of another token"));
        }
        if buy {
            let day_start = now.saturating_sub(now.rem_euclid(DAY_MS));
            let lost = net_outflow_since(&self.journal, day_start);
            if lost.saturating_add(order.intent.max_spend.0) > u128::from(self.cfg.daily_loss_wei) {
                return Err(Refusal::new(
                    "daily_loss",
                    format!(
                        "today's net outflow {lost} plus this spend exceeds daily_loss_wei {}",
                        self.cfg.daily_loss_wei
                    ),
                ));
            }
        }
        preflight::plan(
            &self.cfg,
            &self.reader,
            &self.wallet.address(),
            order.intent,
            order.step,
            order.tax_bps(),
            now,
        )
        .await
    }

    /// Journals a refusal as `failed` and returns it. When the intent has no entry yet, the
    /// record carries the intent so the audit trail shows what was refused.
    async fn refuse(
        &mut self,
        key: &str,
        order: Option<&Order<'_>>,
        r: Refusal,
        now: i64,
    ) -> SubmitError {
        let mut rec = Record::new(key, State::Failed, now);
        rec.reason = Some(format!("{}: {}", r.code, short(&r.detail)));
        if let Some(o) = order {
            rec.step = Some(o.step.as_str().to_owned());
            rec.intent = Some(intent_json(o.intent));
        }
        match self.journal.append(rec) {
            Ok(()) => SubmitError::Refused(r),
            Err(e) => SubmitError::Journal(e),
        }
    }

    /// The chain's transaction count, accepted only when nothing foreign is pending and it is
    /// exactly the nonce after the last one the journal knows was mined: a node behind the
    /// journal, or a nonce used outside it, both refuse.
    async fn next_nonce(&self) -> Result<u64, Refusal> {
        let me = self.wallet.address();
        let provider = |e: String| Refusal::new("provider", e);
        let latest = chain::tx_count(&self.reader, &me, "latest")
            .await
            .map_err(provider)?;
        let pending = chain::tx_count(&self.reader, &me, "pending")
            .await
            .map_err(provider)?;
        if pending != latest {
            return Err(Refusal::new(
                "nonce",
                format!(
                    "{} transactions of this wallet are pending that the journal does not resolve",
                    pending.saturating_sub(latest)
                ),
            ));
        }
        if let Some(expected) = self
            .journal
            .highest_mined_nonce()
            .map(|n| n.saturating_add(1))
            && latest != expected
        {
            return Err(Refusal::new(
                "nonce",
                format!(
                    "the chain's transaction count is {latest}, the journal expects {expected}"
                ),
            ));
        }
        Ok(latest)
    }

    #[allow(clippy::too_many_arguments)]
    async fn broadcast(
        &mut self,
        key: &str,
        draft: &Draft,
        gas_price: u128,
        nonce: u64,
        valid_until_ms: i64,
        buy: bool,
    ) -> Result<Submitted, SubmitError> {
        let now = self.clock.now_ms();
        let tx = LegacyTx {
            nonce,
            gas_price,
            gas_limit: draft.gas_limit,
            to: draft.to,
            value: draft.value,
            data: draft.data.clone(),
            chain_id: self.cfg.chain_id,
        };
        let signed = tx.sign(&self.wallet).map_err(|_| SubmitError::Signing)?;
        let me = self.wallet.address();
        if signed.signer != Some(me) {
            let r = Refusal::new("signing", "the signature does not recover to the wallet");
            return Err(self.refuse(key, None, r, now).await);
        }
        let sim = chain::eth_call(
            &self.reader,
            &CallSpec {
                from: &me,
                to: &draft.to,
                value: draft.value,
                data: &draft.data,
                gas: draft.gas_limit,
                gas_price,
            },
        )
        .await;
        let sim_failed = match &sim {
            Err(e) => Some(format!("simulation failed: {e}")),
            // An ERC-20 `approve` that answers must answer true.
            Ok(out) if draft.kind == Kind::Approve && !out.is_empty() && out.last() != Some(&1) => {
                Some("simulation failed: approve returned false".to_owned())
            }
            Ok(_) => None,
        };
        if let Some(why) = sim_failed {
            return Err(self
                .refuse(key, None, Refusal::new("simulation", why), now)
                .await);
        }

        let hash = format!("0x{}", hex::encode(signed.hash));
        let mut rec = Record::new(key, State::Signed, now);
        rec.nonce = Some(nonce);
        rec.tx_hash = Some(hash.clone());
        rec.raw = Some(hex::encode(&signed.raw));
        rec.gas_price = Some(gas_price.to_string());
        rec.valid_until_ms = Some(valid_until_ms);
        self.journal.append(rec)?;

        let now = self.clock.now_ms();
        if buy && self.kill.is_set() {
            let r = Refusal::new("kill_switch", "the kill switch was set before sending");
            return Err(self.refuse(key, None, r, now).await);
        }
        if valid_until_ms.saturating_sub(now) < preflight::MIN_TTL_MS && draft.kind != Kind::Cancel
        {
            let r = Refusal::new("expired", "the intent expired before sending");
            return Err(self.refuse(key, None, r, now).await);
        }
        self.journal.checkpoint()?;

        let mode = self.cfg.submission;
        let outcome = chain::send_raw(&self.submitter, &signed.raw).await;
        let now = self.clock.now_ms();
        let unknown = match outcome {
            Ok(h) if h == hash => None,
            Ok(_) => Some("the node returned a different transaction hash".to_owned()),
            Err(e) if is_already_known(&e) => None,
            Err(e) => Some(short(&e)),
        };
        let mut rec = Record::new(
            key,
            unknown
                .as_ref()
                .map_or(State::Submitted, |_| State::Unknown),
            now,
        );
        match &unknown {
            None => rec.mode = Some(mode.as_str().to_owned()),
            Some(why) => rec.reason = Some(why.clone()),
        }
        self.journal.append(rec)?;
        match unknown {
            Some(detail) => Err(SubmitError::Uncertain {
                key: key.to_owned(),
                detail,
            }),
            None => Ok(Submitted {
                key: key.to_owned(),
                tx_hash: hash,
                nonce,
                mode,
            }),
        }
    }

    /// Replaces the transaction `key` that is still pending after its deadline with a zero-value
    /// transfer to the wallet itself at the same nonce, under the gas price cap. The original is
    /// recorded as `replaced` by the next reconciliation once the cancel is mined.
    pub async fn cancel(&mut self, key: &str) -> Result<Submitted, SubmitError> {
        let cancel_key = format!("{key}:cancel");
        if self.journal.get(&cancel_key).is_some() {
            return Err(Refusal::new("duplicate", format!("{key} already has a cancel")).into());
        }
        let now = self.clock.now_ms();
        let orig = self.journal.get(key).cloned();
        let (nonce, old_price) = match &orig {
            Some(e) if matches!(e.state, State::Signed | State::Submitted | State::Unknown) => (
                e.nonce.unwrap_or_default(),
                e.gas_price
                    .as_deref()
                    .and_then(|p| p.parse::<u128>().ok())
                    .unwrap_or_default(),
            ),
            _ => {
                return Err(Refusal::new(
                    "cancel",
                    "only a signed, submitted or unknown transaction can be cancelled",
                )
                .into());
            }
        };
        if orig
            .as_ref()
            .and_then(|e| e.valid_until_ms)
            .is_none_or(|v| now <= v.saturating_add(GRACE_MS))
        {
            return Err(
                Refusal::new("cancel", "the transaction is not past its deadline yet").into(),
            );
        }
        if self.journal.open_entries().iter().any(|e| e.key != key) {
            return Err(Refusal::new("busy", "another transaction is unresolved").into());
        }
        let me = self.wallet.address();
        let provider = |e: String| Refusal::new("provider", e);
        if chain::tx_count(&self.reader, &me, "latest")
            .await
            .map_err(provider)?
            > nonce
        {
            return Err(Refusal::new("cancel", "the nonce is already used; reconcile").into());
        }
        // Nodes demand about a 10% bump to replace; 12.5% plus one wei clears it.
        let bumped = old_price.saturating_add(old_price / 8).saturating_add(1);
        let price = bumped.max(chain::gas_price(&self.reader).await.map_err(provider)?);
        if price > u128::from(self.cfg.max_gas_price_wei) {
            return Err(Refusal::new(
                "gas",
                format!(
                    "replacement gas price {price} exceeds the cap {}",
                    self.cfg.max_gas_price_wei
                ),
            )
            .into());
        }
        if chain::balance(&self.reader, &me).await.map_err(provider)?
            < price.saturating_mul(u128::from(pancake::CANCEL_GAS))
        {
            return Err(Refusal::new("balance", "not enough BNB to pay for the cancel").into());
        }
        let draft = pancake::cancel(&me);
        pancake::check(&draft, &me, &me).map_err(|e| Refusal::new("allowlist", e))?;
        let mut rec = Record::new(&cancel_key, State::Prepared, now);
        rec.step = Some("cancel".to_owned());
        rec.reason = Some(format!("cancels {key}"));
        rec.valid_until_ms = Some(now);
        self.journal.append(rec)?;
        self.broadcast(&cancel_key, &draft, price, nonce, now, false)
            .await
    }
}

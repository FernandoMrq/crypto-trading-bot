//! Brings the journal in line with the chain after a restart or a send whose outcome was unknown.
//!
//! Recovery rules, per unresolved entry (it never sends and never re-signs). The endpoint must
//! report chain id 56 first. A receipt counts only when it is final: at or below the `finalized`
//! block and `confirm_blocks` deep; a receipt that is not final yet leaves the entry pending.
//!
//! - `prepared` (no nonce was ever taken): nothing was signed, so it fails as
//!   `crashed_before_signing`; the strategy must produce a new intent.
//! - a final receipt exists: `confirmed`, or `failed` with reason `reverted` when its status is 0.
//!   The receipt's logs become the actual fill, stored next to the expected plan.
//! - no final receipt, but the wallet's finalized transaction count passed the entry's nonce: if
//!   another journaled transaction at that nonce (a cancel) has a final receipt, the entry fails as
//!   `replaced` by it. Otherwise something outside the journal used the nonce: the entry stays
//!   open with reason `foreign_nonce_use` and the kill switch is set, for a person to look at.
//! - mined but not final (a receipt, or the latest count passed the nonce): pending.
//! - nonce still free: if the node still knows the hash it stays pending, reported as stuck once
//!   past its deadline (a person or `cryptobot live cancel` then decides); if not, it stays
//!   `unknown` until the deadline plus a grace has passed, because the raw bytes may still be
//!   gossiping, and then fails as `dropped`: past its deadline it can no longer execute.

use std::collections::BTreeMap;
use std::fmt;

use exec::KillSwitch;
use serde_json::{Value, json};

use crate::chain::{self, Receipt, Rpc};
use crate::keystore::Address;
use crate::nonce::{Journal, JournalError, Record, State};
use crate::pancake::{self, BSC_CHAIN_ID};
use crate::tx::keccak;

/// Reason on an entry whose nonce was used by a transaction the journal does not hold.
pub const FOREIGN: &str = "foreign_nonce_use";

/// Time past an intent's expiry before a transaction the node no longer knows counts as dropped.
pub const GRACE_MS: i64 = 120_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Confirmed,
    Reverted,
    Replaced(Option<String>),
    Dropped,
    /// Never signed.
    Abandoned,
    /// Waiting on the chain, inside its deadline.
    Pending,
    /// Still in the node's pool past its deadline.
    Stuck,
    /// Its nonce was used by a transaction outside the journal; kill switch set, entry open.
    ForeignNonceUse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub key: String,
    pub outcome: Outcome,
}

#[derive(Debug)]
pub enum ReconcileError {
    Journal(JournalError),
    Provider(String),
    /// The endpoint is not BSC; nothing was read or written.
    Chain(u64),
}

impl fmt::Display for ReconcileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Journal(e) => e.fmt(f),
            Self::Provider(e) => write!(
                f,
                "reconciliation stopped, the chain could not be read: {}",
                chain::redact_urls(e)
            ),
            Self::Chain(id) => write!(
                f,
                "reconciliation refused: the endpoint reports chain id {id}, not {BSC_CHAIN_ID}"
            ),
        }
    }
}

impl std::error::Error for ReconcileError {}

impl From<JournalError> for ReconcileError {
    fn from(e: JournalError) -> Self {
        Self::Journal(e)
    }
}

fn provider(e: String) -> ReconcileError {
    ReconcileError::Provider(e)
}

fn fill_json(e: &Record, r: &Receipt, wallet: &Address) -> Value {
    let transfer = keccak(b"Transfer(address,address,uint256)");
    let withdrawal = keccak(b"Withdrawal(address,uint256)");
    let token = e
        .plan
        .as_ref()
        .and_then(|p| p["token"].as_str())
        .and_then(|t| Address::from_hex(t).ok());
    let amount = |l: &chain::Log| -> u128 {
        <[u8; 32]>::try_from(l.data.as_slice())
            .ok()
            .and_then(|w| bot_core::Amount::from_be_bytes32(&w).ok())
            .map_or(0, |a| a.0)
    };
    let mut token_out = 0u128;
    let mut token_in = 0u128;
    let mut bnb_out = 0u128;
    for l in &r.logs {
        let party = |i: usize| {
            l.topics
                .get(i)
                .is_some_and(|t| t[12..] == wallet.as_bytes()[..])
        };
        if l.topics.first() == Some(&transfer) && token.is_some_and(|t| l.address == *t.as_bytes())
        {
            if party(2) {
                token_out += amount(l);
            }
            if party(1) {
                token_in += amount(l);
            }
        } else if l.topics.first() == Some(&withdrawal) && l.address == *pancake::wbnb().as_bytes()
        {
            bnb_out += amount(l);
        }
    }
    let price = r
        .effective_gas_price
        .or_else(|| e.gas_price.as_deref().and_then(|p| p.parse().ok()))
        .unwrap_or_default();
    json!({
        "block": r.block, "success": r.success, "gas_used": r.gas_used,
        "gas_wei": u128::from(r.gas_used).saturating_mul(price).to_string(),
        "token_out": token_out.to_string(), "token_in": token_in.to_string(),
        "bnb_out": bnb_out.to_string(),
    })
}

/// Where the chain stands, read once per reconciliation.
struct View {
    latest: u64,
    finalized: u64,
    confirm_blocks: u64,
}

/// The receipt of `hash` once it is final: at or below the finalized block and `confirm_blocks`
/// deep. `Ok(None)` with `seen` when a receipt exists but is not final yet.
async fn final_receipt(
    rpc: &impl Rpc,
    hash: &str,
    v: &View,
) -> Result<(Option<Receipt>, bool), ReconcileError> {
    Ok(match chain::receipt(rpc, hash).await.map_err(provider)? {
        Some(rc)
            if rc.block <= v.finalized && rc.block.saturating_add(v.confirm_blocks) <= v.latest =>
        {
            (Some(rc), true)
        }
        Some(_) => (None, true),
        None => (None, false),
    })
}

/// Resolves every open journal entry it can. Safe to run repeatedly; a chain read failure stops it
/// and leaves what is already recorded in place. The chain id is checked first, and only final
/// receipts and the finalized transaction count decide anything.
pub async fn reconcile(
    journal: &mut Journal,
    rpc: &impl Rpc,
    wallet: &Address,
    kill: &KillSwitch,
    confirm_blocks: u64,
    now_ms: i64,
) -> Result<Vec<Report>, ReconcileError> {
    let id = chain::chain_id(rpc).await.map_err(provider)?;
    if id != BSC_CHAIN_ID {
        return Err(ReconcileError::Chain(id));
    }
    let mut reports = Vec::new();
    let mut deferred = Vec::new();
    let open: Vec<Record> = journal.open_entries().into_iter().cloned().collect();
    if open.is_empty() {
        return Ok(reports);
    }
    let view = View {
        latest: chain::block_number(rpc, "latest").await.map_err(provider)?,
        finalized: chain::block_number(rpc, "finalized")
            .await
            .map_err(provider)?,
        confirm_blocks,
    };
    for e in open {
        let (Some(nonce), Some(hash)) = (e.nonce, e.tx_hash.clone()) else {
            let mut r = Record::new(&e.key, State::Failed, now_ms);
            r.reason = Some("crashed_before_signing".into());
            journal.append(r)?;
            reports.push(Report {
                key: e.key,
                outcome: Outcome::Abandoned,
            });
            continue;
        };
        match final_receipt(rpc, &hash, &view).await? {
            (None, seen) => deferred.push((e, nonce, hash, seen)),
            (Some(rc), _) => {
                let mut r = Record::new(
                    &e.key,
                    if rc.success {
                        State::Confirmed
                    } else {
                        State::Failed
                    },
                    now_ms,
                );
                r.fill = Some(fill_json(&e, &rc, wallet));
                if !rc.success {
                    r.reason = Some("reverted".into());
                }
                journal.append(r)?;
                let outcome = if rc.success {
                    Outcome::Confirmed
                } else {
                    Outcome::Reverted
                };
                reports.push(Report {
                    key: e.key,
                    outcome,
                });
            }
        }
    }
    if deferred.is_empty() {
        return Ok(reports);
    }
    let final_count = chain::tx_count(rpc, wallet, "finalized")
        .await
        .map_err(provider)?;
    let latest_count = chain::tx_count(rpc, wallet, "latest")
        .await
        .map_err(provider)?;
    for (e, nonce, hash, seen) in deferred {
        let late = e
            .valid_until_ms
            .is_some_and(|v| now_ms > v.saturating_add(GRACE_MS));
        let outcome = if final_count > nonce {
            // The nonce is final. Only a final receipt of another journaled transaction at the
            // same nonce proves a replacement; anything else is a nonce this journal never used.
            let siblings: Vec<(String, String)> = journal
                .entries()
                .filter(|o| o.key != e.key && o.nonce == Some(nonce))
                .filter_map(|o| Some((o.key.clone(), o.tx_hash.clone()?)))
                .collect();
            let mut by = None;
            for (key, h) in siblings {
                if final_receipt(rpc, &h, &view).await?.0.is_some() {
                    by = Some(key);
                    break;
                }
            }
            match by {
                Some(by) => {
                    let mut r = Record::new(&e.key, State::Failed, now_ms);
                    r.reason = Some("replaced".into());
                    r.replaced_by = Some(by.clone());
                    journal.append(r)?;
                    Outcome::Replaced(Some(by))
                }
                None => {
                    if e.reason.as_deref() != Some(FOREIGN) {
                        let mut r = Record::new(&e.key, e.state, now_ms);
                        r.reason = Some(FOREIGN.into());
                        journal.append(r)?;
                    }
                    kill.set(
                        now_ms,
                        &format!(
                            "nonce {nonce} was used by a transaction the journal does not hold"
                        ),
                    )
                    .map_err(|err| ReconcileError::Journal(err.into()))?;
                    Outcome::ForeignNonceUse
                }
            }
        } else if seen || latest_count > nonce {
            // mined but not final yet: wait, never guess
            Outcome::Pending
        } else if chain::knows_tx(rpc, &hash).await.map_err(provider)? {
            if e.state != State::Submitted {
                let mut r = Record::new(&e.key, State::Submitted, now_ms);
                r.reason = Some("found in the node's pool".into());
                journal.append(r)?;
            }
            if late {
                Outcome::Stuck
            } else {
                Outcome::Pending
            }
        } else if late {
            let mut r = Record::new(&e.key, State::Failed, now_ms);
            r.reason = Some("dropped".into());
            journal.append(r)?;
            Outcome::Dropped
        } else {
            Outcome::Pending
        };
        reports.push(Report {
            key: e.key,
            outcome,
        });
    }
    Ok(reports)
}

/// Token holdings implied by confirmed swaps: bought minus sold, from receipts only.
pub fn positions(journal: &Journal) -> BTreeMap<String, u128> {
    let mut book: BTreeMap<String, u128> = BTreeMap::new();
    // Nonce order is execution order; the journal's key order is not.
    let mut swaps: Vec<&Record> = journal
        .entries()
        .filter(|e| e.state == State::Confirmed && e.step.as_deref() == Some("swap"))
        .collect();
    swaps.sort_by_key(|e| e.nonce);
    for e in swaps {
        let (Some(fill), Some(plan), Some(intent)) = (&e.fill, &e.plan, &e.intent) else {
            continue;
        };
        let (Some(token), Some(side)) = (plan["token"].as_str(), intent["side"].as_str()) else {
            continue;
        };
        let n = |k: &str| {
            fill[k]
                .as_str()
                .and_then(|s| s.parse::<u128>().ok())
                .unwrap_or(0)
        };
        let held = book.entry(token.to_owned()).or_default();
        if side == "buy" {
            *held += n("token_out");
        } else {
            *held = held.saturating_sub(n("token_in"));
        }
    }
    book
}

/// A token whose on-chain balance differs from what the receipts imply. The chain is right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift {
    pub token: String,
    pub journal: u128,
    pub chain: u128,
}

pub async fn balance_drift(
    rpc: &impl Rpc,
    wallet: &Address,
    book: &BTreeMap<String, u128>,
) -> Result<Vec<Drift>, String> {
    let mut out = Vec::new();
    for (token, held) in book {
        let t = Address::from_hex(token).map_err(|_| "bad token in the journal".to_owned())?;
        let data = pancake::view_call(pancake::SEL_BALANCE_OF, &[wallet]);
        let word = chain::view(rpc, &t, &data).await?;
        let on_chain = <[u8; 32]>::try_from(word.as_slice())
            .ok()
            .and_then(|w| bot_core::Amount::from_be_bytes32(&w).ok())
            .map(|a| a.0)
            .ok_or("unexpected balanceOf answer")?;
        if on_chain != *held {
            out.push(Drift {
                token: token.clone(),
                journal: *held,
                chain: on_chain,
            });
        }
    }
    Ok(out)
}

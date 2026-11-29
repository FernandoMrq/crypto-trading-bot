//! Brings the journal in line with the chain after a restart or a send whose outcome was unknown.
//!
//! Recovery rules, per unresolved entry (it never sends and never re-signs):
//!
//! - `prepared` (no nonce was ever taken): nothing was signed, so it fails as
//!   `crashed_before_signing`; the strategy must produce a new intent.
//! - a receipt exists: `confirmed`, or `failed` with reason `reverted` when its status is 0. The
//!   receipt's logs become the actual fill, stored next to the expected plan.
//! - no receipt, but the wallet's transaction count passed the entry's nonce: another transaction
//!   used that nonce, so the entry fails as `replaced` (with `replaced_by` when it is journaled).
//! - no receipt, nonce still free: if the node still knows the hash it stays pending, reported as
//!   stuck once past its deadline (a person or `Executor::cancel` then decides); if not, it stays
//!   `unknown` until the deadline plus a grace has passed, because the raw bytes may still be
//!   gossiping, and then fails as `dropped`: past its deadline it can no longer execute.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{Value, json};

use crate::chain::{self, Receipt, Rpc};
use crate::keystore::Address;
use crate::nonce::{Journal, JournalError, Record, State};
use crate::pancake;
use crate::tx::keccak;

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
}

impl fmt::Display for ReconcileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Journal(e) => e.fmt(f),
            Self::Provider(e) => write!(
                f,
                "reconciliation stopped, the chain could not be read: {e}"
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
        "gas_wei": (u128::from(r.gas_used) * price).to_string(),
        "token_out": token_out.to_string(), "token_in": token_in.to_string(),
        "bnb_out": bnb_out.to_string(),
    })
}

/// Resolves every open journal entry it can. Safe to run repeatedly; a chain read failure stops it
/// and leaves what is already recorded in place.
pub async fn reconcile(
    journal: &mut Journal,
    rpc: &impl Rpc,
    wallet: &Address,
    now_ms: i64,
) -> Result<Vec<Report>, ReconcileError> {
    let mut reports = Vec::new();
    let mut deferred = Vec::new();
    let open: Vec<Record> = journal.open_entries().into_iter().cloned().collect();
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
        match chain::receipt(rpc, &hash).await.map_err(provider)? {
            Some(rc) => {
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
            None => deferred.push((e, nonce, hash)),
        }
    }
    if deferred.is_empty() {
        return Ok(reports);
    }
    let latest = chain::tx_count(rpc, wallet, "latest")
        .await
        .map_err(provider)?;
    for (e, nonce, hash) in deferred {
        let late = e.valid_until_ms.is_some_and(|v| now_ms > v + GRACE_MS);
        let outcome = if latest > nonce {
            let by = journal
                .entries()
                .find(|o| o.key != e.key && o.nonce == Some(nonce) && o.state == State::Confirmed)
                .map(|o| o.key.clone());
            let mut r = Record::new(&e.key, State::Failed, now_ms);
            r.reason = Some("replaced".into());
            r.replaced_by = by.clone();
            journal.append(r)?;
            Outcome::Replaced(by)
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

//! The run's `audit.jsonl`, read a few new lines at a time into positions, buy decisions and
//! closed trades, and `real.jsonl` beside it. Money stays in wei; positions use the bot's
//! own `PositionBook`, so costs split and round as they did in the run.

use std::collections::{BTreeMap, HashMap};
use std::io::{Error, ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bot_core::{Amount, Cursor, PositionBook};
use serde_json::Value;

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Sent, not settled yet.
    Waiting,
    Bought,
    /// Not sent: the risk rule or the simulator's reason, as written.
    Refused(String),
    /// Sent and not filled: the outcome as written.
    Failed(String),
}

/// Names one order in `timing` lines and in `real.jsonl`: its pair, whether it buys, and
/// the data instant and sequence it was decided at.
pub type OrderKey = (String, bool, i64, u64);

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub at_ms: i64,
    pub seq: u64,
    pub pair: String,
    pub token: String,
    /// The most the order could spend, in wei.
    pub spend: u128,
    pub chance: Option<f64>,
    pub expected_bnb: Option<f64>,
    /// The wall time of the strategy call that made the order; `None` when not recorded.
    pub think_us: Option<u64>,
    /// Whether the token tax was measured when this was decided.
    pub tax_measured: Option<bool>,
    pub verdict: Verdict,
}

impl Decision {
    pub fn key(&self) -> OrderKey {
        (self.pair.clone(), true, self.at_ms, self.seq)
    }
}

/// The start of the UTC day of `at_ms`.
pub fn day_of(at_ms: i64) -> i64 {
    at_ms.saturating_sub(at_ms.rem_euclid(DAY_MS))
}

/// One side of a trade.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Leg {
    pub at_ms: i64,
    pub block: u64,
    pub wei: u128,
    pub tokens: u128,
}

/// One order of a position, as the run recorded it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Order {
    pub buy: bool,
    /// The data instant and sequence it was decided at.
    pub cursor: (i64, u64),
    pub outcome: String,
    pub amount_in: u128,
    pub amount_out: u128,
    pub gas: u128,
    pub tax_bps: Option<u64>,
    pub min_receive: Option<u128>,
    pub think_us: Option<u64>,
}

/// What a position bought and what its buy was decided on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Position {
    /// Every order sent for it, failed ones included, oldest first.
    pub orders: Vec<Order>,
    /// The first buy's decision: when, and what the model said.
    pub decided_ms: i64,
    pub chance: Option<f64>,
    pub expected_bnb: Option<f64>,
    /// Whether the token tax was measured when the buy was decided.
    pub tax_measured: Option<bool>,
}

impl Position {
    fn total(&self, amount: impl Fn(&Order) -> u128) -> u128 {
        self.orders
            .iter()
            .fold(0, |sum: u128, o| sum.saturating_add(amount(o)))
    }

    /// Every buy's `amount_in`.
    pub fn spent(&self) -> u128 {
        self.total(|o| {
            if o.buy && o.outcome == "filled" {
                o.amount_in
            } else {
                0
            }
        })
    }

    /// Every sell's `amount_out`.
    pub fn received(&self) -> u128 {
        self.total(|o| {
            if !o.buy && o.outcome == "filled" {
                o.amount_out
            } else {
                0
            }
        })
    }

    /// Every gas payment, of failed orders too.
    pub fn fees(&self) -> u128 {
        self.total(|o| o.gas)
    }

    pub fn tokens_bought(&self) -> u128 {
        self.total(|o| {
            if o.buy && o.outcome == "filled" {
                o.amount_out
            } else {
                0
            }
        })
    }

    pub fn tokens_sold(&self) -> u128 {
        self.total(|o| {
            if !o.buy && o.outcome == "filled" {
                o.amount_in
            } else {
                0
            }
        })
    }

    /// What the real network would have done with the same orders.
    pub fn real(&self, pair: &str, log: &RealLog) -> Real {
        let find = |o: &Order| {
            let key = (pair.to_owned(), o.buy, o.cursor.0, o.cursor.1);
            log.get(&key).filter(|r| r.outcome != "unavailable")
        };
        let (mut spent, mut received, mut fees) = (0u128, 0u128, 0u128);
        let mut closed = false;
        for order in &self.orders {
            // Once the real network would have sold, later attempts would not exist.
            if closed || (!order.buy && spent == 0) {
                break;
            }
            let Some(real) = find(order) else {
                // The paper run never sent it, so there is nothing to measure.
                if order.outcome == "rejected" {
                    continue;
                }
                return Real::NotMeasured;
            };
            fees = fees.saturating_add(real.gas);
            match (order.buy, real.outcome.as_str()) {
                (true, "filled") => spent = spent.saturating_add(real.amount_in),
                (false, "filled") => {
                    received = real.amount_out;
                    closed = true;
                }
                (false, "rugged" | "unsellable") => closed = true,
                _ => {}
            }
        }
        let signed = |v: u128| i128::try_from(v).unwrap_or(i128::MAX);
        let wei = signed(received)
            .saturating_sub(signed(spent))
            .saturating_sub(signed(fees));
        match (spent, closed) {
            _ if self.orders.is_empty() => Real::NotMeasured,
            (0, _) => Real::NotBought { wei },
            (_, false) => Real::NotSold,
            _ => Real::Measured { wei },
        }
    }
}

/// The real network's answer for a whole trade.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Real {
    /// Some order of it has no answer.
    NotMeasured,
    /// The buy would not have executed; only its fee would have been paid.
    NotBought {
        wei: i128,
    },
    /// The buy would have executed and the sale would not.
    NotSold,
    Measured {
        wei: i128,
    },
}

/// One line of `real.jsonl`: one order, simulated on the real network.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RealOrder {
    pub outcome: String,
    pub amount_in: u128,
    pub amount_out: u128,
    pub gas: u128,
    pub tax_bps: Option<u64>,
    /// From the decision to the answer.
    pub delay_ms: Option<i64>,
}

pub type RealLog = BTreeMap<OrderKey, RealOrder>;

/// A run of weeks writes well under this.
const REAL_CAP: u64 = 16 << 20;

/// `real.jsonl` of a run folder; `None` when there is none, or it cannot be read. A line
/// that does not parse is left out, and the last answer for an order wins.
///
/// shortcut: only the shown run's folder is read; `cryptobot-paper-real` checks its own run.
pub fn read_real(path: &Path) -> Option<RealLog> {
    let bytes = exec::read_regular(path, REAL_CAP).ok()?;
    let parse = |line: &str| {
        let v: Value = serde_json::from_str(line).ok()?;
        if v["kind"].as_str()? != "real_order" {
            return None;
        }
        let amount = |key: &str| v[key].as_str()?.parse::<u128>().ok();
        let key = (
            v["pair"].as_str()?.to_owned(),
            v["side"].as_str()? == "buy",
            v["decision"]["available_at_ms"].as_i64()?,
            v["decision"]["seq"].as_u64()?,
        );
        let order = RealOrder {
            outcome: v["outcome"].as_str()?.to_owned(),
            amount_in: amount("amount_in").unwrap_or(0),
            amount_out: amount("amount_out").unwrap_or(0),
            gas: amount("gas_wei").unwrap_or(0),
            tax_bps: v["tax_bps"].as_u64(),
            delay_ms: v["delay_ms"].as_i64(),
        };
        Some((key, order))
    };
    Some(
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(parse)
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct Trade {
    pub pair: String,
    pub token: String,
    /// The first buy, with the totals of every buy.
    pub buy: Leg,
    /// The sell that closed the position; `wei` is zero when it was written off.
    pub sell: Leg,
    /// Proceeds minus cost minus every gas payment on this position.
    pub result_wei: i128,
    /// The closing sell's reason and outcome, as written.
    pub exit: String,
    pub outcome: String,
    pub position: Position,
}

/// A settled order that moved money or changed what is invested.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settled {
    /// When it was delivered.
    pub at_ms: i64,
    /// What it added to the result: proceeds minus the cost that left, minus gas.
    pub wei: i128,
    /// When its position was entered; its own time when it belongs to none.
    pub entry_ms: i64,
    /// What it added to the money invested in open positions; negative for a sale.
    pub cost: i128,
    pub gas: u128,
    pub order: OrderKey,
}

/// An open position.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Open {
    pub entry: Leg,
    /// Result so far: the fees paid and any part already sold.
    result: i128,
    pub position: Position,
}

/// What the run's first record says about it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunStart {
    pub strategy: String,
    pub strategy_version: String,
    /// `none` for rule-based strategies.
    pub model: String,
    pub risk_rule_version: String,
    /// First instant of the data it read.
    pub from_ms: i64,
    /// Wall clock when it started.
    pub started_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ledger {
    pub run: Option<RunStart>,
    /// Hash of the strategy's configuration, as written on its orders.
    pub config_hash: Option<String>,
    /// Data time of the newest record.
    pub last_ms: Option<i64>,
    pub book: PositionBook,
    /// Buy decisions, oldest first.
    pub decisions: Vec<Decision>,
    /// Closed trades, oldest first.
    pub trades: Vec<Trade>,
    /// Every settled order that moved money, in the order of the log.
    pub results: Vec<Settled>,
    /// Each open position, by pair.
    open: BTreeMap<String, Open>,
    /// Decision waiting for its fill, by pair and the cursor it was made on.
    waiting: HashMap<(String, i64, u64), usize>,
    /// `think_us` of the orders not yet filled.
    timing: HashMap<OrderKey, u64>,
}

impl Ledger {
    /// The entry of an open position.
    pub fn entry(&self, pair: &str) -> Option<Leg> {
        self.open.get(pair).map(|o| o.entry)
    }

    pub fn open(&self, pair: &str) -> Option<&Open> {
        self.open.get(pair)
    }

    /// The same run counting only what was entered from `since_ms` on: a position opened
    /// before it stays out however it ends. The second value is how many positions still
    /// open were left out.
    pub fn since(&self, since_ms: i64) -> (Ledger, usize) {
        let mut ledger = self.clone();
        ledger.waiting.clear();
        ledger.decisions.retain(|d| d.at_ms >= since_ms);
        ledger.trades.retain(|t| t.buy.at_ms >= since_ms);
        ledger.results.retain(|r| r.entry_ms >= since_ms);
        ledger.open.retain(|_, o| o.entry.at_ms >= since_ms);
        let before: Vec<String> = ledger
            .book
            .positions()
            .filter(|p| !ledger.open.contains_key(&p.pair))
            .map(|p| p.pair.clone())
            .collect();
        for pair in &before {
            ledger.book.write_off(pair);
        }
        (ledger, before.len())
    }

    /// As `PositionBook::realized_since`.
    pub fn result_since(&self, from_ms: i64) -> i128 {
        self.results
            .iter()
            .filter(|r| r.at_ms >= from_ms)
            .fold(0, |sum: i128, r| sum.saturating_add(r.wei))
    }

    /// Result of each UTC day with a settled order, by the day's start.
    pub fn by_day(&self) -> BTreeMap<i64, i128> {
        let mut days = BTreeMap::new();
        for r in &self.results {
            let total: &mut i128 = days.entry(day_of(r.at_ms)).or_insert(0);
            *total = total.saturating_add(r.wei);
        }
        days
    }

    /// Applies one complete line; a line that is not a known record changes nothing.
    pub fn apply(&mut self, line: &str) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        self.last_ms = self
            .last_ms
            .max(record["cursor"]["available_at_ms"].as_i64());
        if let (None, Some(hash)) = (&self.config_hash, record["intent"]["config_hash"].as_str()) {
            self.config_hash = Some(hash.to_owned());
        }
        match record["kind"].as_str() {
            // A run restarted into the same folder starts its book again.
            Some("run_start") => {
                *self = Ledger {
                    run: run_start(&record),
                    ..Ledger::default()
                };
            }
            Some("decision") => {
                self.decision(&record);
            }
            Some("fill") => {
                self.fill(&record);
            }
            Some("timing") => {
                self.thought(&record);
            }
            _ => {}
        }
    }

    fn thought(&mut self, record: &Value) -> Option<()> {
        let key = (
            record["pair"].as_str()?.to_owned(),
            record["side"].as_str()? == "buy",
            record["cursor"]["available_at_ms"].as_i64()?,
            record["cursor"]["seq"].as_u64()?,
        );
        self.timing.insert(key, record["think_us"].as_u64()?);
        Some(())
    }

    fn decision(&mut self, record: &Value) -> Option<()> {
        let intent = &record["intent"];
        if intent["side"].as_str()? != "buy" {
            return None;
        }
        let pair = intent["pair"].as_str()?;
        let at = &record["cursor"];
        let at_ms = at["available_at_ms"].as_i64()?;
        let reason = intent["reason"].as_str()?;
        let number = |key: &str| {
            reason
                .split_whitespace()
                .find_map(|word| word.strip_prefix(key)?.strip_prefix('='))
                .and_then(|v| v.parse::<f64>().ok())
        };
        let risk = &record["risk"];
        let tax_measured = risk["checks"].as_array().and_then(|checks| {
            checks.iter().find_map(|c| {
                let value = c["value"].as_str()?;
                value
                    .split_once("measured=")
                    .map(|(_, measured)| measured == "true")
            })
        });
        let verdict = if risk["approved"].as_bool()? {
            Verdict::Waiting
        } else {
            let rule = risk["reason"].as_str()?;
            let unmeasured = rule == "HighTax"
                && risk["checks"].as_array().is_some_and(|checks| {
                    checks.iter().any(|c| {
                        c["value"]
                            .as_str()
                            .is_some_and(|v| v.contains("measured=false"))
                    })
                });
            Verdict::Refused(if unmeasured {
                format!("{rule}:unmeasured")
            } else {
                rule.to_owned()
            })
        };
        let seq = at["seq"].as_u64()?;
        let key = (pair.to_owned(), at_ms, seq);
        self.waiting.insert(key, self.decisions.len());
        self.decisions.push(Decision {
            at_ms,
            seq,
            pair: pair.to_owned(),
            token: intent["token"].as_str().unwrap_or_default().to_owned(),
            spend: intent["max_spend"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            chance: number("probability"),
            expected_bnb: number("expected_value_bnb"),
            think_us: self
                .timing
                .get(&(pair.to_owned(), true, at_ms, seq))
                .copied(),
            tax_measured,
            verdict,
        });
        Some(())
    }

    fn fill(&mut self, record: &Value) -> Option<()> {
        let intent = &record["intent"];
        let side = intent["side"].as_str()?;
        let pair = intent["pair"].as_str()?;
        let token = intent["token"].as_str()?;
        let outcome = record["outcome"].as_str()?;
        let amount = |key: &str| record[key].as_str()?.parse::<u128>().ok();
        let (amount_in, amount_out) = (amount("amount_in")?, amount("amount_out")?);
        let gas = i128::try_from(amount("gas_wei")?).ok()?;
        let at = Cursor::new(
            record["cursor"]["available_at_ms"].as_i64()?,
            record["cursor"]["seq"].as_u64()?,
        );
        let block = record["executed_block"].as_u64().unwrap_or(0);
        let buy = side == "buy";
        let made_on = &intent["input_cursor"];
        let decided = (
            made_on["available_at_ms"]
                .as_i64()
                .unwrap_or(at.available_at_ms),
            made_on["seq"].as_u64().unwrap_or(at.seq),
        );
        let key: OrderKey = (pair.to_owned(), buy, decided.0, decided.1);
        let decision = if buy {
            self.waiting
                .remove(&(pair.to_owned(), decided.0, decided.1))
        } else {
            None
        };
        let order = Order {
            buy,
            cursor: decided,
            outcome: outcome.to_owned(),
            amount_in,
            amount_out,
            gas: u128::try_from(gas).unwrap_or(0),
            tax_bps: record["tax_bps_used"].as_u64(),
            min_receive: intent["min_receive"].as_str().and_then(|v| v.parse().ok()),
            think_us: self.timing.remove(&key),
        };
        let cost = |book: &PositionBook| book.position(pair).map_or(0, |p| p.cost.0);
        let before = cost(&self.book);
        let mut proceeds = 0;
        match (side, outcome) {
            ("buy", "filled") => {
                self.book.add_fill(
                    pair,
                    token,
                    Amount(amount_out),
                    Amount(amount_in),
                    block,
                    at,
                );
                let first = Leg {
                    at_ms: at.available_at_ms,
                    block,
                    ..Leg::default()
                };
                let new = !self.open.contains_key(pair);
                let open = self.open.entry(pair.to_owned()).or_default();
                if new {
                    open.entry = first;
                    open.position.decided_ms = decided.0;
                    if let Some(made) = decision.and_then(|i| self.decisions.get(i)) {
                        open.position.chance = made.chance;
                        open.position.expected_bnb = made.expected_bnb;
                        open.position.tax_measured = made.tax_measured;
                    }
                }
                open.entry.wei = open.entry.wei.saturating_add(amount_in);
                open.entry.tokens = open.entry.tokens.saturating_add(amount_out);
            }
            ("sell", "filled") => {
                self.book.reduce(pair, Amount(amount_in));
                proceeds = amount_out;
            }
            ("sell", "rugged" | "unsellable") => {
                self.book.write_off(pair);
            }
            _ => {}
        }
        // The formula of `sim`'s settlement: what came back, minus the cost that left the
        // position, minus gas.
        let after = cost(&self.book);
        let left = if buy { 0 } else { before.saturating_sub(after) };
        let signed = |v: u128| i128::try_from(v).unwrap_or(i128::MAX);
        let result = signed(proceeds)
            .saturating_sub(signed(left))
            .saturating_sub(gas);
        let invested = signed(after).saturating_sub(signed(before));
        let entry_ms = self
            .open
            .get(pair)
            .map_or(at.available_at_ms, |o| o.entry.at_ms);
        if result != 0 || invested != 0 {
            self.results.push(Settled {
                at_ms: at.available_at_ms,
                wei: result,
                entry_ms,
                cost: invested,
                gas: order.gas,
                order: key,
            });
        }
        if let Some(open) = self.open.get_mut(pair) {
            open.result = open.result.saturating_add(result);
            open.position.orders.push(order);
        }
        if side == "sell"
            && self.book.position(pair).is_none()
            && let Some(open) = self.open.remove(pair)
        {
            self.trades.push(Trade {
                pair: pair.to_owned(),
                token: token.to_owned(),
                buy: open.entry,
                sell: Leg {
                    at_ms: at.available_at_ms,
                    block,
                    wei: proceeds,
                    tokens: amount_in,
                },
                result_wei: open.result,
                exit: intent["reason"].as_str()?.to_owned(),
                outcome: outcome.to_owned(),
                position: open.position,
            });
        }
        if let Some(i) = decision {
            let decision = self.decisions.get_mut(i)?;
            decision.verdict = match outcome {
                "filled" => Verdict::Bought,
                // A refusal by the risk engine is already named by its decision.
                "rejected" if matches!(decision.verdict, Verdict::Refused(_)) => return Some(()),
                "rejected" => Verdict::Refused(record["detail"].as_str()?.to_owned()),
                other => Verdict::Failed(other.to_owned()),
            };
        }
        Some(())
    }
}

fn run_start(record: &Value) -> Option<RunStart> {
    let text = |key: &str| record[key].as_str().map(str::to_owned);
    Some(RunStart {
        strategy: text("strategy")?,
        strategy_version: text("strategy_version")?,
        model: text("model").unwrap_or_else(|| "none".to_owned()),
        risk_rule_version: text("risk_rule_version")?,
        from_ms: record["from_ms"].as_i64()?,
        started_ms: record["started_ms"].as_i64()?,
    })
}

/// What one call reads at most. A run of several days writes well under a megabyte.
const CALL_CAP: u64 = 32 << 20;

/// Where the reading of one audit file stopped.
#[derive(Default)]
pub struct AuditTail {
    path: PathBuf,
    inode: u64,
    offset: u64,
    ledger: Arc<Ledger>,
    /// The file's length when a line with no end was found in it: it is not read again.
    endless: Option<u64>,
}

impl AuditTail {
    /// Reads what `path` gained since the last call. Another path, a replaced file or a
    /// shorter one starts over; a half-written last line waits for the next call. At most
    /// `CALL_CAP` bytes are read, and a line longer than that makes the file unreadable.
    pub fn read(&mut self, path: &Path) -> std::io::Result<Arc<Ledger>> {
        let mut file = exec::open_regular(path)?;
        let meta = file.metadata()?;
        let shortest = self.offset.max(self.endless.unwrap_or(0));
        if path != self.path || meta.ino() != self.inode || meta.len() < shortest {
            *self = AuditTail {
                path: path.to_owned(),
                inode: meta.ino(),
                ..AuditTail::default()
            };
        }
        let endless = || Error::new(ErrorKind::InvalidData, "a line with no end");
        if self.endless.is_some() {
            return Err(endless());
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut new = Vec::new();
        file.take(CALL_CAP).read_to_end(&mut new)?;
        if let Some(end) = new.iter().rposition(|b| *b == b'\n') {
            let ledger = Arc::make_mut(&mut self.ledger);
            for line in String::from_utf8_lossy(&new[..end]).lines() {
                ledger.apply(line);
            }
            self.offset += end as u64 + 1;
        } else if new.len() as u64 == CALL_CAP {
            self.endless = Some(meta.len());
            return Err(endless());
        }
        Ok(Arc::clone(&self.ledger))
    }
}

#[cfg(test)]
pub mod tests {
    #![allow(clippy::unwrap_used)]
    use std::fs::File;
    use std::io::Write;

    use super::*;

    /// A finished `filtered_new_pair` run, as the bot wrote it, with the total and day of
    /// its `status.json`.
    pub const FIXTURE: &str = include_str!("../tests/fixtures/audit.jsonl");
    pub const FIXTURE_TODAY_WEI: i128 = 5_712_459_076_920_029;
    pub const FIXTURE_DAY_START: i64 = 1_795_996_800_000;

    /// A settlement of its own: it moves money and nothing else.
    pub fn settled(at_ms: i64, wei: i128) -> Settled {
        Settled {
            at_ms,
            wei,
            entry_ms: at_ms,
            ..Settled::default()
        }
    }

    pub fn fixture() -> Ledger {
        let mut ledger = Ledger::default();
        FIXTURE.lines().for_each(|line| ledger.apply(line));
        ledger
    }

    #[test]
    fn the_day_total_of_a_recorded_run_is_the_one_in_its_status() {
        let ledger = fixture();

        assert_eq!(ledger.result_since(FIXTURE_DAY_START), FIXTURE_TODAY_WEI);
        assert_eq!(
            ledger.by_day().get(&FIXTURE_DAY_START),
            Some(&FIXTURE_TODAY_WEI)
        );
        assert!(!ledger.trades.is_empty() && ledger.book.positions().next().is_none());
        // Every buy was settled, so the trades and the failed buys add up to the total.
        let trades: i128 = ledger.trades.iter().map(|t| t.result_wei).sum();
        assert_eq!(trades, ledger.result_since(0));
    }

    fn intent(side: &str, at: i64, reason: &str) -> String {
        format!(
            r#"{{"side":"{side}","pair":"0xp","token":"0xt","reason":"{reason}","input_cursor":{{"available_at_ms":{at},"seq":1}}}}"#
        )
    }

    fn decision(at: i64, rule: Option<&str>) -> String {
        let risk = rule.map_or_else(
            || r#"{"approved":true,"reason":null,"checks":[]}"#.to_owned(),
            |r| {
                format!(
                    r#"{{"approved":false,"reason":"{r}","checks":[{{"value":"1000 measured=false"}}]}}"#
                )
            },
        );
        format!(
            r#"{{"kind":"decision","cursor":{{"available_at_ms":{at},"seq":1}},"intent":{},"risk":{risk}}}"#,
            intent("buy", at, "m probability=0.8 expected_value_bnb=0.001")
        )
    }

    fn fill(side: &str, at: i64, outcome: &str, amounts: (u64, u64, u64)) -> String {
        let (amount_in, amount_out, gas) = amounts;
        format!(
            r#"{{"kind":"fill","cursor":{{"available_at_ms":{},"seq":1}},"intent":{},"outcome":"{outcome}","detail":"unknown pair","executed_block":7,"amount_in":"{amount_in}","amount_out":"{amount_out}","gas_wei":"{gas}"}}"#,
            at + 5,
            intent(side, at, "exit:stop_loss")
        )
    }

    #[test]
    fn refusals_failures_and_a_write_off_are_told_apart() {
        let lines = [
            decision(10, Some("HighTax")),
            fill("buy", 10, "rejected", (0, 0, 0)),
            decision(20, None),
            fill("buy", 20, "rejected", (0, 0, 0)),
            decision(30, None),
            fill("buy", 30, "failed_slippage", (100, 0, 3)),
            decision(40, None),
            fill("buy", 40, "filled", (100, 50, 3)),
            // A reverted sell costs gas and keeps the position.
            fill("sell", 50, "failed_slippage", (50, 0, 2)),
            fill("sell", 60, "unsellable", (50, 0, 2)),
            decision(DAY_MS, None),
        ];
        let mut ledger = Ledger::default();
        lines.iter().for_each(|line| ledger.apply(line));

        let verdicts: Vec<&Verdict> = ledger.decisions.iter().map(|d| &d.verdict).collect();
        assert_eq!(
            verdicts,
            [
                &Verdict::Refused("HighTax:unmeasured".into()),
                &Verdict::Refused("unknown pair".into()),
                &Verdict::Failed("failed_slippage".into()),
                &Verdict::Bought,
                &Verdict::Waiting,
            ]
        );
        assert_eq!(ledger.decisions[3].chance, Some(0.8));
        assert_eq!(ledger.decisions[3].expected_bnb, Some(0.001));
        // -3 (failed buy) - 3 - 2 - 2 - 100: the failed buy's gas is in no trade.
        assert_eq!(ledger.result_since(0), -110);
        let [trade] = &ledger.trades[..] else {
            panic!("one trade, got {:?}", ledger.trades);
        };
        assert_eq!(
            (trade.result_wei, trade.outcome.as_str(), trade.sell.wei),
            (-107, "unsellable", 0)
        );
    }

    fn timing(side: &str, at: i64, think_us: u64) -> String {
        format!(
            r#"{{"kind":"timing","mode":"paper","cursor":{{"available_at_ms":{at},"seq":1}},"pair":"0xp","side":"{side}","think_us":{think_us}}}"#
        )
    }

    /// A buy, a reverted sale, a partial sale and the one that closes the position.
    fn sold_in_parts() -> Ledger {
        let lines = [
            timing("buy", 40, 350),
            decision(40, None),
            fill("buy", 40, "filled", (100, 50, 3)),
            fill("sell", 50, "failed_slippage", (50, 0, 2)),
            fill("sell", 60, "filled", (20, 40, 2)),
            timing("sell", 70, 900),
            fill("sell", 70, "filled", (30, 90, 2)),
        ];
        let mut ledger = Ledger::default();
        lines.iter().for_each(|line| ledger.apply(line));
        ledger
    }

    #[test]
    fn a_trade_keeps_every_gas_payment_and_adds_up_to_its_result() {
        let ledger = sold_in_parts();
        let trade = &ledger.trades[0];
        let p = &trade.position;

        assert_eq!((p.spent(), p.received(), p.fees()), (100, 130, 9));
        assert_eq!(trade.result_wei, 130 - 100 - 9);
        assert_eq!((p.tokens_bought(), p.tokens_sold()), (50, 50));
        assert_eq!(p.chance, Some(0.8));
        // The fixture's run adds up the same way.
        for t in &fixture().trades {
            let p = &t.position;
            let of = |v: u128| i128::try_from(v).unwrap();
            assert_eq!(
                of(p.received()) - of(p.spent()) - of(p.fees()),
                t.result_wei
            );
        }
    }

    #[test]
    fn thinking_time_comes_from_the_timing_line_of_the_same_order() {
        let ledger = sold_in_parts();
        let think: Vec<_> = ledger.trades[0]
            .position
            .orders
            .iter()
            .map(|o| o.think_us)
            .collect();

        assert_eq!(think, [Some(350), None, None, Some(900)]);
        assert_eq!(ledger.decisions[0].think_us, Some(350));
        // A run written before the line existed measured nothing.
        assert_eq!(fixture().decisions[0].think_us, None);
    }

    /// The real check's answer to the order decided at `at`.
    fn answer(side: &str, at: i64, outcome: &str, amounts: (u64, u64, u64)) -> String {
        let (amount_in, amount_out, gas) = amounts;
        format!(
            r#"{{"kind":"real_order","side":"{side}","pair":"0xp","decision":{{"available_at_ms":{at},"seq":1}},"outcome":"{outcome}","amount_in":"{amount_in}","amount_out":"{amount_out}","gas_wei":"{gas}","tax_bps":null,"delay_ms":900}}"#
        )
    }

    #[test]
    fn the_real_result_is_measured_only_when_every_order_of_the_trade_is() {
        let ledger = sold_in_parts();
        let trade = &ledger.trades[0];
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("real.jsonl");
        assert_eq!(read_real(&path), None);
        let real = |lines: &[String]| {
            std::fs::write(&path, format!("{}\n{{\"kind", lines.join("\n"))).unwrap();
            trade.position.real("0xp", &read_real(&path).unwrap())
        };
        let buy = answer("buy", 40, "filled", (100, 49, 4));

        // Real would have sold at the first try: the later attempts would not exist.
        let sold = answer("sell", 50, "filled", (49, 120, 5));
        assert_eq!(
            real(&[buy.clone(), sold]),
            Real::Measured { wei: 120 - 100 - 9 }
        );
        let lost = answer("sell", 50, "rugged", (49, 0, 5));
        assert_eq!(real(&[buy.clone(), lost]), Real::Measured { wei: -109 });
        let missed = answer("buy", 40, "failed_slippage", (100, 0, 4));
        assert_eq!(real(&[missed]), Real::NotBought { wei: -4 });
        let stuck = [50, 60, 70].map(|at| answer("sell", at, "failed_slippage", (49, 0, 1)));
        let mut lines = vec![buy.clone()];
        lines.extend(stuck);
        assert_eq!(real(&lines), Real::NotSold);
        // No answer, and an answer that says the node failed, are the same: not measured.
        assert_eq!(real(std::slice::from_ref(&buy)), Real::NotMeasured);
        let failed = answer("sell", 50, "unavailable", (0, 0, 0));
        assert_eq!(real(&[buy, failed]), Real::NotMeasured);
    }

    #[test]
    fn absurd_times_and_amounts_in_a_log_do_not_panic() {
        let huge = u64::MAX;
        let lines = [
            decision(i64::MIN, None),
            fill("buy", i64::MIN, "filled", (huge, huge, huge)),
            decision(1, None),
            fill("buy", 1, "filled", (huge, huge, huge)),
            fill("sell", 2, "filled", (huge, huge, huge)),
        ];
        let mut ledger = Ledger::default();
        lines.iter().for_each(|line| ledger.apply(line));

        ledger.result_since(i64::MIN);
        ledger.by_day();
    }

    #[test]
    fn a_line_with_no_end_makes_the_log_unreadable_until_it_is_replaced() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("audit.jsonl");
        // Sparse: zeros, and not one newline.
        File::create(&path).unwrap().set_len(CALL_CAP + 1).unwrap();
        let mut tail = AuditTail::default();

        assert!(tail.read(&path).is_err());
        assert_eq!((tail.endless, tail.offset), (Some(CALL_CAP + 1), 0));
        // Not read again: even a newline written into it, at the same length, is not seen.
        let mut file = File::options().write(true).open(&path).unwrap();
        file.write_all(b"\n").unwrap();
        assert!(tail.read(&path).is_err());

        std::fs::write(&path, format!("{}\n", decision(1, None))).unwrap();
        assert_eq!(tail.read(&path).unwrap().decisions.len(), 1);
    }

    #[test]
    fn only_new_complete_lines_are_read_and_a_replaced_file_starts_over() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("audit.jsonl");
        let mut tail = AuditTail::default();
        assert!(tail.read(&path).is_err());

        let (head, rest) = FIXTURE.split_at(FIXTURE.len() / 2);
        std::fs::write(&path, head).unwrap();
        let first = tail.read(&path).unwrap();
        assert!(!head.ends_with('\n'), "the cut must fall inside a line");
        let mut file = File::options().append(true).open(&path).unwrap();
        file.write_all(rest.as_bytes()).unwrap();
        let all = tail.read(&path).unwrap();

        assert!(first.results.len() < all.results.len());
        assert_eq!(*all, fixture());
        assert_eq!(
            *tail.read(&path).unwrap(),
            fixture(),
            "nothing is read twice"
        );

        // Another file under the same name, shorter or not.
        let other = dir.path().join("new.jsonl");
        std::fs::write(&other, format!("{}\n", decision(1, None))).unwrap();
        std::fs::rename(&other, &path).unwrap();
        let replaced = tail.read(&path).unwrap();
        assert_eq!((replaced.decisions.len(), replaced.results.len()), (1, 0));
    }
}

//! Reproducible replay reports: one directory per run, the same bytes for the same inputs.
//!
//! A report describes what a strategy would have done on stored history, with the fill
//! model's costs. It says nothing about the future. Amounts are integer wei strings with a
//! BNB decimal beside them; the headline is the net result after gas, fees and tax, with
//! open positions valued pessimistically.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use bot_core::{
    Amount, ContextConfig, Cursor, Event, EventFeed, FeedError, KLINE_PAIR_PREFIX, PairEventKind,
    Sellable, Side, Strategy, amount_out,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use store::Store;

use crate::holdout::{Holdout, HoldoutError, format_time_ms};
use crate::{
    ApproveAll, Approver, Outcome, Progress, ReplayFeed, ReplayOptions, Report, RiskApprover,
    SimConfig, SimError, risk_config_from_toml, run,
};

const DAY_MS: i64 = 86_400_000;
const WEI_PER_BNB: u128 = 1_000_000_000_000_000_000;
/// PancakeSwap V2 fee on the input, in bps and as the part of a sell's output.
const DEX_FEE_BPS: u128 = 25;
const SWEEP_LATENCIES: [u64; 4] = [2, 4, 8, 20];
const SWEEP_SLIPPAGES_BPS: [u32; 3] = [500, 1500, 3000];
const KLINE_DECIMALS: u8 = 8;
const DISCLAIMER: &str = "Result of replaying stored history through a cost model. \
It is not a forecast and says nothing about future results.";
const NO_RISK_LABEL: &str = "DIAGNOSTIC ONLY: the risk engine was replaced by ApproveAll. \
Not a tradable result; it shows how a strategy ranks opportunities, not what could be bought.";
const KLINE_LABEL: &str = "Engine sanity check on bar closes with a fixed cost per side. \
Not a tradable result: the fill model prices AMM pairs, not an exchange.";

/// A strategy ready to run, with what a report needs to know about it.
pub struct StrategyBuild {
    pub strategy: Box<dyn Strategy>,
    pub config_hash: String,
    /// Fixed cost per side charged on kline round trips; unused by AMM strategies.
    pub kline_cost_bps: u32,
}

/// Builds a strategy; the argument overrides its slippage cap (used by the sweep).
pub type StrategyFactory<'a> = dyn Fn(Option<u32>) -> Result<StrategyBuild, String> + 'a;

/// Consecutive windows: `window_days` of history before each test portion (the span a
/// fitted strategy would learn from; the baselines have nothing to fit and are replayed
/// on the test portion only), then `step_days` of test, and the next window starts one
/// step later. Test portions never overlap. There is no random split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalkForward {
    pub window_days: u32,
    pub step_days: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub train: (i64, i64),
    pub test: (i64, i64),
}

impl WalkForward {
    /// Windows whose test portion ends at or before `to_ms`, oldest first.
    pub fn windows(&self, from_ms: i64, to_ms: i64) -> Vec<Window> {
        let (window, step) = (
            i64::from(self.window_days) * DAY_MS,
            i64::from(self.step_days) * DAY_MS,
        );
        if window <= 0 || step <= 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut start = from_ms;
        while start + window + step <= to_ms {
            out.push(Window {
                train: (start, start + window),
                test: (start + window, start + window + step),
            });
            start += step;
        }
        out
    }
}

pub struct ReplayRequest<'a> {
    pub store: &'a Store,
    pub factory: &'a StrategyFactory<'a>,
    pub sim_toml: &'a str,
    pub risk_toml: &'a str,
    pub holdout_toml: &'a str,
    /// Replayed range, half-open: rows available in `[from_ms, to_ms)`.
    pub from_ms: i64,
    pub to_ms: i64,
    /// Recorded in `run.json`; the replay itself has no randomness.
    pub seed: u64,
    pub latency_blocks: Option<u64>,
    pub unlock_holdout: bool,
    pub sweep: bool,
    pub walk_forward: Option<WalkForward>,
    /// Replace the risk engine with `ApproveAll`. Only to see how a strategy ranks
    /// opportunities when the risk limits reject everything; the run says so everywhere
    /// and is not a tradable result.
    pub diagnostic_no_risk: bool,
    /// Where `runs/<id>/` and `holdout-access.log` go.
    pub runs_dir: &'a Path,
    /// Wall clock, for the holdout log only.
    pub now_ms: i64,
    /// Told of every simulated hour; changes nothing in the run.
    pub progress: Option<&'a Progress>,
}

#[derive(Debug)]
pub enum ReportError {
    Holdout(HoldoutError),
    Config(String),
    Sim(SimError),
    Io(String),
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReportError::Holdout(e) => write!(f, "{e}"),
            ReportError::Config(e) => write!(f, "{e}"),
            ReportError::Sim(e) => write!(f, "replay failed: {e}"),
            ReportError::Io(e) => write!(f, "cannot write the run: {e}"),
        }
    }
}

impl std::error::Error for ReportError {}

impl From<HoldoutError> for ReportError {
    fn from(e: HoldoutError) -> Self {
        ReportError::Holdout(e)
    }
}

impl From<SimError> for ReportError {
    fn from(e: SimError) -> Self {
        ReportError::Sim(e)
    }
}

impl From<std::io::Error> for ReportError {
    fn from(e: std::io::Error) -> Self {
        ReportError::Io(e.to_string())
    }
}

impl From<serde_json::Error> for ReportError {
    fn from(e: serde_json::Error) -> Self {
        ReportError::Io(e.to_string())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Money {
    pub wei: String,
    pub bnb: String,
}

pub fn money(wei: i128) -> Money {
    let abs = wei.unsigned_abs();
    let sign = if wei < 0 { "-" } else { "" };
    Money {
        wei: wei.to_string(),
        bnb: format!("{sign}{}.{:018}", abs / WEI_PER_BNB, abs % WEI_PER_BNB),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RangeOut {
    pub from_ms: i64,
    pub to_ms: i64,
    pub from: String,
    pub to: String,
}

impl RangeOut {
    fn new(from_ms: i64, to_ms: i64) -> Self {
        Self {
            from_ms,
            to_ms,
            from: format_time_ms(from_ms),
            to: format_time_ms(to_ms),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenPositions {
    pub count: u64,
    pub cost: Money,
    /// Value if every open position were sold at the last reserves seen (no tax, no gas).
    pub marked_at_reserves: Money,
    /// The pessimistic mark.
    pub marked_at_zero: Money,
    /// What the headline uses: last reserves for tokens with a `Yes` sellability snapshot,
    /// zero for the rest.
    pub marked_headline: Money,
    pub pending_orders_unsettled: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GapReport {
    /// Any gap was delivered during the run: the data had holes.
    pub flagged: bool,
    pub gaps_delivered: u64,
    /// Union of the gap spans inside the range.
    pub total_gap_ms: i64,
    pub tables: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metrics {
    pub disclaimer: &'static str,
    /// `amm_replay` or `kline_engine_check`.
    pub kind: &'static str,
    pub label: &'static str,
    pub range: RangeOut,
    /// Headline: realized result after gas, minus the cost of open positions, plus their
    /// headline mark.
    pub net_result: Money,
    pub net_result_marked_at_reserves: Money,
    pub net_result_marked_at_zero: Money,
    /// Net result before gas and the estimated fees and tax; never the headline.
    pub gross_result: Money,
    /// Closed positions only, after gas.
    pub realized_result: Money,
    /// Peak-to-trough of the realized equity curve (open positions excluded).
    pub max_drawdown: Money,
    /// Filled orders: buys plus sells.
    pub trade_count: u64,
    pub closed_trades: u64,
    pub winning_trades: u64,
    /// Winning share of closed trades; null when none closed.
    pub win_rate: Option<String>,
    pub gas: Money,
    /// Estimated: 0.25% PancakeSwap fee on each filled order.
    pub dex_fee_estimate: Money,
    /// Estimated: token transfer tax on each filled order, from the tax the fill used.
    pub token_tax_estimate: Money,
    /// Reverted transactions (slippage floor or expiry): gas paid, nothing else changed.
    pub failed_transactions: u64,
    pub unsellable_or_rugged_positions: u64,
    pub unsellable_or_rugged_loss: Money,
    /// Quote spent on filled buys plus quote received from filled sells.
    pub turnover: Money,
    pub intents: u64,
    /// Intents that never reached the chain, by reason.
    pub rejected_orders: BTreeMap<String, u64>,
    pub open_positions: OpenPositions,
    pub gaps: GapReport,
}

/// One row of `trades.csv`.
#[derive(Debug, Clone)]
struct Row {
    time_ms: i64,
    side: &'static str,
    pair: String,
    token: String,
    outcome: String,
    reason: String,
    amount_in: u128,
    amount_out: u128,
    gas: u128,
    tax_bps: u32,
    pnl: i128,
    decided_block: Option<u64>,
    executed_block: Option<u64>,
}

#[derive(Default)]
struct Tally {
    rows: Vec<Row>,
    equity: Vec<(i64, i128)>,
    realized: i128,
    peak: i128,
    max_drawdown: i128,
    trades_filled: u64,
    closed: u64,
    wins: u64,
    gas: u128,
    dex_fee: u128,
    token_tax: u128,
    failed: u64,
    lost_count: u64,
    lost_wei: u128,
    turnover: u128,
    rejected: BTreeMap<String, u64>,
}

impl Tally {
    fn book(&mut self, row: Row) {
        self.realized += row.pnl;
        self.peak = self.peak.max(self.realized);
        self.max_drawdown = self.max_drawdown.max(self.peak - self.realized);
        self.gas += row.gas;
        self.equity.push((row.time_ms, self.realized));
        self.rows.push(row);
    }

    fn close(&mut self, won: bool) {
        self.closed += 1;
        self.wins += u64::from(won);
    }
}

fn signed(v: u128) -> i128 {
    i128::try_from(v).unwrap_or(i128::MAX)
}

/// Fills of AMM pairs into rows, gas, costs and the realized equity curve. A private
/// `PositionBook` replays the fills to learn the cost each sell or write-off closed.
fn tally_fills(report: &Report) -> Tally {
    let mut t = Tally::default();
    let mut book = bot_core::PositionBook::default();
    let held = |b: &bot_core::PositionBook, pair: &str| b.position(pair).map_or(0, |p| p.cost.0);
    for f in &report.fills {
        let i = &f.intent;
        if i.pair.starts_with(KLINE_PAIR_PREFIX) {
            continue;
        }
        let side = match i.side {
            Side::Buy => "buy",
            Side::Sell => "sell",
        };
        let mut row = Row {
            time_ms: f.cursor.available_at_ms,
            side,
            pair: i.pair.clone(),
            token: i.token.clone(),
            outcome: String::new(),
            reason: i.reason.clone(),
            amount_in: f.amount_in.0,
            amount_out: f.amount_out.0,
            gas: f.gas_wei.0,
            tax_bps: f.tax_bps_used,
            pnl: -signed(f.gas_wei.0),
            decided_block: f.decided_block,
            executed_block: f.executed_block,
        };
        let before = held(&book, &i.pair);
        match &f.outcome {
            Outcome::Rejected(why) => {
                *t.rejected.entry(why.clone()).or_default() += 1;
                row.outcome = format!("rejected: {why}");
                t.rows.push(row);
                continue;
            }
            Outcome::Filled => {
                row.outcome = "filled".into();
                t.trades_filled += 1;
                match i.side {
                    Side::Buy => {
                        book.add_fill(
                            &i.pair,
                            &i.token,
                            f.amount_out,
                            f.amount_in,
                            f.executed_block.unwrap_or(0),
                            f.cursor,
                        );
                        t.turnover += f.amount_in.0;
                        t.dex_fee += f.amount_in.0 * DEX_FEE_BPS / 10_000;
                        t.token_tax += f.amount_in.0 * u128::from(f.tax_bps_used) / 10_000;
                    }
                    Side::Sell => {
                        book.reduce(&i.pair, f.amount_in);
                        let closed = before.saturating_sub(held(&book, &i.pair));
                        row.pnl += signed(f.amount_out.0) - signed(closed);
                        t.turnover += f.amount_out.0;
                        t.dex_fee += f.amount_out.0 * DEX_FEE_BPS / 9_975;
                        if let Some(net_bps) = 10_000u128.checked_sub(u128::from(f.tax_bps_used))
                            && net_bps > 0
                        {
                            t.token_tax += f.amount_out.0 * u128::from(f.tax_bps_used) / net_bps;
                        }
                        t.close(f.amount_out.0 > closed);
                    }
                }
            }
            Outcome::FailedSlippage | Outcome::Expired => {
                row.outcome = format!("{:?}", f.outcome).to_lowercase();
                t.failed += 1;
            }
            Outcome::Unsellable | Outcome::Rugged => {
                row.outcome = format!("{:?}", f.outcome).to_lowercase();
                book.write_off(&i.pair);
                row.pnl -= signed(before);
                t.lost_count += 1;
                t.lost_wei += before;
                t.close(false);
            }
        }
        t.book(row);
    }
    t
}

/// Kline signals valued at bar closes: a round trip returns `close_exit / close_entry - 1`
/// on the notional, minus `cost_bps` on each side. An engine sanity check only.
fn tally_klines(report: &Report, closes: &BTreeMap<Cursor, Amount>, cost_bps: u32, t: &mut Tally) {
    let mut open: Option<(Amount, Amount)> = None;
    for d in &report.decisions {
        let i = &d.intent;
        if !i.pair.starts_with(KLINE_PAIR_PREFIX) {
            continue;
        }
        let Some(close) = closes.get(&d.cursor).copied().filter(|c| c.0 > 0) else {
            continue;
        };
        match (i.side, open) {
            (Side::Buy, None) => open = Some((close, i.max_spend)),
            (Side::Sell, Some((entry, notional))) => {
                open = None;
                let n = signed(notional.0);
                let ret_bps = (signed(close.0) - signed(entry.0)) * 10_000 / signed(entry.0);
                let cost = n * 2 * i128::from(cost_bps) / 10_000;
                let pnl = n * ret_bps / 10_000 - cost;
                t.trades_filled += 2;
                t.turnover += notional.0 * 2;
                t.dex_fee += cost.unsigned_abs();
                t.close(pnl > 0);
                t.book(Row {
                    time_ms: d.cursor.available_at_ms,
                    side: "round_trip",
                    pair: i.pair.clone(),
                    token: i.token.clone(),
                    outcome: "kline_round_trip".into(),
                    reason: format!("entry_close={} exit_close={}", entry.0, close.0),
                    amount_in: notional.0,
                    amount_out: (n + pnl).unsigned_abs(),
                    gas: 0,
                    tax_bps: 0,
                    pnl,
                    decided_block: None,
                    executed_block: None,
                });
            }
            _ => {}
        }
    }
}

/// Wraps the replay feed and notes what a report needs from the events it passes:
/// last reserves, `Yes` snapshots, bar closes and gaps. It sees only what the strategy
/// saw, and only reads.
struct Observer<'a> {
    inner: ReplayFeed<'a>,
    from_ms: i64,
    to_ms: i64,
    last_reserves: BTreeMap<String, (Amount, Amount)>,
    token0: BTreeMap<String, String>,
    sellable_yes: BTreeSet<String>,
    closes: BTreeMap<Cursor, Amount>,
    gaps: Vec<(i64, i64)>,
    gap_tables: BTreeSet<&'static str>,
}

impl EventFeed for Observer<'_> {
    fn next(&mut self) -> Option<Result<Event, FeedError>> {
        let item = self.inner.next();
        if let Some(Ok(event)) = &item {
            self.see(event);
        }
        item
    }
}

impl Observer<'_> {
    fn see(&mut self, event: &Event) {
        match event {
            Event::PairCreated(p) => {
                self.token0.insert(p.pair.clone(), p.token0.clone());
            }
            Event::PairEvent(e) => {
                if let PairEventKind::Sync { reserve0, reserve1 } = &e.kind {
                    self.last_reserves
                        .insert(e.pair.clone(), (*reserve0, *reserve1));
                }
            }
            Event::Snapshot(s) => {
                if s.sellable == Sellable::Yes {
                    self.sellable_yes.insert(s.token.clone());
                } else {
                    self.sellable_yes.remove(&s.token);
                }
            }
            Event::Kline(k) => {
                if let Ok(c) = Amount::from_decimal_str(&k.close, KLINE_DECIMALS) {
                    self.closes.insert(k.cursor(), c);
                }
            }
            Event::Gap(g) => {
                self.gaps
                    .push((g.from_ms.max(self.from_ms), g.to_ms.min(self.to_ms)));
                self.gap_tables.insert(g.table.as_str());
            }
            Event::Tick { .. } => {}
        }
    }

    fn gap_report(&self) -> GapReport {
        let mut spans: Vec<_> = self.gaps.iter().filter(|(a, b)| a < b).copied().collect();
        spans.sort_unstable();
        let (mut total, mut end) = (0, i64::MIN);
        for (a, b) in spans {
            total += b - a.max(end);
            end = end.max(b);
        }
        GapReport {
            flagged: !self.gaps.is_empty(),
            gaps_delivered: self.gaps.len() as u64,
            total_gap_ms: total,
            tables: self.gap_tables.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    /// Open positions of `report` valued at the last reserves seen.
    fn open_positions(&self, report: &Report) -> OpenPositions {
        let (mut cost, mut at_reserves, mut headline) = (0u128, 0u128, 0u128);
        let mut count = 0;
        for p in report.book.positions() {
            count += 1;
            cost += p.cost.0;
            let reserves = self.last_reserves.get(&p.pair);
            let is_0 = self.token0.get(&p.pair).is_some_and(|t| *t == p.token);
            let value = reserves
                .and_then(|&(r0, r1)| {
                    let (token_r, quote_r) = if is_0 { (r0, r1) } else { (r1, r0) };
                    amount_out(p.amount, token_r, quote_r).ok()
                })
                .map_or(0, |a| a.0);
            at_reserves += value;
            if self.sellable_yes.contains(&p.token) {
                headline += value;
            }
        }
        OpenPositions {
            count,
            cost: money(signed(cost)),
            marked_at_reserves: money(signed(at_reserves)),
            marked_at_zero: money(0),
            marked_headline: money(signed(headline)),
            pending_orders_unsettled: report.book.pending().len() as u64,
        }
    }
}

struct Simulated {
    metrics: Metrics,
    rows: Vec<Row>,
    equity: Vec<(i64, i128)>,
}

#[derive(Clone, Copy)]
struct Variant {
    latency_blocks: u64,
    slippage_bps: Option<u32>,
}

fn simulate(
    req: &ReplayRequest,
    variant: Variant,
    (from_ms, to_ms): (i64, i64),
) -> Result<Simulated, ReportError> {
    let mut build = (req.factory)(variant.slippage_bps).map_err(ReportError::Config)?;
    let mut sim_config = SimConfig::from_toml(req.sim_toml).map_err(ReportError::Config)?;
    sim_config.latency_blocks = variant.latency_blocks;
    let mut approver: Box<dyn Approver> = if req.diagnostic_no_risk {
        Box::new(ApproveAll)
    } else {
        Box::new(RiskApprover::new(
            risk_config_from_toml(req.risk_toml).map_err(ReportError::Config)?,
        ))
    };
    let inner = ReplayFeed::new(req.store, from_ms, to_ms - 1, ReplayOptions::default())
        .map_err(|e| ReportError::Sim(e.into()))?
        .with_progress(req.progress);
    let mut feed = Observer {
        inner,
        from_ms,
        to_ms,
        last_reserves: BTreeMap::new(),
        token0: BTreeMap::new(),
        sellable_yes: BTreeSet::new(),
        closes: BTreeMap::new(),
        gaps: Vec::new(),
        gap_tables: BTreeSet::new(),
    };
    let report = run(
        &mut feed,
        build.strategy.as_mut(),
        approver.as_mut(),
        &sim_config,
        ContextConfig::default(),
    )?;

    let mut tally = tally_fills(&report);
    let kline = report
        .decisions
        .iter()
        .any(|d| d.intent.pair.starts_with(KLINE_PAIR_PREFIX));
    if kline {
        tally_klines(&report, &feed.closes, build.kline_cost_bps, &mut tally);
    }
    let open = feed.open_positions(&report);
    let mut metrics = metrics_of(
        &tally,
        open,
        feed.gap_report(),
        &report,
        kline,
        (from_ms, to_ms),
    );
    if req.diagnostic_no_risk {
        metrics.kind = "diagnostic_no_risk";
        metrics.label = NO_RISK_LABEL;
    }
    Ok(Simulated {
        metrics,
        rows: tally.rows,
        equity: tally.equity,
    })
}

fn metrics_of(
    t: &Tally,
    open: OpenPositions,
    gaps: GapReport,
    report: &Report,
    kline: bool,
    (from_ms, to_ms): (i64, i64),
) -> Metrics {
    let parse = |m: &Money| m.wei.parse::<i128>().unwrap_or(0);
    let (cost, at_reserves, headline) = (
        parse(&open.cost),
        parse(&open.marked_at_reserves),
        parse(&open.marked_headline),
    );
    let net = t.realized - cost + headline;
    let fees = signed(t.gas + t.dex_fee + t.token_tax);
    Metrics {
        disclaimer: DISCLAIMER,
        kind: if kline {
            "kline_engine_check"
        } else {
            "amm_replay"
        },
        label: if kline {
            KLINE_LABEL
        } else {
            "AMM replay with the pessimistic fill model."
        },
        range: RangeOut::new(from_ms, to_ms),
        net_result: money(net),
        net_result_marked_at_reserves: money(t.realized - cost + at_reserves),
        net_result_marked_at_zero: money(t.realized - cost),
        gross_result: money(net + fees),
        realized_result: money(t.realized),
        max_drawdown: money(t.max_drawdown),
        trade_count: t.trades_filled,
        closed_trades: t.closed,
        winning_trades: t.wins,
        win_rate: (t.closed > 0).then(|| {
            let v = t.wins * 10_000 / t.closed;
            format!("{}.{:04}", v / 10_000, v % 10_000)
        }),
        gas: money(signed(t.gas)),
        dex_fee_estimate: money(signed(t.dex_fee)),
        token_tax_estimate: money(signed(t.token_tax)),
        failed_transactions: t.failed,
        unsellable_or_rugged_positions: t.lost_count,
        unsellable_or_rugged_loss: money(signed(t.lost_wei)),
        turnover: money(signed(t.turnover)),
        intents: report.decisions.len() as u64,
        rejected_orders: t.rejected.clone(),
        open_positions: open,
        gaps,
    }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

fn csv(header: &str, rows: impl IntoIterator<Item = Vec<String>>) -> String {
    let mut out = format!("{header}\n");
    for row in rows {
        out.push_str(
            &row.iter()
                .map(|f| csv_field(f))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');
    }
    out
}

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map_or_else(String::new, |v| v.to_string())
}

fn trades_csv(rows: &[Row]) -> String {
    csv(
        "time_ms,time,side,pair,token,outcome,reason,amount_in_wei,amount_out_wei,gas_wei,tax_bps,pnl_wei,decided_block,executed_block",
        rows.iter().map(|r| {
            vec![
                r.time_ms.to_string(),
                format_time_ms(r.time_ms),
                r.side.into(),
                r.pair.clone(),
                r.token.clone(),
                r.outcome.clone(),
                r.reason.clone(),
                r.amount_in.to_string(),
                r.amount_out.to_string(),
                r.gas.to_string(),
                r.tax_bps.to_string(),
                r.pnl.to_string(),
                opt(r.decided_block),
                opt(r.executed_block),
            ]
        }),
    )
}

fn equity_csv(points: &[(i64, i128)]) -> String {
    let mut peak = 0i128;
    csv(
        "time_ms,realized_equity_wei,drawdown_wei",
        points.iter().map(|&(t, e)| {
            peak = peak.max(e);
            vec![t.to_string(), e.to_string(), (peak - e).to_string()]
        }),
    )
}

/// Columns shared by `sweep.csv` and `walk_forward.csv`, after the row's own keys.
const SUMMARY_HEADER: &str = "net_result_wei,net_result_bnb,gross_result_wei,realized_result_wei,max_drawdown_wei,trade_count,closed_trades,win_rate,failed_transactions,unsellable_or_rugged_positions,gap_flagged";

fn summary_cells(m: &Metrics) -> Vec<String> {
    vec![
        m.net_result.wei.clone(),
        m.net_result.bnb.clone(),
        m.gross_result.wei.clone(),
        m.realized_result.wei.clone(),
        m.max_drawdown.wei.clone(),
        m.trade_count.to_string(),
        m.closed_trades.to_string(),
        m.win_rate.clone().unwrap_or_default(),
        m.failed_transactions.to_string(),
        m.unsellable_or_rugged_positions.to_string(),
        m.gaps.flagged.to_string(),
    ]
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// SHA-256 of the manifest lines whose cursor range intersects the run's range, in
/// manifest order: the segments the run could have read.
pub(crate) fn manifest_hash(
    store: &Store,
    from_ms: i64,
    to_ms: i64,
) -> Result<(String, usize), ReportError> {
    let (lo, hi) = (Cursor::new(from_ms, 0), Cursor::end_of(to_ms - 1));
    let mut text = String::new();
    let mut count = 0;
    for e in store
        .segments()
        .iter()
        .filter(|e| e.cursor_to >= lo && e.cursor_from <= hi)
    {
        text.push_str(&serde_json::to_string(e)?);
        text.push('\n');
        count += 1;
    }
    Ok((sha256_hex(text.as_bytes()), count))
}

fn git_commit() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[derive(Serialize)]
struct RunFile<'a> {
    disclaimer: &'static str,
    mode: &'a str,
    strategy: &'a str,
    strategy_version: &'a str,
    strategy_config_hash: &'a str,
    sim_config_sha256: &'a str,
    risk_config_sha256: &'a str,
    holdout_config_sha256: &'a str,
    data_manifest_sha256: &'a str,
    data_manifest_segments: usize,
    git_commit: Option<String>,
    seed: u64,
    latency_blocks: u64,
    holdout_unlocked: bool,
    diagnostic_no_risk: bool,
    range: RangeOut,
    walk_forward: Option<WalkForwardOut>,
}

#[derive(Serialize)]
struct WalkForwardOut {
    window_days: u32,
    step_days: u32,
}

#[derive(Debug)]
pub struct ReplaySummary {
    pub dir: PathBuf,
    /// The run's metrics; `None` in walk-forward mode, which reports per window.
    pub metrics: Option<Metrics>,
}

/// Runs the request and writes `<runs_dir>/<id>/`. Refuses a range that touches the
/// holdout period unless `unlock_holdout`, logging each unlock first.
pub fn replay(req: &ReplayRequest) -> Result<ReplaySummary, ReportError> {
    if req.from_ms >= req.to_ms {
        return Err(ReportError::Config("--from must be before --to".into()));
    }
    if req.sweep && req.walk_forward.is_some() {
        return Err(ReportError::Config(
            "--sweep and --walk-forward cannot be combined".into(),
        ));
    }
    let sim_config = SimConfig::from_toml(req.sim_toml).map_err(ReportError::Config)?;
    let latency = req.latency_blocks.unwrap_or(sim_config.latency_blocks);
    if latency == 0 {
        return Err(ReportError::Config(
            "latency must be at least 1 block".into(),
        ));
    }
    risk_config_from_toml(req.risk_toml).map_err(ReportError::Config)?;
    let probe = (req.factory)(None).map_err(ReportError::Config)?;
    let (name, version, strategy_hash) = (
        probe.strategy.name().to_owned(),
        probe.strategy.version().to_owned(),
        probe.config_hash.clone(),
    );
    let (sim_sha, risk_sha, holdout_sha) = (
        sha256_hex(req.sim_toml.as_bytes()),
        sha256_hex(req.risk_toml.as_bytes()),
        sha256_hex(req.holdout_toml.as_bytes()),
    );
    Holdout::from_toml(req.holdout_toml)?.guard(
        (req.from_ms, req.to_ms),
        req.unlock_holdout,
        req.now_ms,
        &req.runs_dir.join("holdout-access.log"),
        &[
            ("strategy", &name),
            ("strategy_config", &strategy_hash),
            ("sim_config", &sim_sha),
            ("risk_config", &risk_sha),
            ("holdout_config", &holdout_sha),
        ],
    )?;

    let (manifest_sha, segments) = manifest_hash(req.store, req.from_ms, req.to_ms)?;
    let mode = match (req.sweep, req.walk_forward) {
        (true, _) => "sweep",
        (_, Some(_)) => "walk_forward",
        _ => "single",
    };
    let id = sha256_hex(
        format!(
            "{name}|{strategy_hash}|{sim_sha}|{risk_sha}|{manifest_sha}|{}|{}|{}|{latency}|{mode}|{:?}{}",
            req.from_ms,
            req.to_ms,
            req.seed,
            req.walk_forward,
            if req.diagnostic_no_risk { "|no_risk" } else { "" }
        )
        .as_bytes(),
    );
    let dir = req
        .runs_dir
        .join(format!("{name}-{}-{}-{}", req.from_ms, req.to_ms, &id[..8]));
    std::fs::create_dir_all(&dir)?;
    let write = |file: &str, text: String| std::fs::write(dir.join(file), text);
    let base = Variant {
        latency_blocks: latency,
        slippage_bps: None,
    };
    let range = (req.from_ms, req.to_ms);
    if let Some(p) = req.progress {
        p.plan(&match req.walk_forward {
            Some(wf) => wf
                .windows(req.from_ms, req.to_ms)
                .iter()
                .map(|w| w.test)
                .collect(),
            None if req.sweep => {
                vec![range; 1 + SWEEP_LATENCIES.len() * SWEEP_SLIPPAGES_BPS.len()]
            }
            None => vec![range],
        });
    }

    let metrics = if let Some(wf) = req.walk_forward {
        let windows = wf.windows(req.from_ms, req.to_ms);
        if windows.is_empty() {
            return Err(ReportError::Config(format!(
                "the range is shorter than one window ({} + {} days)",
                wf.window_days, wf.step_days
            )));
        }
        let mut rows = Vec::new();
        for (n, w) in windows.iter().enumerate() {
            let m = simulate(req, base, w.test)?.metrics;
            let mut cells = vec![
                n.to_string(),
                w.train.0.to_string(),
                w.train.1.to_string(),
                w.test.0.to_string(),
                w.test.1.to_string(),
            ];
            cells.extend(summary_cells(&m));
            rows.push(cells);
        }
        write(
            "walk_forward.csv",
            csv(
                &format!(
                    "window,train_from_ms,train_to_ms,test_from_ms,test_to_ms,{SUMMARY_HEADER}"
                ),
                rows,
            ),
        )?;
        None
    } else {
        let s = simulate(req, base, range)?;
        write("trades.csv", trades_csv(&s.rows))?;
        write("equity.csv", equity_csv(&s.equity))?;
        write(
            "metrics.json",
            serde_json::to_string_pretty(&s.metrics)? + "\n",
        )?;
        if req.sweep {
            let mut rows = Vec::new();
            for latency_blocks in SWEEP_LATENCIES {
                for slippage_bps in SWEEP_SLIPPAGES_BPS {
                    let v = Variant {
                        latency_blocks,
                        slippage_bps: Some(slippage_bps),
                    };
                    let mut cells = vec![latency_blocks.to_string(), slippage_bps.to_string()];
                    cells.extend(summary_cells(&simulate(req, v, range)?.metrics));
                    rows.push(cells);
                }
            }
            write(
                "sweep.csv",
                csv(
                    &format!("latency_blocks,slippage_bps,{SUMMARY_HEADER}"),
                    rows,
                ),
            )?;
        }
        Some(s.metrics)
    };

    write(
        "run.json",
        serde_json::to_string_pretty(&RunFile {
            disclaimer: DISCLAIMER,
            mode,
            strategy: &name,
            strategy_version: &version,
            strategy_config_hash: &strategy_hash,
            sim_config_sha256: &sim_sha,
            risk_config_sha256: &risk_sha,
            holdout_config_sha256: &holdout_sha,
            data_manifest_sha256: &manifest_sha,
            data_manifest_segments: segments,
            git_commit: git_commit(),
            seed: req.seed,
            latency_blocks: latency,
            holdout_unlocked: req.unlock_holdout,
            diagnostic_no_risk: req.diagnostic_no_risk,
            range: RangeOut::new(req.from_ms, req.to_ms),
            walk_forward: req.walk_forward.map(|w| WalkForwardOut {
                window_days: w.window_days,
                step_days: w.step_days,
            }),
        })? + "\n",
    )?;
    Ok(ReplaySummary { dir, metrics })
}

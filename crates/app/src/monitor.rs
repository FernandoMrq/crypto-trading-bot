//! "Robô ao vivo": totals, the result curve, decisions, trades and the price chart of one
//! trade. It only draws what the ledger and the chart loader already hold.

use std::ops::RangeInclusive;

use bot_core::{PairEvent, PairEventKind};
use chrono::{DateTime, Local};
use eframe::egui::{
    Align, Align2, Color32, Layout, Pos2, Rect, RichText, ScrollArea, Sense, Shape, Stroke,
    TextWrapMode, Ui, UiBuilder, pos2, vec2,
};
use egui_plot::{
    GridInput, GridMark, HLine, HoverPosition, Line, LineStyle, MarkerShape, Plot, PlotPoint,
    PlotUi, Points, Text,
};

use crate::audit::{Ledger, Trade, Verdict};
use crate::controls;
use crate::health::{self, Snapshot, State, bnb};
use crate::{AMBER, EDGE, MUTED, TEXT, card_frame, muted, state_icon};

/// WBNB; the factory orders a pair's tokens by address, which tells which reserve is which.
const WBNB: &str = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c";
/// Time between BSC blocks, as `config/sim.toml` has it.
const BLOCK_MS: i64 = 450;
/// A difference with `status.json` shorter than this is a line still being written.
const DIFFERENCE_GRACE_MS: i64 = 30_000;
const ROW: f32 = 24.0;
const CURVE_HEIGHT: f32 = 180.0;
const DAYS_WIDTH: f32 = 230.0;
// Validated for the card surface; gain and loss also differ by shape and sign.
const SERIES: Color32 = Color32::from_rgb(51, 140, 237);
const GAIN: Color32 = Color32::from_rgb(0, 168, 136);
const LOSS: Color32 = Color32::from_rgb(235, 98, 99);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Tab {
    #[default]
    Decisions,
    Trades,
    Open,
}

/// Identifies a closed trade: its pair and when it closed.
pub type Key = (String, i64);

#[derive(Default)]
pub struct View {
    pub tab: Tab,
    selected: Option<Key>,
    /// A trade just selected, for the loader to fetch.
    pub wanted: Option<Trade>,
}

impl View {
    pub fn select(&mut self, trade: &Trade) {
        self.selected = Some(key(trade));
        self.wanted = Some(trade.clone());
    }
}

pub fn key(trade: &Trade) -> Key {
    (trade.pair.clone(), trade.sell.at_ms)
}

/// The price of one trade's pair, relative to what the bot paid.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartData {
    /// `[event time ms, percent over the buy price]`.
    pub price: Vec<[f64; 2]>,
    pub buy: [f64; 2],
    pub sell: [f64; 2],
    /// The sell brought nothing back; its marker sits on the last price.
    pub lost: bool,
}

pub struct Chart {
    pub key: Key,
    pub data: Result<ChartData, String>,
}

/// The time span to read for `trade`: the position's life plus a margin on each side.
pub fn window(trade: &Trade) -> (i64, i64) {
    const MIN_MARGIN_MS: i64 = 5 * 60 * 1000;
    let margin = MIN_MARGIN_MS.max(trade.sell.at_ms.saturating_sub(trade.buy.at_ms) / 5);
    (
        trade.buy.at_ms.saturating_sub(margin),
        trade.sell.at_ms.saturating_add(margin),
    )
}

/// `events` are the `Sync`s of the trade's pair, oldest first.
pub fn chart_data(events: &[PairEvent], trade: &Trade) -> Result<ChartData, String> {
    let paid = ratio(trade.buy.wei, trade.buy.tokens).ok_or("a compra não tem preço")?;
    let percent = |price: f64| (price / paid - 1.0) * 100.0;
    let token_is_0 = trade.token.to_ascii_lowercase().as_str() < WBNB;
    let price: Vec<[f64; 2]> = events
        .iter()
        .filter_map(|e| {
            let PairEventKind::Sync { reserve0, reserve1 } = e.kind else {
                return None;
            };
            let (token, quote) = if token_is_0 {
                (reserve0, reserve1)
            } else {
                (reserve1, reserve0)
            };
            Some([e.event_time_ms as f64, percent(ratio(quote.0, token.0)?)])
        })
        .collect();
    let Some(last) = price.last() else {
        return Err("não há preço gravado para este par no período".into());
    };
    // Fills carry the block they executed in; the nearest recorded block dates it.
    let time_of = |block: u64, fallback: i64| {
        events
            .iter()
            .min_by_key(|e| e.block_number.abs_diff(block))
            .filter(|_| block > 0)
            .map_or(fallback, |e| {
                let blocks = (block as i64).saturating_sub(e.block_number as i64);
                e.event_time_ms
                    .saturating_add(blocks.saturating_mul(BLOCK_MS))
            }) as f64
    };
    let buy = [time_of(trade.buy.block, trade.buy.at_ms), 0.0];
    let sold_at = time_of(trade.sell.block, trade.sell.at_ms);
    let lost = trade.sell.wei == 0;
    let sold = ratio(trade.sell.wei, trade.sell.tokens).filter(|_| !lost);
    let sell_percent = sold.map_or_else(
        || price.iter().rev().find(|p| p[0] <= sold_at).unwrap_or(last)[1],
        percent,
    );
    Ok(ChartData {
        sell: [sold_at, sell_percent],
        price,
        buy,
        lost,
    })
}

fn ratio(wei: u128, tokens: u128) -> Option<f64> {
    (wei > 0 && tokens > 0).then(|| wei as f64 / tokens as f64)
}

/// Every refusal the run can write: the risk engine's rules and the simulator's own.
pub fn refusal(raw: &str) -> &str {
    match raw.strip_prefix("risk: ").unwrap_or(raw) {
        "KillSwitch" => "botão de parada ligado",
        "DailyLossLock" => "limite de perda do dia atingido",
        "MaxSpend" => "valor acima do máximo por compra",
        "RiskBudget" => "valor acima do orçamento de risco",
        "Expiry" => "prazo da ordem inválido",
        "MaxOpenPositions" => "já há o máximo de posições abertas",
        "TokenExposure" => "dinheiro demais no mesmo token",
        "MissingData" => "faltam dados do par",
        "StaleData" => "dados do par velhos demais",
        "LowLiquidity" => "pouca liquidez no par",
        "HighTax" => "taxa do token alta demais",
        "HighTax:unmeasured" => "taxa do token desconhecida",
        "NoSellEvidence" => "sem prova de que dá para vender",
        "NoPosition" => "não há posição para vender",
        "SellTooLarge" => "venda maior que a posição",
        "unknown pair" => "par desconhecido",
        "token not in pair" => "o token não é deste par",
        "pair has no reserves yet" => "o par ainda não tem reservas",
        "no position to sell" => "não há posição para vender",
        "no block observed yet" => "nenhum bloco visto ainda",
        "execution block reserves unavailable" => "sem reservas no bloco da execução",
        // An unknown one shows as written.
        _ => raw,
    }
}

pub fn failure(outcome: &str) -> &str {
    match outcome {
        "failed_slippage" => "o preço mudou além do limite",
        "expired" => "a ordem venceu antes de executar",
        "rugged" => "liquidez retirada",
        "unsellable" => "não deu para vender",
        other => other,
    }
}

/// Why a position was closed: the exit rule, plus what went wrong if the sell failed.
pub fn exit_reason(exit: &str, outcome: &str) -> String {
    let rule = match exit.strip_prefix("exit:").unwrap_or(exit) {
        "take_profit" => "meta de lucro",
        "stop_loss" => "limite de perda",
        "time_limit" => "tempo máximo",
        "liquidity_drop" => "queda de liquidez",
        other if other.starts_with("hold_bars=") => "fim do prazo fixo",
        other => other,
    };
    match outcome {
        "filled" => rule.to_owned(),
        other => format!("{rule} · {}: perda total", failure(other)),
    }
}

pub fn short(address: &str) -> String {
    match (
        address.get(..6),
        address.get(address.len().saturating_sub(4)..),
    ) {
        (Some(head), Some(tail)) if address.len() > 12 => format!("{head}…{tail}"),
        _ => address.to_owned(),
    }
}

pub fn screen(
    ui: &mut Ui,
    snapshot: Option<&Snapshot>,
    window: &mut crate::View,
    chart: Option<&Chart>,
    now_ms: i64,
) {
    let crate::View {
        live: view,
        controls,
        ..
    } = window;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Robô ao vivo")
                .size(24.0)
                .strong()
                .color(TEXT),
        );
        // A pause and a service action have a line each, and leave room for the button.
        ui.vertical(|ui| {
            ui.set_max_width((ui.available_width() - 170.0).max(0.0));
            controls::progress(ui, controls, now_ms);
        });
        // The emergency stop, one click away while watching.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            controls::buy_button(ui, snapshot, controls, now_ms);
        });
    });
    let Some((snapshot, ledger)) = snapshot.and_then(|s| Some((s, s.ledger.as_deref()?))) else {
        ui.label(muted(if snapshot.is_none() {
            "Lendo os dados…"
        } else {
            "Sem dados: não há registro de uma execução para ler."
        }));
        return;
    };
    totals(ui, snapshot, ledger);
    if let Some(since) = snapshot.total_differs_since
        && now_ms - since > DIFFERENCE_GRACE_MS
    {
        difference(ui, snapshot, ledger, now_ms - since);
    }
    let selected = view
        .selected
        .as_ref()
        .and_then(|k| ledger.trades.iter().find(|t| &key(t) == k));
    match selected {
        Some(trade) => {
            let chart = chart.filter(|c| c.key == key(trade));
            if price_card(ui, trade, chart) {
                view.selected = None;
            }
        }
        None => curve_card(ui, ledger),
    }
    lists(ui, ledger, view, now_ms);
}

fn totals(ui: &mut Ui, snapshot: &Snapshot, ledger: &Ledger) {
    let day = snapshot.run.as_ref().map(|r| r.day_start_ms);
    let closed = ledger.trades.len();
    let winners = ledger.trades.iter().filter(|t| t.result_wei > 0).count();
    let open = ledger.book.positions().count();
    let spent = ledger
        .book
        .positions()
        .fold(0u128, |sum, p| sum.saturating_add(p.cost.0));
    ui.columns(4, |columns| {
        let [today, trades, wins, positions] = columns else {
            return;
        };
        match day {
            Some(start) => {
                let total = ledger.result_since(start);
                let note = format!("desde {}", health::when(start));
                stat(today, "Resultado do dia", Some(total), &bnb(total), &note);
            }
            None => stat(today, "Resultado do dia", None, "–", "sem status"),
        }
        stat(
            trades,
            "Trades fechados",
            None,
            &closed.to_string(),
            "nesta execução",
        );
        let share = (100 * winners)
            .checked_div(closed)
            .map_or_else(|| "–".into(), |p| format!("{p}%"));
        stat(
            wins,
            "Trades com lucro",
            None,
            &share,
            &format!("{winners} de {closed}"),
        );
        stat(
            positions,
            "Posições abertas",
            None,
            &open.to_string(),
            &format!("{} investidos", unsigned(spent)),
        );
    });
}

fn stat(ui: &mut Ui, name: &str, signed: Option<i128>, value: &str, note: &str) {
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        card_frame(EDGE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(muted(name));
            ui.horizontal(|ui| {
                if let Some(wei) = signed {
                    direction(ui, wei);
                }
                ui.label(RichText::new(value).color(TEXT).size(20.0));
            });
            ui.label(muted(note));
        });
    });
}

/// A triangle up for gain, down for loss; the sign beside it says the same.
fn direction(ui: &mut Ui, wei: i128) {
    let (rect, _) = ui.allocate_exact_size(vec2(11.0, 11.0), Sense::hover());
    if wei == 0 {
        return;
    }
    let (color, tip, base) = if wei > 0 {
        (GAIN, rect.top(), rect.bottom() - 1.0)
    } else {
        (LOSS, rect.bottom(), rect.top() + 1.0)
    };
    let points = vec![
        pos2(rect.center().x, tip),
        pos2(rect.right(), base),
        pos2(rect.left(), base),
    ];
    ui.painter()
        .add(Shape::convex_polygon(points, color, Stroke::NONE));
}

fn difference(ui: &mut Ui, snapshot: &Snapshot, ledger: &Ledger, for_ms: i64) {
    let Some(run) = &snapshot.run else {
        return;
    };
    let logged = bnb(ledger.result_since(run.day_start_ms));
    let status = run
        .today_result_wei
        .parse()
        .map_or_else(|_| "ilegível".to_owned(), bnb);
    ui.horizontal(|ui| {
        state_icon(ui, State::Warn);
        let text = format!(
            "O total do registro ({logged}) difere do status do robô ({status}) há {}.",
            health::duration(for_ms)
        );
        ui.label(RichText::new(text).color(AMBER));
    });
}

fn curve_card(ui: &mut Ui, ledger: &Ledger) {
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let height = CURVE_HEIGHT + 22.0;
        ui.horizontal(|ui| {
            let width = ui.available_width() - DAYS_WIDTH;
            ui.allocate_ui_with_layout(vec2(width, height), Layout::top_down(Align::Min), |ui| {
                ui.label(muted(
                    "Resultado acumulado na execução (BNB) · triângulo: trade com prejuízo",
                ));
                curve(ui, ledger);
            });
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), height),
                Layout::top_down(Align::Min),
                |ui| days(ui, ledger),
            );
        });
    });
}

fn days(ui: &mut Ui, ledger: &Ledger) {
    ui.label(muted("Por dia (início no horário local)"));
    let days: Vec<(i64, i128)> = ledger.by_day().into_iter().rev().collect();
    ScrollArea::vertical()
        .id_salt("days")
        .auto_shrink(false)
        .show_rows(ui, ROW, days.len(), |ui, range| {
            for (start, wei) in days.iter().take(range.end).skip(range.start) {
                ui.horizontal(|ui| {
                    ui.set_min_height(ROW);
                    ui.label(muted(health::when(*start)));
                    direction(ui, *wei);
                    ui.label(RichText::new(bnb(*wei)).color(TEXT).size(13.0));
                });
            }
        });
}

/// BNB as a float, for drawing only.
fn drawn(wei: i128) -> f64 {
    wei as f64 / 1e18
}

fn curve(ui: &mut Ui, ledger: &Ledger) {
    let mut total = 0;
    let mut line: Vec<[f64; 2]> = Vec::with_capacity(ledger.results.len() * 2);
    let mut after = Vec::with_capacity(ledger.results.len());
    for (at, wei) in &ledger.results {
        // A step: the total holds until the next settlement.
        line.push([*at as f64, drawn(total)]);
        total = total.saturating_add(*wei);
        line.push([*at as f64, drawn(total)]);
        after.push((*at, total));
    }
    if line.is_empty() {
        ui.label(muted("Nenhuma ordem liquidada ainda."));
        return;
    }
    let losses: Vec<[f64; 2]> = ledger
        .trades
        .iter()
        .filter(|trade| trade.result_wei <= 0)
        .filter_map(|trade| {
            let index = after.partition_point(|(at, _)| *at <= trade.sell.at_ms);
            let (_, total) = after.get(index.checked_sub(1)?)?;
            Some([trade.sell.at_ms as f64, drawn(*total)])
        })
        .collect();
    plot("curve", CURVE_HEIGHT)
        .y_axis_formatter(|mark, _| decimal(mark.value, places(mark.step_size).max(3)))
        .label_formatter(|hover| {
            let at = hovered(hover);
            Some(format!(
                "{}\n{} BNB acumulado",
                clock(at.x, "%d/%m %H:%M:%S"),
                decimal(at.y, 5)
            ))
        })
        .include_y(0.0)
        .show(ui, move |plot| {
            plot.hline(HLine::new("zero", 0.0).color(MUTED).width(1.0));
            series(plot, "resultado", &line);
            plot.points(
                Points::new("trade com prejuízo", losses)
                    .shape(MarkerShape::Down)
                    .color(LOSS)
                    .radius(5.0),
            );
        });
}

/// Returns whether the user closed the chart.
fn price_card(ui: &mut Ui, trade: &Trade, chart: Option<&Chart>) -> bool {
    let mut closed = false;
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(short(&trade.pair)).color(TEXT).strong());
            copy_button(ui, &trade.pair);
            ui.label(muted(format!(
                "preço em relação à compra · {} · {}",
                exit_reason(&trade.exit, &trade.outcome),
                bnb(trade.result_wei)
            )));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                closed = ui.button("Voltar à curva").clicked();
            });
        });
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), CURVE_HEIGHT),
            Layout::top_down(Align::Min),
            |ui| {
                ui.set_min_height(CURVE_HEIGHT);
                match chart.map(|c| &c.data) {
                    None => {
                        ui.label(muted("Carregando o preço…"));
                    }
                    Some(Err(e)) => {
                        ui.label(muted(format!("Sem gráfico: {e}.")));
                    }
                    Some(Ok(data)) => price(ui, trade, data),
                }
            },
        );
    });
    closed
}

fn price(ui: &mut Ui, trade: &Trade, data: &ChartData) {
    let data = data.clone();
    let sold = if data.lost {
        "  venda: perda total"
    } else {
        "  venda"
    };
    plot(("price", key(trade)), CURVE_HEIGHT)
        .y_axis_formatter(|mark, _| format!("{}%", decimal(mark.value, places(mark.step_size))))
        .label_formatter(|hover| {
            let at = hovered(hover);
            Some(format!(
                "{}\n{}% sobre a compra",
                clock(at.x, "%d/%m %H:%M:%S"),
                decimal(at.y, 1)
            ))
        })
        .include_y(0.0)
        .show(ui, move |plot| {
            plot.hline(
                HLine::new("preço da compra", 0.0)
                    .color(MUTED)
                    .width(1.5)
                    .style(LineStyle::dashed_loose()),
            );
            series(plot, "preço", &data.price);
            for (at, label, shape) in [
                (data.buy, "  compra", MarkerShape::Circle),
                (data.sell, sold, MarkerShape::Diamond),
            ] {
                plot.points(
                    Points::new(label.trim(), vec![at])
                        .shape(shape)
                        .color(TEXT)
                        .radius(5.0),
                );
                let text = RichText::new(label).color(TEXT).size(13.0);
                let place = PlotPoint::new(at[0], at[1]);
                plot.text(Text::new(label.trim(), place, text).anchor(Align2::LEFT_BOTTOM));
            }
        });
}

/// One line per segment: egui draws wedges at joints shorter than the line is wide.
// shortcut: one plot item per segment; thin the points if a run reaches thousands of fills.
fn series<'a>(plot: &mut PlotUi<'a>, name: &str, points: &[[f64; 2]]) {
    for pair in points.windows(2) {
        plot.line(Line::new(name, pair.to_vec()).color(SERIES).width(2.0));
    }
}

fn plot<'a>(id: impl std::hash::Hash + std::fmt::Debug, height: f32) -> Plot<'a> {
    Plot::new(id)
        .height(height)
        .show_background(false)
        .grid_color(EDGE)
        // The wheel scrolls the lists, not the chart; drag and double click still work.
        .allow_scroll(false)
        .x_grid_spacer(time_marks)
        .y_grid_spacer(value_marks)
        .x_axis_formatter(|mark: GridMark, range: &RangeInclusive<f64>| {
            let long = range.end() - range.start() > 20.0 * 3_600_000.0;
            clock(mark.value, if long { "%d/%m %H:%M" } else { "%H:%M" })
        })
}

/// Grid lines on round times, about six across the plot.
fn time_marks(input: GridInput) -> Vec<GridMark> {
    const MINUTE: f64 = 60_000.0;
    let (from, to) = input.bounds;
    let step = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 180.0, 360.0, 720.0]
        .into_iter()
        .map(|m| m * MINUTE)
        .find(|step| (to - from) / step <= 7.0)
        .unwrap_or(1440.0 * MINUTE);
    marks(input.bounds, step)
}

/// About five marks on a 1, 2 or 5 step, so the value axis always has labels to read.
fn value_marks(input: GridInput) -> Vec<GridMark> {
    let raw = (input.bounds.1 - input.bounds.0) / 5.0;
    let unit = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0]
        .into_iter()
        .map(|m| m * unit)
        .find(|step| *step >= raw)
        .unwrap_or(10.0 * unit);
    marks(input.bounds, step)
}

/// Decimal places that tell two marks `step` apart.
fn places(step: f64) -> usize {
    (-step.log10().floor()).max(0.0) as usize
}

fn marks((from, to): (f64, f64), step: f64) -> Vec<GridMark> {
    let first = (from / step).ceil() as i64;
    let last = (to / step).floor() as i64;
    (first..=last)
        .take(100)
        .map(|i| GridMark {
            value: i as f64 * step,
            step_size: step,
        })
        .collect()
}

fn hovered(hover: &HoverPosition<'_>) -> PlotPoint {
    match hover {
        HoverPosition::NearDataPoint { position, .. } | HoverPosition::Elsewhere { position } => {
            *position
        }
    }
}

fn clock(ms: f64, format: &str) -> String {
    DateTime::from_timestamp_millis(ms as i64)
        .map(|d| d.with_timezone(&Local).format(format).to_string())
        .unwrap_or_default()
}

fn decimal(value: f64, places: usize) -> String {
    format!("{value:.places$}").replace('.', ",")
}

fn unsigned(wei: u128) -> String {
    bnb(i128::try_from(wei).unwrap_or(i128::MAX))
        .trim_start_matches('+')
        .to_owned()
}

fn lists(ui: &mut Ui, ledger: &Ledger, view: &mut View, now_ms: i64) {
    ui.horizontal(|ui| {
        let open = ledger.book.positions().count();
        for (tab, name) in [
            (
                Tab::Decisions,
                format!("Decisões de compra ({})", ledger.decisions.len()),
            ),
            (
                Tab::Trades,
                format!("Trades fechados ({})", ledger.trades.len()),
            ),
            (Tab::Open, format!("Posições abertas ({open})")),
        ] {
            ui.selectable_value(&mut view.tab, tab, name);
        }
        if view.tab == Tab::Trades {
            ui.label(muted("Clique num trade para ver o preço."));
        }
    });
    match view.tab {
        Tab::Decisions => decisions(ui, ledger),
        Tab::Trades => trades(ui, ledger, view),
        Tab::Open => positions(ui, ledger, now_ms),
    }
}

/// Column widths; zero takes what the others leave.
fn columns(widths: &[f32], row: Rect) -> Vec<Rect> {
    let fixed: f32 = widths.iter().sum();
    let flexible = (row.width() - fixed).max(80.0);
    let mut x = row.left() + 6.0;
    widths
        .iter()
        .map(|w| {
            let width = if *w == 0.0 { flexible - 12.0 } else { *w };
            let rect = Rect::from_min_size(Pos2::new(x, row.top()), vec2(width, row.height()));
            x += width;
            rect
        })
        .collect()
}

fn cell(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui)) {
    let layout = Layout::left_to_right(Align::Center);
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(layout));
    child.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    add(&mut child);
}

fn value(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).color(TEXT).size(13.0));
}

/// Copies an address and nothing else: the row shows only its ends, and the log's text is
/// whatever the file holds.
fn copy_button(ui: &mut Ui, address: &str) {
    let digits = address.strip_prefix("0x");
    if !digits.is_some_and(|d| d.len() == 40 && d.bytes().all(|b| b.is_ascii_hexdigit())) {
        ui.label(muted("não copiável"))
            .on_hover_text("O registro não traz um endereço aqui: nada é copiado.");
        return;
    }
    if ui
        .small_button("copiar")
        .on_hover_text(address.to_owned())
        .clicked()
    {
        ui.ctx().copy_text(address.to_owned());
    }
}

fn pair_cell(ui: &mut Ui, rect: Rect, pair: &str) {
    cell(ui, rect, |ui| {
        // Fixed pitch keeps the copy buttons in one column.
        ui.label(
            RichText::new(short(pair))
                .color(TEXT)
                .monospace()
                .size(12.0),
        );
        copy_button(ui, pair);
    });
}

/// A header and only the rows in view; `row` gets the index, newest first.
fn table(
    ui: &mut Ui,
    widths: &[f32],
    headers: &[&str],
    len: usize,
    empty: &str,
    mut row: impl FnMut(&mut Ui, usize, &[f32]),
) {
    if len == 0 {
        ui.label(muted(empty));
        return;
    }
    // A selectable label takes the click that belongs to its row.
    ui.style_mut().interaction.selectable_labels = false;
    let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    for (rect, name) in columns(widths, header).into_iter().zip(headers) {
        cell(ui, rect, |ui| {
            ui.label(muted(*name));
        });
    }
    ui.spacing_mut().item_spacing.y = 2.0;
    ScrollArea::vertical()
        .id_salt(headers)
        .auto_shrink(false)
        .show_rows(ui, ROW, len, |ui, range| {
            for i in range {
                row(ui, len - 1 - i, widths);
            }
        });
}

fn decisions(ui: &mut Ui, ledger: &Ledger) {
    let headers = [
        "Hora",
        "Par",
        "Decisão",
        "Motivo",
        "Chance",
        "Valor esperado (BNB)",
    ];
    table(
        ui,
        &[120.0, 170.0, 120.0, 0.0, 70.0, 140.0],
        &headers,
        ledger.decisions.len(),
        "Nenhuma decisão de compra ainda.",
        |ui, i, widths| {
            let Some(d) = ledger.decisions.get(i) else {
                return;
            };
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            let [at, pair, verdict, why, chance, expected] = columns(widths, rect)[..] else {
                return;
            };
            cell(ui, at, |ui| {
                value(ui, clock(d.at_ms as f64, "%d/%m %H:%M:%S"))
            });
            pair_cell(ui, pair, &d.pair);
            let (state, word, reason) = match &d.verdict {
                Verdict::Bought => (State::Ok, "comprou", ""),
                Verdict::Waiting => (State::Unknown, "enviada", ""),
                Verdict::Refused(rule) => (State::Warn, "recusou", refusal(rule)),
                Verdict::Failed(outcome) => (State::Problem, "não comprou", failure(outcome)),
            };
            cell(ui, verdict, |ui| {
                state_icon(ui, state);
                value(ui, word);
            });
            cell(ui, why, |ui| value(ui, reason));
            cell(ui, chance, |ui| {
                value(
                    ui,
                    d.chance
                        .map_or_else(|| "–".into(), |c| format!("{}%", decimal(c * 100.0, 0))),
                );
            });
            cell(ui, expected, |ui| {
                value(
                    ui,
                    d.expected_bnb.map_or_else(|| "–".into(), |v| decimal(v, 5)),
                );
            });
        },
    );
}

fn trades(ui: &mut Ui, ledger: &Ledger, view: &mut View) {
    let headers = ["Par", "Entrada", "Saída", "Motivo da saída", "Resultado"];
    table(
        ui,
        &[170.0, 120.0, 120.0, 0.0, 170.0],
        &headers,
        ledger.trades.len(),
        "Nenhum trade fechado ainda.",
        |ui, i, widths| {
            let Some(t) = ledger.trades.get(i) else {
                return;
            };
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
            if view.selected.as_ref() == Some(&key(t)) {
                ui.painter()
                    .rect_filled(rect, 4.0, ui.visuals().selection.bg_fill);
            } else if response.hovered() {
                ui.painter().rect_filled(rect, 4.0, EDGE);
            }
            if response.clicked() {
                view.select(t);
            }
            let [pair, entry, exit, why, result] = columns(widths, rect)[..] else {
                return;
            };
            pair_cell(ui, pair, &t.pair);
            cell(ui, entry, |ui| {
                value(ui, clock(t.buy.at_ms as f64, "%d/%m %H:%M:%S"))
            });
            cell(ui, exit, |ui| {
                value(ui, clock(t.sell.at_ms as f64, "%d/%m %H:%M:%S"))
            });
            cell(ui, why, |ui| value(ui, exit_reason(&t.exit, &t.outcome)));
            cell(ui, result, |ui| {
                direction(ui, t.result_wei);
                value(ui, bnb(t.result_wei));
            });
        },
    );
}

fn positions(ui: &mut Ui, ledger: &Ledger, now_ms: i64) {
    let open: Vec<_> = ledger.book.positions().collect();
    let headers = ["Par", "Entrada", "Aberta há", "Investido"];
    table(
        ui,
        &[170.0, 120.0, 120.0, 0.0],
        &headers,
        open.len(),
        "Nenhuma posição aberta agora.",
        |ui, i, widths| {
            let Some(p) = open.get(i) else {
                return;
            };
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            let [pair, entry, age, spent] = columns(widths, rect)[..] else {
                return;
            };
            let at = ledger
                .entry(&p.pair)
                .map_or(p.opened_cursor.available_at_ms, |leg| leg.at_ms);
            pair_cell(ui, pair, &p.pair);
            cell(ui, entry, |ui| {
                value(ui, clock(at as f64, "%d/%m %H:%M:%S"));
            });
            cell(ui, age, |ui| {
                value(ui, health::duration(now_ms.saturating_sub(at)))
            });
            cell(ui, spent, |ui| value(ui, unsigned(p.cost.0)));
        },
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use bot_core::Amount;

    use super::*;
    use crate::audit::tests::fixture;

    fn sync(block: u64, reserve0: u128, reserve1: u128) -> PairEvent {
        PairEvent {
            pair: "0xp".into(),
            kind: PairEventKind::Sync {
                reserve0: Amount(reserve0),
                reserve1: Amount(reserve1),
            },
            block_number: block,
            block_hash: String::new(),
            tx_hash: String::new(),
            tx_index: 0,
            log_index: 0,
            event_time_ms: block as i64 * BLOCK_MS,
            available_at_ms: 0,
            seq: 0,
        }
    }

    #[test]
    fn prices_are_percent_over_what_the_bot_paid() {
        let mut trade = fixture().trades[0].clone();
        // Sorts before WBNB, so reserve0 is the token.
        trade.token = "0x1111111111111111111111111111111111111111".into();
        (trade.buy.wei, trade.buy.tokens, trade.buy.block) = (10, 100, 10);
        (trade.sell.wei, trade.sell.tokens, trade.sell.block) = (20, 100, 32);
        let events = [sync(10, 1000, 100), sync(30, 1000, 150)];

        let data = chart_data(&events, &trade).unwrap();

        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(data.price[0][1], 0.0) && near(data.price[1][1], 50.0));
        assert!(near(data.sell[1], 100.0) && !data.lost);
        assert_eq!(data.buy[0], (10 * BLOCK_MS) as f64);
        assert_eq!(data.sell[0], (32 * BLOCK_MS) as f64);

        // Times and blocks from a damaged log.
        let mut absurd = trade.clone();
        (absurd.buy.at_ms, absurd.sell.at_ms) = (i64::MIN, i64::MAX);
        (absurd.buy.block, absurd.sell.block) = (u64::MAX, 1);
        window(&absurd);
        chart_data(&events, &absurd).unwrap();

        trade.sell.wei = 0;
        let lost = chart_data(&events, &trade).unwrap();
        assert!(lost.lost && near(lost.sell[1], 50.0));
        assert!(chart_data(&[], &trade).is_err());

        // Sorts after WBNB: the reserves swap.
        trade.token = "0xffffffffffffffffffffffffffffffffffffffff".into();
        let swapped = chart_data(&[sync(10, 100, 1000)], &trade).unwrap();
        assert!(near(swapped.price[0][1], 0.0));
    }

    #[test]
    fn every_refusal_and_exit_the_bot_writes_has_words() {
        use bot_core::RejectReason::{self, *};

        let rules = [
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
        ];
        // Fails to compile when a rule is added, to force its translation here.
        let _ = |r: RejectReason| match r {
            KillSwitch | DailyLossLock | MaxSpend | RiskBudget | Expiry | MaxOpenPositions
            | TokenExposure | MissingData | StaleData | LowLiquidity | HighTax | NoSellEvidence
            | NoPosition | SellTooLarge => (),
        };
        for rule in rules {
            let raw = format!("{rule:?}");
            assert_ne!(refusal(&raw), raw);
            assert_ne!(refusal(&format!("risk: {raw}")), format!("risk: {raw}"));
        }
        for raw in [
            "unknown pair",
            "token not in pair",
            "pair has no reserves yet",
            "no position to sell",
            "no block observed yet",
            "execution block reserves unavailable",
        ] {
            assert_ne!(refusal(raw), raw);
        }
        for raw in ["take_profit", "stop_loss", "time_limit", "liquidity_drop"] {
            assert_ne!(exit_reason(&format!("exit:{raw}"), "filled"), raw);
        }
        assert_eq!(refusal("SomethingNew"), "SomethingNew");
        assert_eq!(exit_reason("exit:new_rule", "filled"), "new_rule");
        assert_eq!(
            exit_reason("exit:take_profit", "rugged"),
            "meta de lucro · liquidez retirada: perda total"
        );
        assert_eq!(
            short("0x195f2b2f7dc34206c2c5d580bb0aa6cacfd75c24"),
            "0x195f…5c24"
        );
    }
}

//! "Robô ao vivo": the run's totals, its result and days, decisions, trades and the price
//! chart of one trade. It only draws what the reader and the chart loader already hold.

use std::ops::RangeInclusive;

use bot_core::{PairEvent, PairEventKind};
use chrono::{DateTime, Local};
use eframe::egui::{
    self, Align, Align2, Key, Layout, Pos2, Rect, RichText, Role, ScrollArea, Sense, Shape, Stroke,
    StrokeKind, TextWrapMode, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};
use egui_plot::{
    AxisHints, GridInput, GridMark, HLine, HoverPosition, LineStyle, MarkerShape, Plot, PlotPoint,
    Points, Text,
};

use crate::audit::{Ledger, Trade, Verdict};
use crate::candles::{self, Candle, GAIN, LOSS};
use crate::controls;
use crate::health::{self, Snapshot, State, bnb};
use crate::money::{self, Amounts, Currency, Money, Rates};
use crate::{AMBER, EDGE, MUTED, PANEL, TEXT, card_frame, muted, state_icon};

/// WBNB; the factory orders a pair's tokens by address, which tells which reserve is which.
const WBNB: &str = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c";
/// Time between BSC blocks, as `config/sim.toml` has it.
const BLOCK_MS: i64 = 450;
/// A difference with `status.json` shorter than this is a line still being written.
const DIFFERENCE_GRACE_MS: i64 = 30_000;
const ROW: f32 = 24.0;
const PLOT_HEIGHT: f32 = 162.0;
/// The cards beside each other under the summary.
const BLOCK_HEIGHT: f32 = 240.0;
const DAYS_WIDTH: f32 = 230.0;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Tab {
    #[default]
    Decisions,
    Trades,
    Open,
}

/// Identifies a closed trade: its pair and when it closed.
pub type TradeKey = (String, i64);

#[derive(Default)]
pub struct View {
    pub tab: Tab,
    selected: Option<TradeKey>,
    /// A trade just selected, for the loader to fetch.
    pub wanted: Option<Trade>,
}

impl View {
    pub fn select(&mut self, trade: &Trade) {
        self.selected = Some(key(trade));
        self.wanted = Some(trade.clone());
    }
}

pub fn key(trade: &Trade) -> TradeKey {
    (trade.pair.clone(), trade.sell.at_ms)
}

/// The price of one trade's pair, relative to what the bot paid.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartData {
    /// `[event time ms, percent over the buy price]`.
    pub price: Vec<[f64; 2]>,
    /// Candles of `price` up to the sale and after it, `step_ms` apart.
    pub held: Vec<Candle<f64>>,
    pub after: Vec<Candle<f64>>,
    pub step_ms: i64,
    pub buy: [f64; 2],
    pub sell: [f64; 2],
    /// The sell brought nothing back; its marker sits on the last price.
    pub lost: bool,
}

pub struct Chart {
    pub key: TradeKey,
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
    let (Some(first), Some(last)) = (price.first(), price.last()) else {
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
    let points: Vec<(i64, f64)> = price.iter().map(|p| (p[0] as i64, p[1])).collect();
    let step_ms = candles::interval(first[0] as i64, last[0] as i64);
    let offset = candles::local_offset_ms(first[0] as i64);
    let (held, after) = candles::split(&points, sold_at as i64, step_ms, offset);
    Ok(ChartData {
        sell: [sold_at, sell_percent],
        held,
        after,
        step_ms,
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
        currency,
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
    let data = snapshot.and_then(|s| Some((s, s.ledger.as_deref()?, s.amounts.as_deref()?)));
    let Some((snapshot, ledger, amounts)) = data else {
        ui.label(muted(if snapshot.is_none() {
            "Lendo os dados…"
        } else {
            "Nenhuma execução registrada. Inicie o robô em Controles."
        }));
        return;
    };
    let currency = amounts.shown(*currency);
    summary(ui, ledger, amounts, currency);
    if let Some(since) = snapshot.total_differs_since
        && now_ms - since > DIFFERENCE_GRACE_MS
    {
        difference(ui, snapshot, ledger, currency, now_ms - since);
    }
    if ui.input(|i| i.key_pressed(Key::Escape)) {
        view.selected = None;
    }
    let selected = view
        .selected
        .as_ref()
        .and_then(|k| ledger.trades.iter().position(|t| &key(t) == k));
    let size = vec2(ui.available_width(), BLOCK_HEIGHT);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Min), |ui| {
        let left = ui.available_width() - DAYS_WIDTH - ui.spacing().item_spacing.x;
        block(ui, left, |ui| {
            match selected.and_then(|i| Some((i, ledger.trades.get(i)?))) {
                Some((i, trade)) => {
                    let chart = chart.filter(|c| c.key == key(trade));
                    let result = amounts.trades.get(i).copied().unwrap_or_default();
                    if price_card(ui, trade, result, currency, chart) {
                        view.selected = None;
                    }
                }
                None => curve_card(ui, amounts, currency),
            }
        });
        block(ui, DAYS_WIDTH, |ui| {
            days(ui, snapshot, amounts, currency);
        });
    });
    lists(ui, ledger, amounts, currency, view, now_ms);
}

/// A card of the row under the summary; its height does not follow what it holds.
fn block(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui)) {
    let size = vec2(width, BLOCK_HEIGHT);
    ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
        card_frame(EDGE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(BLOCK_HEIGHT - 26.0);
            ui.spacing_mut().item_spacing.y = 4.0;
            add(ui);
        });
    });
}

/// Where the run stands: what is left, what was gained and what was lost.
fn summary(ui: &mut Ui, ledger: &Ledger, amounts: &Amounts, currency: Currency) {
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 2.0;
        let since = ledger.run.as_ref().map_or_else(String::new, |run| {
            format!(" · desde {}", health::when(run.from_ms))
        });
        ui.label(muted(format!("Resultado da execução{since}")));
        let lost = amounts.net.less_as_shown(amounts.gains);
        let losers = ledger.trades.len() - amounts.winners;
        let net = match amounts.net.units(currency).signum() {
            1 => "Lucro líquido",
            -1 => "Prejuízo líquido",
            _ => "Resultado líquido",
        };
        ui.horizontal_top(|ui| {
            figure(ui, net, amounts.net, currency, 28.0, None);
            ui.add_space(36.0);
            let closed = plural(ledger.trades.len(), "trade", "trades");
            let note = format!("{} de {closed} com lucro", amounts.winners);
            figure(ui, "Lucro total", amounts.gains, currency, 20.0, Some(note));
            ui.add_space(36.0);
            let trades = plural(losers, "trade", "trades");
            let note = format!("{trades} com prejuízo, mais taxas de ordens que falharam");
            figure(ui, "Perda total", lost, currency, 20.0, Some(note));
        });
        ui.label(muted(match (amounts.rates, currency) {
            (Rates::Ready, Currency::Usdt) => {
                "Fictício · Cada resultado convertido pelo preço do BNB na hora · \
                 não inclui a variação do BNB investido"
            }
            (Rates::Ready, Currency::Bnb) => "Fictício · valores exatos do registro, em BNB",
            (Rates::Loading, _) => "Fictício · Lendo o preço do BNB: valores em BNB por enquanto",
            (Rates::Missing, _) => "Sem preço do BNB para todo o período: valores em BNB",
        }));
        let Money { wei, micro_usdt } = amounts.net;
        if amounts.rates == Rates::Ready && wei.signum() != micro_usdt.signum() {
            ui.label(RichText::new(SIGN_CHANGES).color(AMBER).size(13.0));
        }
    });
}

const SIGN_CHANGES: &str =
    "O sinal muda entre USDT e BNB porque cada trade usa a cotação da sua hora.";

/// One named amount of the summary.
fn figure(
    ui: &mut Ui,
    name: &str,
    money: Money,
    currency: Currency,
    size: f32,
    note: Option<String>,
) {
    ui.vertical(|ui| {
        ui.label(muted(name));
        ui.horizontal(|ui| {
            direction(ui, money.units(currency));
            let text = money::named(money, currency);
            ui.label(RichText::new(text).color(TEXT).size(size));
        });
        if let Some(note) = note {
            ui.label(muted(note));
        }
    });
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A triangle up for gain, down for loss; the sign beside it says the same.
fn direction(ui: &mut Ui, units: i128) {
    let (rect, _) = ui.allocate_exact_size(vec2(11.0, 11.0), Sense::hover());
    if units == 0 {
        return;
    }
    let (color, tip, base) = if units > 0 {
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

/// The log against `status.json`: a matter of the bot's files, which are in BNB.
fn difference(ui: &mut Ui, snapshot: &Snapshot, ledger: &Ledger, currency: Currency, for_ms: i64) {
    let Some(run) = &snapshot.run else {
        return;
    };
    let since = health::duration(for_ms);
    let text = if currency == Currency::Bnb {
        let logged = bnb(ledger.result_since(run.day_start_ms));
        let status = run
            .today_result_wei
            .parse()
            .map_or_else(|_| "ilegível".to_owned(), bnb);
        format!("O total do registro ({logged}) difere do status do robô ({status}) há {since}.")
    } else {
        format!("O total do registro difere do status do robô há {since}. Veja os valores em BNB.")
    };
    ui.horizontal(|ui| {
        state_icon(ui, State::Warn);
        ui.label(RichText::new(text).color(AMBER));
    });
}

/// The bot's day on top, even before its first order; the earlier ones under it.
fn days(ui: &mut Ui, snapshot: &Snapshot, amounts: &Amounts, currency: Currency) {
    let today = snapshot.run.as_ref().map(|r| r.day_start_ms);
    ui.label(muted("Dia do robô"));
    match today {
        Some(start) => {
            let total = amounts.since(start);
            ui.horizontal(|ui| {
                direction(ui, total.units(currency));
                let text = money::named(total, currency);
                ui.label(RichText::new(text).color(TEXT).size(20.0));
            });
            ui.label(muted(format!("desde {}", health::when(start))));
        }
        None => {
            ui.label(muted("Sem status"));
        }
    }
    ui.separator();
    ui.label(muted("Dias anteriores"));
    let earlier: Vec<(i64, Money)> = amounts
        .days
        .range(..today.unwrap_or(i64::MAX))
        .rev()
        .map(|(start, money)| (*start, *money))
        .collect();
    if earlier.is_empty() {
        ui.label(muted("Nenhum ainda."));
        return;
    }
    ScrollArea::vertical()
        .id_salt("days")
        .auto_shrink(false)
        .show_rows(ui, ROW, earlier.len(), |ui, range| {
            for (start, money) in earlier.iter().take(range.end).skip(range.start) {
                ui.horizontal(|ui| {
                    ui.set_min_height(ROW);
                    ui.label(muted(health::when(*start)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        value(ui, money::named(*money, currency));
                        direction(ui, money.units(currency));
                    });
                });
            }
        });
}

/// "08/12 14:00 a 15:00" and the four values of a candle.
fn candle_words<T: Copy>(candle: &Candle<T>, write: impl Fn(T) -> String) -> String {
    format!(
        "{} a {}\nabertura {}\nmáxima {}\nmínima {}\nfechamento {}",
        clock(candle.from_ms as f64, "%d/%m %H:%M:%S"),
        clock(candle.to_ms as f64, "%H:%M:%S"),
        write(candle.open),
        write(candle.high),
        write(candle.low),
        write(candle.close),
    )
}

/// What the candles of an interval are called, with how to read them.
fn candle_key(step_ms: i64) -> String {
    format!(
        "velas de {} · vazia: alta · cheia: baixa",
        candles::interval_name(step_ms)
    )
}

fn curve_card(ui: &mut Ui, amounts: &Amounts, currency: Currency) {
    ui.horizontal(|ui| {
        let title = format!("Resultado acumulado ({})", currency.name());
        ui.label(RichText::new(title).color(TEXT).strong());
        if !amounts.curve(currency).is_empty() {
            ui.label(muted(candle_key(amounts.curve_step_ms)));
        }
    });
    let candles = amounts.curve(currency);
    if candles.is_empty() {
        ui.label(muted(
            "Nenhuma ordem liquidada ainda. As velas aparecem com a primeira.",
        ));
        return;
    }
    let decimals = if currency == Currency::Usdt { 2 } else { 3 };
    let y = move |mark: GridMark| decimal(mark.value, places(mark.step_size).max(decimals));
    plot(("curve", currency.name()), PLOT_HEIGHT + 18.0, y)
        .label_formatter(move |hover| {
            let candle = candles::at(candles, hovered(hover).x as i64)?;
            Some(candle_words(candle, |units| {
                money::named(Money::in_unit(currency, units), currency)
            }))
        })
        .include_y(0.0)
        .show(ui, |plot| {
            plot.hline(
                HLine::new("zero", 0.0)
                    .color(MUTED)
                    .width(1.0)
                    .allow_hover(false),
            );
            let drawn = candles
                .iter()
                .map(|c| c.map(|units| Money::drawn(currency, units)));
            candles::draw(plot, drawn, false);
        });
}

/// Returns whether the user closed the chart.
fn price_card(
    ui: &mut Ui,
    trade: &Trade,
    (result, rate): (Money, Option<f64>),
    currency: Currency,
    chart: Option<&Chart>,
) -> bool {
    let mut closed = false;
    let data = chart.map(|c| &c.data);
    ui.horizontal(|ui| {
        ui.label(RichText::new(short(&trade.pair)).color(TEXT).strong());
        copy_button(ui, &trade.pair);
        direction(ui, result.units(currency));
        value(ui, money::named(result, currency));
        if let Some(rate) = rate.filter(|_| currency == Currency::Usdt) {
            ui.label(muted(format!("1 BNB = {} USDT na saída", decimal(rate, 2))));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            closed = ui.button("Voltar ao resultado").clicked();
        });
    });
    let mut about = format!(
        "Preço sobre a compra · saída: {}",
        exit_reason(&trade.exit, &trade.outcome)
    );
    if let Some(Ok(data)) = data {
        about = format!("{about} · {}", candle_key(data.step_ms));
    }
    ui.add(egui::Label::new(muted(about)).truncate());
    // The same height while the price is read, so nothing moves when it arrives.
    let size = vec2(ui.available_width(), PLOT_HEIGHT);
    ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
        ui.set_min_height(PLOT_HEIGHT);
        match data {
            None => {
                ui.label(muted("Carregando o preço…"));
            }
            Some(Err(e)) => {
                ui.label(muted(
                    "Preço deste trade indisponível. Clique no trade de novo para tentar outra vez.",
                ))
                .on_hover_text(e);
            }
            Some(Ok(data)) => price(ui, trade, data),
        }
    });
    closed
}

fn price(ui: &mut Ui, trade: &Trade, data: &ChartData) {
    let sold = if data.lost {
        "venda: perda total"
    } else {
        "venda"
    };
    // A marker near the right edge is named to its left, so the name is not cut off.
    let candles = || data.held.iter().chain(&data.after);
    let first = candles().map(|c| c.from_ms).min().unwrap_or(0) as f64;
    let last = candles().map(|c| c.to_ms).max().unwrap_or(0) as f64;
    let near_edge = first + (last - first) * 0.75;
    let percent = |v: f64| format!("{}%", decimal(v, 1));
    let y = |mark: GridMark| format!("{}%", decimal(mark.value, places(mark.step_size)));
    // Room above the highest candle for the label of what came after.
    let (bottom, top) = data
        .held
        .iter()
        .chain(&data.after)
        .fold((0.0f64, 0.0f64), |(bottom, top), c| {
            (bottom.min(c.low), top.max(c.high))
        });
    let head = top + (top - bottom) * 0.18;
    plot(("price", key(trade)), PLOT_HEIGHT, y)
        .label_formatter(|hover| {
            let at = hovered(hover).x as i64;
            if let Some(candle) = candles::at(&data.held, at) {
                return Some(candle_words(candle, percent));
            }
            let candle = candles::at(&data.after, at)?;
            Some(format!("Após a venda\n{}", candle_words(candle, percent)))
        })
        .include_y(0.0)
        .include_y(head)
        .show(ui, |plot| {
            plot.hline(
                HLine::new("preço da compra", 0.0)
                    .color(MUTED)
                    .width(1.5)
                    .style(LineStyle::dashed_loose())
                    .allow_hover(false),
            );
            candles::draw(plot, data.held.iter().copied(), false);
            candles::draw(plot, data.after.iter().copied(), true);
            if let Some(last) = data.after.last() {
                let place = PlotPoint::new(last.to_ms as f64, head);
                let text = muted("Após a venda");
                plot.text(Text::new("após", place, text).anchor(Align2::RIGHT_TOP));
            }
            for (at, name, shape) in [
                (data.buy, "compra", MarkerShape::Circle),
                (data.sell, sold, MarkerShape::Diamond),
            ] {
                plot.points(
                    Points::new(name, vec![at])
                        .shape(shape)
                        .color(TEXT)
                        .radius(5.0)
                        .allow_hover(false),
                );
                let (label, anchor) = if at[0] > near_edge {
                    (format!("{name}  "), Align2::RIGHT_BOTTOM)
                } else {
                    (format!("  {name}"), Align2::LEFT_BOTTOM)
                };
                let label = RichText::new(label).color(TEXT).size(13.0);
                let place = PlotPoint::new(at[0], at[1]);
                plot.text(Text::new(name, place, label).anchor(anchor));
            }
        });
}

fn plot<'a>(
    id: impl std::hash::Hash + std::fmt::Debug,
    height: f32,
    y: impl Fn(GridMark) -> String + 'a,
) -> Plot<'a> {
    let time = |mark: GridMark, range: &RangeInclusive<f64>| {
        let long = range.end() - range.start() > 20.0 * 3_600_000.0;
        clock(mark.value, if long { "%d/%m %H:%M" } else { "%H:%M" })
    };
    // Labels in the muted ink at full strength: faded ones are unreadable.
    Plot::new(id)
        .height(height)
        .show_background(false)
        .grid_color(EDGE)
        // The wheel scrolls the lists, not the chart; drag and double click still work.
        .allow_scroll(false)
        .x_grid_spacer(time_marks)
        .y_grid_spacer(value_marks)
        .custom_x_axes(vec![
            AxisHints::new_x()
                .formatter(time)
                .tick_label_color(MUTED)
                .label_spacing(20.0..=21.0),
        ])
        .custom_y_axes(vec![
            AxisHints::new_y()
                .formatter(move |mark, _| y(mark))
                .tick_label_color(MUTED)
                .label_spacing(14.0..=15.0),
        ])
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

fn lists(
    ui: &mut Ui,
    ledger: &Ledger,
    amounts: &Amounts,
    currency: Currency,
    view: &mut View,
    now_ms: i64,
) {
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
        if view.tab == Tab::Trades && !ledger.trades.is_empty() {
            ui.label(muted("Clique num trade para ver o preço. Esc fecha."));
        }
    });
    // A closed trade's chart never sits above another list.
    if view.tab != Tab::Trades {
        view.selected = None;
    }
    match view.tab {
        Tab::Decisions => decisions(ui, ledger, amounts, currency),
        Tab::Trades => trades(ui, ledger, amounts, currency, view),
        Tab::Open => positions(ui, ledger, amounts, currency, now_ms),
    }
}

/// A column: its header, whether it holds numbers (right aligned), and its width; zero
/// takes what the others leave.
struct Column {
    name: String,
    number: bool,
    width: f32,
}

fn text_column(name: &str, width: f32) -> Column {
    Column {
        name: name.to_owned(),
        number: false,
        width,
    }
}

fn number_column(name: impl Into<String>, width: f32) -> Column {
    Column {
        name: name.into(),
        number: true,
        width,
    }
}

fn columns(columns: &[Column], row: Rect) -> Vec<Rect> {
    let fixed: f32 = columns.iter().map(|c| c.width).sum();
    let flexible = (row.width() - fixed).max(80.0);
    let mut x = row.left() + 6.0;
    columns
        .iter()
        .map(|c| {
            let width = if c.width == 0.0 {
                flexible - 12.0
            } else {
                c.width
            };
            let rect = Rect::from_min_size(Pos2::new(x, row.top()), vec2(width, row.height()));
            x += width;
            rect
        })
        .collect()
}

fn cell(ui: &mut Ui, rect: Rect, number: bool, add: impl FnOnce(&mut Ui)) {
    let (layout, rect) = if number {
        // Air between a number and what follows it.
        let rect = rect.with_max_x(rect.max.x - 14.0);
        (Layout::right_to_left(Align::Center), rect)
    } else {
        (Layout::left_to_right(Align::Center), rect)
    };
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
    cell(ui, rect, false, |ui| {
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

/// A header and only the rows in view; `row` gets the index, newest first. `id` names the
/// list's scroll position, which a change of headers must not lose.
fn table(
    ui: &mut Ui,
    id: &str,
    heads: &[Column],
    len: usize,
    empty: &str,
    mut row: impl FnMut(&mut Ui, usize),
) {
    if len == 0 {
        ui.label(muted(empty));
        return;
    }
    // A selectable label takes the click that belongs to its row.
    ui.style_mut().interaction.selectable_labels = false;
    let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    for (rect, column) in columns(heads, header).into_iter().zip(heads) {
        cell(ui, rect, column.number, |ui| {
            let label = ui.label(muted(&column.name));
            if column.name == CONFIDENCE {
                label.on_hover_text("Nota do modelo; não é a chance de lucro");
            }
        });
    }
    ui.spacing_mut().item_spacing.y = 2.0;
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink(false)
        .show_rows(ui, ROW, len, |ui, range| {
            for i in range {
                row(ui, len - 1 - i);
            }
        });
}

const CONFIDENCE: &str = "Confiança do modelo";

/// A purchase a normal rule skipped: nothing is wrong.
fn skipped_icon(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
    let center = rect.center();
    ui.painter().circle_filled(center, 7.5, MUTED);
    let ends = [center - vec2(3.5, 0.0), center + vec2(3.5, 0.0)];
    ui.painter().line_segment(ends, Stroke::new(1.8, PANEL));
}

fn decisions(ui: &mut Ui, ledger: &Ledger, amounts: &Amounts, currency: Currency) {
    let heads = [
        text_column("Hora", 120.0),
        text_column("Par", 160.0),
        text_column("Decisão", 120.0),
        text_column("Motivo", 0.0),
        number_column(CONFIDENCE, 150.0),
        number_column(format!("Ganho estimado ({})", currency.name()), 170.0),
    ];
    table(
        ui,
        "decisions",
        &heads,
        ledger.decisions.len(),
        "Nenhuma decisão de compra ainda. O robô decide quando aparece um par novo.",
        |ui, i| {
            let Some(d) = ledger.decisions.get(i) else {
                return;
            };
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            let [at, pair, verdict, why, chance, expected] = columns(&heads, rect)[..] else {
                return;
            };
            cell(ui, at, false, |ui| {
                value(ui, clock(d.at_ms as f64, "%d/%m %H:%M:%S"))
            });
            pair_cell(ui, pair, &d.pair);
            let (state, word, reason) = match &d.verdict {
                Verdict::Bought => (Some(State::Ok), "comprou", ""),
                Verdict::Waiting => (Some(State::Unknown), "enviada", ""),
                Verdict::Refused(rule) => (None, "recusou", refusal(rule)),
                // An order its own limits skipped is routine; anything else failed.
                Verdict::Failed(outcome) => {
                    let routine = matches!(outcome.as_str(), "failed_slippage" | "expired");
                    let state = (!routine).then_some(State::Problem);
                    (state, "não comprou", failure(outcome))
                }
            };
            cell(ui, verdict, false, |ui| {
                match state {
                    Some(state) => state_icon(ui, state),
                    None => skipped_icon(ui),
                }
                value(ui, word);
            });
            cell(ui, why, false, |ui| value(ui, reason));
            cell(ui, chance, true, |ui| {
                value(
                    ui,
                    d.chance
                        .map_or_else(|| "–".into(), |c| format!("{}%", decimal(c * 100.0, 0))),
                );
            });
            cell(ui, expected, true, |ui| {
                let money = amounts.decisions.get(i).copied().flatten();
                value(
                    ui,
                    money.map_or_else(|| "–".into(), |m| money::number(m, currency)),
                );
            });
        },
    );
}

fn trades(ui: &mut Ui, ledger: &Ledger, amounts: &Amounts, currency: Currency, view: &mut View) {
    let heads = [
        text_column("Par", 160.0),
        text_column("Entrada", 120.0),
        text_column("Saída", 120.0),
        text_column("Motivo da saída", 0.0),
        number_column(format!("Resultado ({})", currency.name()), 170.0),
    ];
    let empty = if ledger.book.positions().next().is_some() {
        "Nenhum trade fechado ainda. O primeiro aparece quando o robô vender uma posição aberta."
    } else {
        "Nenhum trade fechado ainda. O primeiro aparece depois da primeira compra e venda."
    };
    table(ui, "trades", &heads, ledger.trades.len(), empty, |ui, i| {
        let Some(t) = ledger.trades.get(i) else {
            return;
        };
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
        response.widget_info(|| {
            let name = format!(
                "Ver o preço do trade {} que saiu em {}",
                short(&t.pair),
                clock(t.sell.at_ms as f64, "%d/%m %H:%M:%S")
            );
            WidgetInfo::labeled(Role::Button, true, name)
        });
        if view.selected.as_ref() == Some(&key(t)) {
            ui.painter()
                .rect_filled(rect, 4.0, ui.visuals().selection.bg_fill);
        } else if response.hovered() {
            ui.painter().rect_filled(rect, 4.0, EDGE);
        }
        if response.has_focus() {
            let ring = Stroke::new(2.0, TEXT);
            ui.painter()
                .rect_stroke(rect, 4.0, ring, StrokeKind::Inside);
        }
        if response.gained_focus() {
            response.scroll_to_me(None);
        }
        // Enter and Space on a focused row count as a click.
        if response.clicked() {
            view.select(t);
        }
        let [pair, entry, exit, why, result] = columns(&heads, rect)[..] else {
            return;
        };
        pair_cell(ui, pair, &t.pair);
        cell(ui, entry, false, |ui| {
            value(ui, clock(t.buy.at_ms as f64, "%d/%m %H:%M:%S"))
        });
        cell(ui, exit, false, |ui| {
            value(ui, clock(t.sell.at_ms as f64, "%d/%m %H:%M:%S"))
        });
        cell(ui, why, false, |ui| {
            value(ui, exit_reason(&t.exit, &t.outcome))
        });
        cell(ui, result, true, |ui| {
            let money = amounts.trades.get(i).copied().unwrap_or_default().0;
            value(ui, money::number(money, currency));
            direction(ui, money.units(currency));
        });
    });
}

fn positions(ui: &mut Ui, ledger: &Ledger, amounts: &Amounts, currency: Currency, now_ms: i64) {
    let open: Vec<_> = ledger.book.positions().collect();
    let heads = [
        text_column("Par", 160.0),
        text_column("Entrada", 120.0),
        text_column("Aberta há", 120.0),
        number_column(format!("Investido na entrada ({})", currency.name()), 230.0),
        text_column("", 0.0),
    ];
    table(
        ui,
        "open",
        &heads,
        open.len(),
        "Nenhuma posição aberta agora.",
        |ui, i| {
            let Some(p) = open.get(i) else {
                return;
            };
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            let [pair, entry, age, spent, _] = columns(&heads, rect)[..] else {
                return;
            };
            let at = ledger
                .entry(&p.pair)
                .map_or(p.opened_cursor.available_at_ms, |leg| leg.at_ms);
            pair_cell(ui, pair, &p.pair);
            cell(ui, entry, false, |ui| {
                value(ui, clock(at as f64, "%d/%m %H:%M:%S"));
            });
            cell(ui, age, false, |ui| {
                value(ui, health::duration(now_ms.saturating_sub(at)))
            });
            cell(ui, spent, true, |ui| {
                let money = amounts.open.get(&p.pair).copied().unwrap_or_default();
                value(ui, money::number(money, currency).replace('+', ""));
            });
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

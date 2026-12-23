//! "Robô ao vivo": the paper wallet, its result and days, and the lists of decisions, trades
//! and open positions, each row opening its details. It only draws what the reader and the
//! chart loader already hold.

use std::ops::RangeInclusive;

use bot_core::{PairEvent, PairEventKind};
use chrono::{DateTime, Local};
use eframe::egui::{
    self, Align, Align2, Button, Layout, Pos2, Rect, RichText, Role, ScrollArea, Sense, Shape,
    Stroke, StrokeKind, TextWrapMode, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};
use egui_plot::{
    AxisHints, GridInput, GridMark, HLine, HoverPosition, LineStyle, MarkerShape, Plot, PlotPoint,
    Points, Text,
};

use crate::audit::{Ledger, OrderKey, Trade, Verdict};
use crate::candles::{self, Candle, GAIN, LOSS};
use crate::controls::{self, Outcome};
use crate::detail;
use crate::health::{self, Rebuild, Snapshot, State, bnb};
use crate::money::{self, Amounts, Currency, Money, Rates, RealMoney};
use crate::wallet::{Book, Wallet};
use crate::{AMBER, EDGE, MUTED, PANEL, TEXT, card_frame, muted, state_icon};

/// WBNB; the factory orders a pair's tokens by address, which tells which reserve is which.
const WBNB: &str = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c";
/// Time between BSC blocks, as `config/sim.toml` has it.
const BLOCK_MS: i64 = 450;
/// A difference with `status.json` shorter than this is a line still being written.
const DIFFERENCE_GRACE_MS: i64 = 30_000;
const ROW: f32 = 24.0;
const PLOT_HEIGHT: f32 = 162.0;
const CURVE_HEIGHT: f32 = 136.0;
/// The cards beside each other under the wallet.
const BLOCK_HEIGHT: f32 = 196.0;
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

/// What the details window shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Opened {
    Decision(OrderKey),
    Trade(TradeKey),
    /// An open position, by its pair and entry instant.
    Position(String, i64),
}

/// A question about the wallet, waiting for an answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Dialog {
    Reset,
    Edit { text: String, error: Option<String> },
}

#[derive(Default)]
pub struct View {
    pub tab: Tab,
    pub opened: Option<Opened>,
    /// A trade just opened, for the loader to fetch.
    pub wanted: Option<Trade>,
    pub dialog: Option<Dialog>,
    /// A new wallet to write down, picked up by the window.
    pub wallet: Option<Wallet>,
    /// How the last write of the wallet ended.
    pub wallet_outcome: Option<Outcome>,
    /// The second run is on screen, not the main one.
    pub proof: bool,
}

impl View {
    pub fn open_trade(&mut self, trade: &Trade) {
        self.opened = Some(Opened::Trade(key(trade)));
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

#[derive(Clone)]
pub struct Chart {
    pub key: TradeKey,
    pub data: Result<ChartData, String>,
    /// The token's decimals, from its snapshots: `None` while looked up, `Some(None)` when
    /// they hold none, and then token amounts are not shown.
    pub decimals: Option<Option<u8>>,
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
        run_selector(ui, view, snapshot.is_some_and(|s| s.proof.is_some()));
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
    // The stop button above is the main one's; what follows is the run on screen.
    let shown = snapshot.map(|s| match s.proof.as_deref() {
        Some(proof) if view.proof => proof,
        _ => s,
    });
    if let Some(proof) = shown.filter(|_| view.proof) {
        proof_line(ui, proof, now_ms);
    }
    let rebuild = shown.and_then(|s| s.rebuild);
    if let Some(rebuild) = rebuild {
        rebuild_line(ui, rebuild);
    }
    let data = shown.and_then(|s| Some((s, s.ledger.as_deref()?, s.book.as_deref()?)));
    let Some((snapshot, log, book)) = data else {
        ui.label(muted(if snapshot.is_none() {
            "Lendo os dados…"
        } else {
            "Nenhuma execução registrada. Inicie o robô em Controles."
        }));
        return;
    };
    let currency = book.amounts.shown(*currency);
    wallet_card(ui, view, book, currency);
    // The log against the bot's own status is about the whole run, not about the wallet.
    if let Some(since) = snapshot.total_differs_since
        && rebuild.is_none()
        && now_ms - since > DIFFERENCE_GRACE_MS
    {
        difference(ui, snapshot, log, currency, now_ms - since);
    }
    let size = vec2(ui.available_width(), BLOCK_HEIGHT);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Min), |ui| {
        let left = ui.available_width() - DAYS_WIDTH - ui.spacing().item_spacing.x;
        block(ui, left, |ui| {
            curve_card(ui, book, currency, view, rebuild.is_some());
        });
        block(ui, DAYS_WIDTH, |ui| {
            days(ui, snapshot, book, currency);
        });
    });
    lists(ui, book, currency, view, now_ms, rebuild.is_some());
    // Drawn last, so a row clicked in this frame has its details in this frame.
    detail::show(ui.ctx(), book, view, chart, currency, now_ms);
    detail::wallet_dialog(ui.ctx(), book, view, currency, now_ms);
}

/// Which run is on screen; nothing without a second one.
fn run_selector(ui: &mut Ui, view: &mut View, two: bool) {
    let before = view.proof;
    view.proof &= two;
    if two {
        ui.add_space(8.0);
        ui.label(muted("Dinheiro fictício nas duas:"));
        for (proof, name) in [(false, "Teste principal"), (true, "Prova na rede")] {
            let button = Button::new(name).selected(view.proof == proof);
            if ui.add(button).clicked() {
                view.proof = proof;
            }
        }
    }
    // What was open or asked belongs to the other run.
    if view.proof != before {
        view.opened = None;
        view.wanted = None;
        view.dialog = None;
        view.wallet_outcome = None;
    }
}

fn proof_line(ui: &mut Ui, proof: &Snapshot, now_ms: i64) {
    let (state, word) = health::run_state(proof, now_ms);
    ui.horizontal(|ui| {
        state_icon(ui, state);
        ui.label(muted(format!(
            "Prova na rede ({word}): segunda execução com dinheiro fictício; cada ordem é \
             conferida na rede e nada é enviado."
        )));
    });
}

/// One line for a run on its way back to the present: how far it got and what is left.
fn rebuild_line(ui: &mut Ui, rebuild: Rebuild) {
    let text = rebuild.at_ms.map_or_else(
        || "Reconstruindo o histórico: lendo o que está gravado.".to_owned(),
        |at| {
            let time = rebuild.eta_ms.map_or_else(
                || "calculando o tempo".to_owned(),
                |ms| format!("cerca de {} min para terminar", (ms + 59_999) / 60_000),
            );
            format!(
                "Reconstruindo o histórico: chegou a {} · faltam {} de histórico · {time}",
                health::when(at),
                health::duration(rebuild.left_ms),
            )
        },
    );
    ui.horizontal(|ui| {
        if rebuild.at_ms.is_some() {
            ui.add(egui::ProgressBar::new(rebuild.done).desired_width(160.0));
        }
        ui.add(egui::Label::new(RichText::new(text).color(TEXT).size(14.0)).wrap());
    });
}

/// Said where something is empty because the wallet was reset; false when it never was.
fn reset_note(ui: &mut Ui, book: &Book, view: &mut View, rebuilding: bool) -> bool {
    let wallet = book.stored.wallet;
    if wallet.since_ms == 0 {
        return false;
    }
    let said = format!(
        "Carteira zerada em {}: só contam os trades a partir daí; os anteriores continuam \
         guardados.",
        health::when(wallet.since_ms)
    );
    ui.add(egui::Label::new(muted(said)).wrap());
    if rebuilding {
        let later = "Os novos trades aparecem depois que o histórico for reconstruído.";
        ui.add(egui::Label::new(muted(later)).wrap());
    }
    // Only where going back undoes the reset, not a change of the starting value.
    let back = book
        .stored
        .previous
        .filter(|p| p.since_ms != wallet.since_ms);
    if let Some(back) = back
        && ui.button("Desfazer").clicked()
    {
        view.wallet = Some(back);
    }
    true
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

/// What the wallet started with, holds now, gained, lost and paid in fees.
fn wallet_card(ui: &mut Ui, view: &mut View, book: &Book, currency: Currency) {
    let amounts = &book.amounts;
    let ledger = &book.ledger;
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 2.0;
        wallet_header(ui, view, book);
        let lost = amounts.net.less_as_shown(amounts.gains);
        let losers = ledger.trades.len() - amounts.winners;
        let net = match amounts.net.units(currency).signum() {
            1 => "Lucro líquido",
            -1 => "Prejuízo líquido",
            _ => "Resultado líquido",
        };
        // The fifth figure does not fit a narrow window; it joins the line below.
        let wide = ui.available_width() >= 850.0;
        ui.horizontal_top(|ui| {
            let plain = |money| money::plain(money, currency);
            let unit = currency.name();
            let total = format!("{} {unit}", plain(amounts.total));
            figure(
                ui,
                "Total agora",
                None,
                total,
                26.0,
                "posições ao custo".to_owned(),
            );
            ui.add_space(26.0);
            let back = percent(amounts.net.units(currency), amounts.initial.units(currency));
            let value = money::named(amounts.net, currency);
            let sign = Some(amounts.net.units(currency));
            figure(ui, net, sign, value, 20.0, format!("retorno {back}"));
            ui.add_space(26.0);
            let closed = plural(ledger.trades.len(), "trade", "trades");
            let note = format!("{} de {closed} com lucro", amounts.winners);
            let value = money::named(amounts.gains, currency);
            let sign = Some(amounts.gains.units(currency));
            figure(ui, "Lucro total", sign, value, 20.0, note);
            ui.add_space(26.0);
            let trades = plural(losers, "trade", "trades");
            let note = format!("{trades} e ordens que falharam");
            let value = money::named(lost, currency);
            figure(
                ui,
                "Perda total",
                Some(lost.units(currency)),
                value,
                20.0,
                note,
            );
            if wide {
                ui.add_space(26.0);
                let fees = format!("{} {unit}", plain(amounts.fees));
                let note = "de todas as ordens".to_owned();
                figure(ui, "Taxas de rede", None, fees, 20.0, note);
            }
        });
        balances(ui, book, currency, !wide);
        ui.label(muted(match (amounts.rates, currency) {
            (Rates::Ready, Currency::Usdt) => {
                "Fictício · Cada valor convertido pelo preço do BNB na hora · \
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

/// Since when the wallet counts, and what can be done to it.
fn wallet_header(ui: &mut Ui, view: &mut View, book: &Book) {
    ui.horizontal(|ui| {
        let title = format!("Carteira fictícia · desde {}", health::when(book.from_ms));
        ui.label(RichText::new(title).color(TEXT).strong());
        if let Some(error) = &book.stored.error {
            let said = "A carteira não pôde ser lida: valor padrão.";
            ui.label(RichText::new(said).color(AMBER).size(13.0))
                .on_hover_text(error);
        } else if book.stored.wallet == Wallet::default() {
            ui.label(muted("valor inicial padrão"));
        }
        if let Some(outcome) = &view.wallet_outcome {
            let color = if outcome.ok { MUTED } else { AMBER };
            ui.label(RichText::new(&outcome.text).color(color).size(13.0));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().button_padding.y = 3.0;
            let back = book.stored.previous.filter(|p| *p != book.stored.wallet);
            if ui.button("Zerar carteira").clicked() {
                view.dialog = Some(Dialog::Reset);
            }
            if ui.button("Alterar valor inicial").clicked() {
                view.dialog = Some(Dialog::Edit {
                    text: String::new(),
                    error: None,
                });
            }
            if let Some(previous) = back
                && ui.button("Desfazer").clicked()
            {
                view.wallet = Some(previous);
            }
        });
    });
}

/// The wallet's split, what the real network said, and what does not add to it.
fn balances(ui: &mut Ui, book: &Book, currency: Currency, with_fees: bool) {
    let amounts = &book.amounts;
    let written = |money| format!("{} {}", money::plain(money, currency), currency.name());
    let mut line = format!(
        "Valor inicial {} · Livre {} · Investido {}",
        written(amounts.initial),
        written(amounts.free),
        written(amounts.invested),
    );
    if with_fees {
        line.push_str(&format!(" · Taxas de rede {}", written(amounts.fees)));
    }
    if amounts.real_count == 0 {
        line.push_str(" · Real na rede: ainda não medido");
    }
    ui.label(RichText::new(line).color(TEXT).size(13.0));
    if amounts.real_count > 0 {
        let trades = plural(amounts.real_count, "trade medido", "trades medidos");
        let line = format!(
            "Real na rede em {trades}: {} · Simulado nos mesmos: {}",
            money::named(amounts.real, currency),
            money::named(amounts.real_recorded, currency),
        );
        ui.label(RichText::new(line).color(TEXT).size(13.0));
    }
    if book.excluded_open > 0 {
        let positions = plural(book.excluded_open, "posição aberta", "posições abertas");
        ui.label(muted(format!(
            "Fora desta carteira: {positions} antes do início dela."
        )));
    }
    let short = amounts.unaffordable.len();
    if short > 0 {
        let buys = plural(short, "compra", "compras");
        let line = format!(
            "{buys} sem saldo na carteira (marcadas com !): o robô não consulta a carteira."
        );
        ui.label(RichText::new(line).color(AMBER).size(13.0));
    }
}

/// `part` over `whole` as `+44,6%`; nothing to divide by gives a dash.
pub fn percent(part: i128, whole: i128) -> String {
    if whole <= 0 {
        return "–".to_owned();
    }
    let value = part as f64 / whole as f64 * 100.0;
    let sign = if part > 0 { "+" } else { "" };
    format!("{sign}{}%", decimal(value, 1))
}

const SIGN_CHANGES: &str =
    "O sinal muda entre USDT e BNB porque cada trade usa a cotação da sua hora.";

/// One named amount of the wallet; `direction_of` draws the triangle of a gain or loss.
fn figure(
    ui: &mut Ui,
    name: &str,
    direction_of: Option<i128>,
    value: String,
    size: f32,
    note: String,
) {
    ui.vertical(|ui| {
        ui.label(muted(name));
        ui.horizontal(|ui| {
            if let Some(units) = direction_of {
                direction(ui, units);
            }
            ui.label(RichText::new(value).color(TEXT).size(size));
        });
        ui.label(muted(note));
    });
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A triangle up for gain, down for loss; the sign beside it says the same.
pub fn direction(ui: &mut Ui, units: i128) {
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

/// The bot's day on top, even before its first order; the earlier ones under it. A wallet
/// started during the day counts it from then.
fn days(ui: &mut Ui, snapshot: &Snapshot, book: &Book, currency: Currency) {
    let amounts = &book.amounts;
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
            let from = start.max(book.stored.wallet.since_ms);
            ui.label(muted(format!("desde {}", health::when(from))));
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

fn curve_card(ui: &mut Ui, book: &Book, currency: Currency, view: &mut View, rebuilding: bool) {
    let amounts = &book.amounts;
    ui.horizontal(|ui| {
        let title = format!("Resultado acumulado ({})", currency.name());
        ui.label(RichText::new(title).color(TEXT).strong());
        if !amounts.curve(currency).is_empty() {
            ui.label(muted(candle_key(amounts.curve_step_ms)));
        }
    });
    let candles = amounts.curve(currency);
    if candles.is_empty() {
        if !reset_note(ui, book, view, rebuilding) {
            ui.label(muted(
                "Nenhuma ordem liquidada ainda. As velas aparecem com a primeira.",
            ));
        }
        return;
    }
    let decimals = if currency == Currency::Usdt { 2 } else { 3 };
    let y = move |mark: GridMark| decimal(mark.value, places(mark.step_size).max(decimals));
    plot(("curve", currency.name()), CURVE_HEIGHT, y)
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

/// The price of a trade's pair around it, or what is known while it is read.
pub fn price_chart(ui: &mut Ui, trade: &Trade, chart: Option<&Chart>) {
    let data = chart.filter(|c| c.key == key(trade)).map(|c| &c.data);
    let mut about = "Preço sobre a compra".to_owned();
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
                    "Preço deste trade indisponível. Feche e abra de novo para tentar outra vez.",
                ))
                .on_hover_text(e);
            }
            Some(Ok(data)) => price(ui, trade, data),
        }
    });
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

pub fn plot<'a>(
    id: impl std::hash::Hash + std::fmt::Debug,
    height: f32,
    y: impl Fn(GridMark) -> String + 'a,
) -> Plot<'a> {
    let time = |mark: GridMark, range: &RangeInclusive<f64>| {
        let hours = (range.end() - range.start()) / 3_600_000.0;
        let format = match hours {
            h if h > 10.0 * 24.0 => "%d/%m",
            h if h > 20.0 => "%d/%m %H:%M",
            _ => "%H:%M",
        };
        clock(mark.value, format)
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
        .unwrap_or_else(|| {
            let day = 1440.0 * MINUTE;
            ((to - from) / (7.0 * day)).ceil().max(1.0) * day
        });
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
pub fn places(step: f64) -> usize {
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

pub fn hovered(hover: &HoverPosition<'_>) -> PlotPoint {
    match hover {
        HoverPosition::NearDataPoint { position, .. } | HoverPosition::Elsewhere { position } => {
            *position
        }
    }
}

pub fn clock(ms: f64, format: &str) -> String {
    DateTime::from_timestamp_millis(ms as i64)
        .map(|d| d.with_timezone(&Local).format(format).to_string())
        .unwrap_or_default()
}

pub fn decimal(value: f64, places: usize) -> String {
    format!("{value:.places$}").replace('.', ",")
}

fn lists(
    ui: &mut Ui,
    book: &Book,
    currency: Currency,
    view: &mut View,
    now_ms: i64,
    rebuilding: bool,
) {
    let ledger = &book.ledger;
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
        let mut hint = "Clique numa linha para ver os detalhes.".to_owned();
        if view.tab == Tab::Trades {
            hint = format!("Valores em {}. {hint}", currency.name());
        }
        ui.label(muted(hint));
    });
    let empty = match view.tab {
        Tab::Decisions => ledger.decisions.is_empty(),
        Tab::Trades => ledger.trades.is_empty(),
        Tab::Open => ledger.book.positions().next().is_none(),
    };
    if empty && reset_note(ui, book, view, rebuilding) {
        return;
    }
    match view.tab {
        Tab::Decisions => decisions(ui, ledger, &book.amounts, currency, view),
        Tab::Trades => trades(ui, ledger, &book.amounts, currency, view),
        Tab::Open => positions(ui, book, currency, view, now_ms),
    }
}

/// A column: its header, whether it holds numbers (right aligned), and its width; zero
/// takes what the others leave.
pub struct Column {
    name: String,
    pub number: bool,
    width: f32,
}

pub fn text_column(name: &str, width: f32) -> Column {
    Column {
        name: name.to_owned(),
        number: false,
        width,
    }
}

pub fn number_column(name: impl Into<String>, width: f32) -> Column {
    Column {
        name: name.into(),
        number: true,
        width,
    }
}

pub fn columns(columns: &[Column], row: Rect) -> Vec<Rect> {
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

pub fn cell(ui: &mut Ui, rect: Rect, number: bool, add: impl FnOnce(&mut Ui)) {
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

pub fn value(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).color(TEXT).size(13.0));
}

/// Copies an address and nothing else: the row shows only its ends, and the log's text is
/// whatever the file holds.
pub fn copy_button(ui: &mut Ui, address: &str) {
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

fn pair_text(ui: &mut Ui, pair: &str) {
    // Fixed pitch keeps what follows in one column.
    ui.label(
        RichText::new(short(pair))
            .color(TEXT)
            .monospace()
            .size(12.0),
    );
}

fn pair_cell(ui: &mut Ui, rect: Rect, pair: &str) {
    cell(ui, rect, false, |ui| {
        pair_text(ui, pair);
        copy_button(ui, pair);
    });
}

/// A header and only the rows in view; `row` gets the index, newest first. `id` names the
/// list's scroll position, which a change of headers must not lose.
pub fn table(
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
            if column.name.starts_with("Confiança") {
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

/// A whole row that opens details; Enter and Space on a focused one count as a click.
/// `name` is what a screen reader hears.
pub fn open_row(ui: &mut Ui, selected: bool, name: impl Fn() -> String) -> (Rect, bool) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name()));
    if selected {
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
    // egui drops the focus of a row under a window; the one that opened it
    // takes it back once the window is gone.
    let opener = egui::Id::unique("opener");
    if ui.data(|d| d.get_temp(opener)) == Some(response.id)
        && ui.memory(|m| m.top_modal_layer().is_none())
    {
        response.request_focus();
        ui.data_mut(|d| d.remove::<egui::Id>(opener));
    }
    // shortcut: the row is known by its place, so a new row above moves the focus one down.
    if response.clicked() {
        ui.data_mut(|d| d.insert_temp(opener, response.id));
    }
    (rect, response.clicked())
}

/// A purchase the wallet could not have paid for.
fn unpaid_mark(ui: &mut Ui) {
    let (rect, response) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 7.5, AMBER);
    let font = egui::FontId::proportional(12.0);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, "!", font, PANEL);
    response.widget_info(|| WidgetInfo::labeled(Role::Image, true, "sem saldo"));
    response.on_hover_text("A carteira não tinha saldo para esta compra.");
}

/// "55 s", "1 min 55 s", "2 h 5 min".
pub fn held(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min {} s", s / 60, s % 60),
        3600..172_800 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        _ => format!("{} d {} h", s / 86_400, s % 86_400 / 3600),
    }
}

/// The model's score as the screen writes it; rule strategies give none.
pub fn certainty(chance: Option<f64>) -> String {
    chance.map_or_else(|| "–".into(), |c| format!("{}%", decimal(c * 100.0, 0)))
}

/// A purchase a normal rule skipped: nothing is wrong.
fn skipped_icon(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
    let center = rect.center();
    ui.painter().circle_filled(center, 7.5, MUTED);
    let ends = [center - vec2(3.5, 0.0), center + vec2(3.5, 0.0)];
    ui.painter().line_segment(ends, Stroke::new(1.8, PANEL));
}

/// The word of a decision, its mark (`None` for a routine skip) and why.
pub fn verdict_words(verdict: &Verdict) -> (Option<State>, &'static str, &str) {
    match verdict {
        Verdict::Bought => (Some(State::Ok), "comprou", ""),
        Verdict::Waiting => (Some(State::Unknown), "enviada", ""),
        Verdict::Refused(rule) => (None, "recusou", refusal(rule)),
        // An order its own limits skipped is routine; anything else failed.
        Verdict::Failed(outcome) => {
            let routine = matches!(outcome.as_str(), "failed_slippage" | "expired");
            let state = (!routine).then_some(State::Problem);
            (state, "não comprou", failure(outcome))
        }
    }
}

fn decisions(ui: &mut Ui, ledger: &Ledger, amounts: &Amounts, currency: Currency, view: &mut View) {
    let heads = [
        text_column("Hora", 120.0),
        text_column("Par", 160.0),
        text_column("Decisão", 120.0),
        text_column("Motivo", 0.0),
        number_column(CONFIDENCE, 150.0),
        number_column(format!("Estimado ({})", currency.name()), 170.0),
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
            let opened = view.opened == Some(Opened::Decision(d.key()));
            let (rect, clicked) = open_row(ui, opened, || {
                format!(
                    "Ver detalhes da decisão sobre {} em {}",
                    short(&d.pair),
                    clock(d.at_ms as f64, "%d/%m %H:%M:%S")
                )
            });
            if clicked {
                view.opened = Some(Opened::Decision(d.key()));
            }
            let [at, pair, verdict, why, chance, expected] = columns(&heads, rect)[..] else {
                return;
            };
            cell(ui, at, false, |ui| {
                value(ui, clock(d.at_ms as f64, "%d/%m %H:%M:%S"))
            });
            pair_cell(ui, pair, &d.pair);
            let (state, word, reason) = verdict_words(&d.verdict);
            cell(ui, verdict, false, |ui| {
                match state {
                    Some(state) => state_icon(ui, state),
                    None => skipped_icon(ui),
                }
                value(ui, word);
            });
            cell(ui, why, false, |ui| value(ui, reason));
            cell(ui, chance, true, |ui| value(ui, certainty(d.chance)));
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
    // Narrow enough for every number at 1280 points; the unit is said above the list.
    // shortcut: a narrower window clips the last columns; drop or wrap columns if it is used.
    let heads = [
        text_column("Par", 118.0),
        text_column("Entrada", 92.0),
        text_column("Duração", 88.0),
        number_column("Gasto", 76.0),
        number_column("Recebido", 84.0),
        number_column("Taxas", 70.0),
        number_column("Simulado", 96.0),
        number_column("%", 76.0),
        number_column("Estimado", 82.0),
        number_column("Real na rede", 128.0),
        number_column("Confiança", 84.0),
    ];
    let empty = if ledger.book.positions().next().is_some() {
        "Nenhum trade fechado ainda. O primeiro aparece quando o robô vender uma posição aberta."
    } else {
        "Nenhum trade fechado ainda. O primeiro aparece depois da primeira compra e venda."
    };
    table(ui, "trades", &heads, ledger.trades.len(), empty, |ui, i| {
        let (Some(t), Some(row)) = (ledger.trades.get(i), amounts.trades.get(i)) else {
            return;
        };
        let opened = view.opened == Some(Opened::Trade(key(t)));
        let (rect, clicked) = open_row(ui, opened, || {
            format!(
                "Ver detalhes do trade {} que saiu em {}",
                short(&t.pair),
                clock(t.sell.at_ms as f64, "%d/%m %H:%M:%S")
            )
        });
        if clicked {
            view.open_trade(t);
        }
        let [
            pair,
            entry,
            duration,
            spent,
            received,
            fees,
            result,
            share,
            estimated,
            real,
            chance,
        ] = columns(&heads, rect)[..]
        else {
            return;
        };
        cell(ui, pair, false, |ui| {
            pair_text(ui, &t.pair);
            if row.unaffordable {
                unpaid_mark(ui);
            }
        });
        cell(ui, entry, false, |ui| {
            value(ui, clock(t.buy.at_ms as f64, "%d/%m %H:%M"));
        });
        cell(ui, duration, false, |ui| {
            value(ui, held(t.sell.at_ms.saturating_sub(t.buy.at_ms)));
        });
        for (rect, money) in [
            (spent, row.spent),
            (received, row.received),
            (fees, row.fees),
        ] {
            cell(ui, rect, true, |ui| {
                value(ui, money::plain(money, currency))
            });
        }
        cell(ui, result, true, |ui| {
            value(ui, money::number(row.result, currency));
            direction(ui, row.result.units(currency));
        });
        cell(ui, share, true, |ui| {
            let spent = i128::try_from(t.position.spent()).unwrap_or(i128::MAX);
            value(ui, percent(t.result_wei, spent));
        });
        cell(ui, estimated, true, |ui| {
            let text = row
                .estimated
                .map_or_else(|| "não medido".into(), |m| money::number(m, currency));
            value(ui, text);
        });
        cell(ui, real, true, |ui| real_value(ui, row.real, currency));
        cell(ui, chance, true, |ui| {
            value(ui, certainty(t.position.chance))
        });
    });
}

/// The real network's answer in one cell.
fn real_value(ui: &mut Ui, real: RealMoney, currency: Currency) {
    match real {
        RealMoney::NotMeasured => value(ui, "ainda não medido"),
        RealMoney::NotSold => value(ui, "não venderia"),
        RealMoney::Measured(money) => value(ui, money::number(money, currency)),
        RealMoney::NotBought(money) => {
            let text = RichText::new(money::number(money, currency)).color(TEXT);
            ui.label(text.size(13.0))
                .on_hover_text("Na rede a compra não teria executado: só a taxa seria paga.");
        }
    }
}

fn positions(ui: &mut Ui, book: &Book, currency: Currency, view: &mut View, now_ms: i64) {
    let (ledger, amounts) = (&book.ledger, &book.amounts);
    let open: Vec<_> = ledger.book.positions().collect();
    let unit = currency.name();
    let heads = [
        text_column("Par", 160.0),
        text_column("Entrada", 120.0),
        text_column("Aberta há", 110.0),
        number_column(format!("Gasto ({unit})"), 140.0),
        number_column(format!("Taxas ({unit})"), 130.0),
        number_column("Confiança", 100.0),
        number_column(format!("Estimado ({unit})"), 150.0),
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
            let held_position = ledger.open(&p.pair);
            let at = held_position.map_or(p.opened_cursor.available_at_ms, |o| o.entry.at_ms);
            let opened = Opened::Position(p.pair.clone(), at);
            let (rect, clicked) = open_row(ui, view.opened.as_ref() == Some(&opened), || {
                format!("Ver detalhes da posição {}", short(&p.pair))
            });
            if clicked {
                view.opened = Some(opened);
            }
            let [pair, entry, age, spent, fees, chance, expected, _] = columns(&heads, rect)[..]
            else {
                return;
            };
            cell(ui, pair, false, |ui| {
                pair_text(ui, &p.pair);
                copy_button(ui, &p.pair);
                let unpaid = held_position.is_some_and(|o| {
                    o.position.orders.iter().any(|order| {
                        let key = (p.pair.clone(), order.buy, order.cursor.0, order.cursor.1);
                        amounts.unaffordable.contains(&key)
                    })
                });
                if unpaid {
                    unpaid_mark(ui);
                }
            });
            cell(ui, entry, false, |ui| {
                value(ui, clock(at as f64, "%d/%m %H:%M:%S"));
            });
            cell(ui, age, false, |ui| {
                value(ui, held(now_ms.saturating_sub(at)));
            });
            for (rect, by_pair) in [(spent, &amounts.open), (fees, &amounts.open_fees)] {
                let money = by_pair.get(&p.pair).copied().unwrap_or_default();
                cell(ui, rect, true, |ui| {
                    value(ui, money::plain(money, currency))
                });
            }
            let made = held_position.map(|o| &o.position);
            cell(ui, chance, true, |ui| {
                value(ui, certainty(made.and_then(|m| m.chance)));
            });
            cell(ui, expected, true, |ui| {
                let text = made.and_then(|m| m.expected_bnb).map_or_else(
                    || "não medido".into(),
                    |_| {
                        let money = amounts.estimated_open.get(&p.pair).copied();
                        money::number(money.unwrap_or_default(), currency)
                    },
                );
                value(ui, text);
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

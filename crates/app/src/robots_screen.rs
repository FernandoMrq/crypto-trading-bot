//! "Robôs", the first screen, and what a candle robot's card opens: its wallet against
//! just holding, its trades and its two settings. Files are read in `robots`.

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Role, ScrollArea, Sense,
    Shape, Stroke, TextEdit, Ui, WidgetInfo, pos2, vec2,
};
use egui_plot::{Line, LineStyle, PlotPoints};

use crate::controls::{self, Action};
use crate::detail;
use crate::health::{self, Service, Snapshot, State};
use crate::money::{self, Currency, Money};
use crate::monitor::{
    Column, cell, clock, columns, decimal, direction, held, hovered, number_column, open_row,
    percent, places, plot, table, text_column, value,
};
use crate::robots::{self, Data, Evidence, ROBOTS, Robot, Trade, Usdt};
use crate::{
    AMBER, CARD, EDGE, MINT, MUTED, RED, Screen, TEXT, card_frame, color, muted, state_icon,
};

/// The largest starting value taken: a million USDT.
const START_MAX: i64 = 1_000_000 * 1_000_000;
const CHART_HEIGHT: f32 = 188.0;
const CARD_HEIGHT: f32 = 136.0;
/// The narrowest width that holds two cards side by side.
const TWO_CARDS: f32 = 900.0;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Tab {
    #[default]
    Summary,
    Trades,
    Settings,
}

/// What the user chose on a candle robot's screen; forgotten when another one is opened.
#[derive(Default)]
pub struct View {
    pub tab: Tab,
    /// The trade whose details are open: its coin and close.
    opened: Option<(String, i64)>,
    /// The next starting value, once typed.
    start: Option<String>,
    error: Option<String>,
}

/// The currency a robot screen is in, and the price that takes its USDT to BNB.
#[derive(Clone, Copy)]
struct Shown {
    currency: Currency,
    bnb: Option<f64>,
}

impl Shown {
    fn new(snapshot: Option<&Snapshot>, chosen: Currency) -> Self {
        let bnb = snapshot.and_then(|s| s.robots.bnb);
        let priced = snapshot.is_some_and(|s| s.robots.data.iter().any(|d| d.status.is_some()));
        // Without a price a candle robot can only be said in its own USDT.
        let currency = if priced && bnb.is_none() {
            Currency::Usdt
        } else {
            chosen
        };
        Self { currency, bnb }
    }

    fn money(self, micro: impl Into<i128>) -> Money {
        money::from_usdt(micro.into(), self.bnb)
    }

    /// `+1,05 USDT`.
    fn signed(self, micro: impl Into<i128>) -> String {
        money::named(self.money(micro), self.currency)
    }

    /// `1012,40 USDT`.
    fn plain(self, micro: impl Into<i128>) -> String {
        detail::written(self.money(micro), self.currency)
    }

    /// Without the unit, for a column whose currency is said above it.
    fn number(self, micro: impl Into<i128>) -> String {
        money::plain(self.money(micro), self.currency)
    }

    fn result(self, micro: impl Into<i128>) -> String {
        money::number(self.money(micro), self.currency)
    }
}

/// What a card says in numbers, in the currency named by each amount.
#[derive(Default)]
struct Figures {
    currency: Currency,
    wallet: Option<Money>,
    today: Option<Money>,
    /// (amount lost, the peak it fell from).
    fall: Option<(i128, i128)>,
    trades: Option<usize>,
    open: usize,
}

fn figures_of(robot: &Robot, snapshot: &Snapshot, shown: Shown, now_ms: i64) -> Figures {
    if robot.is_new_coins() {
        return new_coins_figures(snapshot, shown.currency, now_ms);
    }
    let Some(data) = snapshot.robots.data.get(robot.index()) else {
        return Figures::default();
    };
    let Some(status) = &data.status else {
        return Figures::default();
    };
    Figures {
        currency: shown.currency,
        wallet: Some(shown.money(status.wallet_usdt.0)),
        today: robots::today(data, now_ms).map(|v| shown.money(v)),
        fall: fall_of(data),
        trades: Some(data.trades.len()),
        open: status.positions.len(),
    }
}

/// The run of new coins, as its wallet counts it on "Robô ao vivo".
fn new_coins_figures(snapshot: &Snapshot, chosen: Currency, now_ms: i64) -> Figures {
    let open = snapshot
        .ledger
        .as_deref()
        .map_or(0, |l| l.book.positions().count());
    let Some(book) = snapshot.book.as_deref() else {
        return Figures {
            open,
            ..Figures::default()
        };
    };
    let amounts = &book.amounts;
    let currency = amounts.shown(chosen);
    let initial = amounts.initial.units(currency);
    let closes = amounts.curve(currency).iter();
    let values = std::iter::once(initial).chain(closes.map(|c| initial.saturating_add(c.close)));
    Figures {
        currency,
        wallet: Some(amounts.total),
        // Today on the clock: a stopped run's last day is not.
        today: Some(amounts.since(now_ms - now_ms.rem_euclid(robots::DAY_MS))),
        fall: robots::worst_fall(values),
        trades: Some(book.ledger.trades.len()),
        open,
    }
}

fn fall_of(data: &Data) -> Option<(i128, i128)> {
    let status = data.status.as_ref()?;
    let held = data.equity.iter().map(|p| p.wallet_usdt);
    let values = std::iter::once(status.start_usdt)
        .chain(held)
        .chain([status.wallet_usdt]);
    robots::worst_fall(values.map(|v| v.0.into()))
}

fn fall_words(fall: Option<(i128, i128)>) -> String {
    fall.map_or_else(|| "–".to_owned(), |(lost, peak)| percent(-lost, peak))
}

fn service<'a>(robot: &Robot, snapshot: Option<&'a Snapshot>) -> Option<&'a Service> {
    let snapshot = snapshot?;
    if robot.is_new_coins() {
        snapshot.paper.as_ref()
    } else {
        snapshot.robots.services.get(robot.index())?.as_ref()
    }
}

fn installed(service: Option<&Service>) -> bool {
    service.is_some_and(|s| s.load_state == "loaded")
}

fn up(service: Option<&Service>) -> bool {
    service.is_some_and(|s| {
        matches!(
            s.active_state.as_str(),
            "active" | "reloading" | "activating"
        )
    })
}

/// What a robot is doing: its mark, if it has one, the words, and what else to know.
fn state_of(
    robot: &Robot,
    snapshot: Option<&Snapshot>,
    now_ms: i64,
) -> (Option<State>, &'static str, Option<String>) {
    let unit = service(robot, snapshot);
    let Some((snapshot, unit)) = snapshot.zip(unit) else {
        return (Some(State::Unknown), "Sem leitura do serviço", None);
    };
    if unit.load_state != "loaded" {
        return (None, "Em teste", None);
    }
    if unit.active_state == "failed" {
        return (Some(State::Problem), "Falhou", None);
    }
    if !up(Some(unit)) {
        return (None, "Desligado", None);
    }
    if robot.is_new_coins() {
        let (state, word) = health::run_state(snapshot, now_ms);
        let word = match word {
            "rodando" => "Rodando",
            "reconstruindo" => "Reconstruindo o histórico",
            "compras pausadas" => "Pausado",
            "parado" => "Parado",
            "sem resposta" => "Sem resposta",
            _ => "Começando",
        };
        return (Some(state), word, None);
    }
    let Some(data) = snapshot.robots.data.get(robot.index()) else {
        return (None, "Ainda não começou", None);
    };
    let waiting = if data.reset_asked.is_some() {
        Some("Reinício pedido; o robô ainda não aplicou.".to_owned())
    } else {
        let paused = data.status.as_ref().is_some_and(|s| s.state.0 == "paused");
        (data.pause_asked && !paused).then(|| "Pausa pedida; o robô ainda não aplicou.".to_owned())
    };
    let Some(status) = &data.status else {
        return (None, "Ainda não começou", waiting);
    };
    match status.state.0.as_str() {
        "waiting" => (Some(State::Ok), "Esperando a próxima decisão", waiting),
        "updating" => (Some(State::Ok), "Atualizando os dados", waiting),
        "paused" => (Some(State::Warn), "Pausado", waiting),
        "error" => {
            let why = status.message.as_ref().map(|m| m.0.clone());
            (Some(State::Problem), "Com erro", why.or(waiting))
        }
        _ => (Some(State::Unknown), "Sem leitura do estado", waiting),
    }
}

fn state_line(ui: &mut Ui, robot: &Robot, snapshot: Option<&Snapshot>, now_ms: i64) {
    let (state, word, more) = state_of(robot, snapshot, now_ms);
    if let Some(state) = state {
        state_icon(ui, state);
    }
    let tint = state.map_or(MUTED, color);
    ui.label(RichText::new(word).color(tint).size(15.0));
    let data = snapshot.and_then(|s| s.robots.data.get(robot.index()));
    let unreadable = data.is_some_and(|d| d.error.is_some());
    let more = if unreadable {
        Some("Não deu para ler o que o robô gravou.".to_owned())
    } else {
        more
    };
    if let Some(more) = more {
        let said = RichText::new(more).color(if unreadable { AMBER } else { MUTED });
        ui.add(egui::Label::new(said.size(13.0)).truncate());
    }
}

fn badge(ui: &mut Ui, robot: &Robot, snapshot: Option<&Snapshot>) {
    let status = snapshot
        .and_then(|s| s.robots.data.get(robot.index()))
        .and_then(|d| d.status.as_ref());
    let (words, tint) = match status.map_or(Evidence::Unproven, |s| s.evidence) {
        Evidence::Unproven => ("Sem vantagem comprovada", AMBER),
        Evidence::Rejected => ("Reprovado no teste", RED),
        Evidence::Passed => ("Passou no teste", MINT),
    };
    Frame::new()
        .stroke(Stroke::new(1.0, tint))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(words).color(tint).size(13.0));
        });
}

/// The switch with where it is in words, and why it cannot be turned; drawn right to left.
fn power(
    ui: &mut Ui,
    robot: &'static Robot,
    snapshot: Option<&Snapshot>,
    window: &mut controls::View,
    now_ms: i64,
) {
    let unit = service(robot, snapshot);
    let on = up(unit);
    let enabled = installed(unit) && window.busy.is_none();
    let name = format!("Ligar {}", robot.name);
    if controls::switch(ui, on, enabled, &name).clicked() {
        let action = if on {
            Action::Off(robot)
        } else {
            Action::On(robot)
        };
        window.ask(action, now_ms);
    }
    ui.label(RichText::new(if on { "Ligado" } else { "Desligado" }).color(TEXT));
    if unit.is_some_and(|s| s.load_state != "loaded") {
        ui.label(muted("Não instalado neste computador"));
        ui.add_space(8.0);
    }
}

/// A named number over its value.
fn figure(ui: &mut Ui, width: f32, name: &str, units: Option<i128>, text: String, size: f32) {
    ui.allocate_ui_with_layout(vec2(width, 40.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(muted(name));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            if let Some(units) = units {
                direction(ui, units);
            }
            let value = RichText::new(text).color(TEXT).size(size);
            ui.add(egui::Label::new(value).truncate());
        });
    });
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(24.0).strong().color(TEXT));
}

/// The first screen.
pub fn screen(ui: &mut Ui, snapshot: Option<&Snapshot>, window: &mut crate::View, now_ms: i64) {
    ui.horizontal(|ui| {
        title(ui, "Robôs");
        ui.vertical(|ui| controls::progress(ui, &window.controls, now_ms));
    });
    let shown = Shown::new(snapshot, window.currency);
    let all: Vec<Figures> = ROBOTS
        .iter()
        .map(|robot| {
            snapshot.map_or_else(Figures::default, |s| figures_of(robot, s, shown, now_ms))
        })
        .collect();
    totals(ui, &all, shown, window.currency);
    ui.spacing_mut().item_spacing = vec2(14.0, 14.0);
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        // One card to a line where two would not fit.
        let per_line = if ui.available_width() < TWO_CARDS {
            1
        } else {
            2
        };
        for (line, figures) in ROBOTS.chunks(per_line).zip(all.chunks(per_line)) {
            ui.columns(per_line, |cards| {
                for ((ui, robot), figures) in cards.iter_mut().zip(line).zip(figures) {
                    // Columns are justified, which would stretch the spaces in wrapped text.
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        card(ui, robot, figures, snapshot, window, now_ms);
                    });
                }
            });
        }
    });
}

/// The sum of the wallets, today's result and the open positions.
fn totals(ui: &mut Ui, all: &[Figures], shown: Shown, chosen: Currency) {
    let currency = shown.currency;
    // Only amounts in the screen's currency add up; the others are named.
    let counted = |f: &&Figures| f.wallet.is_some() && f.currency == currency;
    let sum = |amount: fn(&Figures) -> Option<Money>| {
        all.iter()
            .filter(counted)
            .filter_map(amount)
            .reduce(Money::add)
    };
    let wallets = all.iter().filter(counted).count();
    let total = sum(|f| f.wallet).map_or_else(|| "–".into(), |m| detail::written(m, currency));
    let today = sum(|f| f.today);
    let words = today.map_or_else(|| "–".into(), |m| money::named(m, currency));
    let open: usize = all.iter().map(|f| f.open).sum();
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            let name = "Total das carteiras";
            figure(ui, 280.0, name, None, total, 26.0);
            let units = today.map(|m| m.units(currency));
            figure(ui, 250.0, "Resultado de hoje", units, words, 22.0);
            figure(ui, 160.0, "Posições abertas", None, open.to_string(), 22.0);
        });
        let robots = if wallets == 1 {
            "1 robô com carteira".to_owned()
        } else {
            format!("{wallets} robôs com carteira")
        };
        let mut note = vec![robots];
        let left_out = ROBOTS
            .iter()
            .zip(all)
            .filter(|(_, f)| f.wallet.is_some() && f.currency != currency);
        for (robot, _) in left_out {
            note.push(format!("{} fora do total: sem cotação", robot.name));
        }
        if chosen != currency {
            note.push("Sem cotação do BNB: valores em USDT".to_owned());
        } else if currency == Currency::Bnb {
            note.push("Robôs de velas convertidos pela cotação de agora".to_owned());
        }
        ui.label(muted(note.join(" · ")));
    });
}

fn card(
    ui: &mut Ui,
    robot: &'static Robot,
    figures: &Figures,
    snapshot: Option<&Snapshot>,
    window: &mut crate::View,
    now_ms: i64,
) {
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(CARD_HEIGHT);
        ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(robot.name).color(TEXT).strong().size(18.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                power(ui, robot, snapshot, &mut window.controls, now_ms);
            });
        });
        ui.horizontal(|ui| {
            badge(ui, robot, snapshot);
            state_line(ui, robot, snapshot, now_ms);
        });
        let currency = figures.currency;
        // The four figures share the card, whatever the window's width.
        let width = ui.available_width() - 3.0 * ui.spacing().item_spacing.x;
        ui.horizontal(|ui| {
            let none = || "–".to_owned();
            let wallet = figures
                .wallet
                .map_or_else(none, |m| detail::written(m, currency));
            figure(ui, width * 0.34, "Carteira", None, wallet, 17.0);
            let units = figures.today.map(|m| m.units(currency));
            let today = figures
                .today
                .map_or_else(none, |m| money::named(m, currency));
            figure(ui, width * 0.34, "Hoje", units, today, 17.0);
            figure(
                ui,
                width * 0.2,
                "Pior queda",
                None,
                fall_words(figures.fall),
                17.0,
            );
            let trades = figures.trades.map_or_else(none, |n| n.to_string());
            figure(ui, width * 0.12, "Trades", None, trades, 17.0);
        });
        let open = ui.button("Abrir");
        let name = format!("Abrir {}", robot.name);
        open.widget_info(|| WidgetInfo::labeled(Role::Button, true, &name));
        if open.clicked() {
            window.robot = View::default();
            window.screen = if robot.is_new_coins() {
                Screen::Live
            } else {
                Screen::Robot(robot)
            };
        }
    });
}

/// The screen of one candle robot.
pub fn robot_screen(
    ui: &mut Ui,
    robot: &'static Robot,
    snapshot: Option<&Snapshot>,
    window: &mut crate::View,
    now_ms: i64,
) {
    ui.horizontal(|ui| {
        if ui.button("‹ Robôs").clicked() {
            window.screen = Screen::Robots;
        }
        title(ui, robot.name);
        badge(ui, robot, snapshot);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            power(ui, robot, snapshot, &mut window.controls, now_ms);
        });
    });
    ui.horizontal(|ui| state_line(ui, robot, snapshot, now_ms));
    controls::progress(ui, &window.controls, now_ms);
    ui.horizontal(|ui| {
        for (tab, name) in [
            (Tab::Summary, "Resumo"),
            (Tab::Trades, "Trades"),
            (Tab::Settings, "Ajustes"),
        ] {
            ui.selectable_value(&mut window.robot.tab, tab, name);
        }
    });
    let empty = Data::default();
    let data = snapshot
        .and_then(|s| s.robots.data.get(robot.index()))
        .unwrap_or(&empty);
    let shown = Shown::new(snapshot, window.currency);
    match window.robot.tab {
        Tab::Summary => {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                summary_tab(ui, data, shown, now_ms);
            });
        }
        Tab::Trades => trades_tab(ui, data, shown, &mut window.robot),
        Tab::Settings => {
            let ready = installed(service(robot, snapshot));
            settings_tab(ui, robot, data, ready, window, now_ms);
        }
    }
}

fn summary_tab(ui: &mut Ui, data: &Data, shown: Shown, now_ms: i64) {
    let Some(status) = &data.status else {
        ui.label(muted(
            "Ainda não começou. A carteira e o gráfico aparecem depois que o robô for ligado.",
        ));
        return;
    };
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            let wallet = shown.plain(status.wallet_usdt.0);
            figure(ui, 190.0, "Carteira", None, wallet, 22.0);
            let today = robots::today(data, now_ms);
            let units = today.map(i128::from);
            let today = today.map_or_else(|| "–".to_owned(), |v| shown.signed(v));
            figure(ui, 190.0, "Hoje", units, today, 17.0);
            figure(
                ui,
                120.0,
                "Pior queda",
                None,
                fall_words(fall_of(data)),
                17.0,
            );
            let next = health::when(status.next_decision_ms);
            figure(ui, 170.0, "Próxima decisão", None, next, 17.0);
        });
    });
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        chart(ui, data, shown);
    });
    ui.label(
        RichText::new(format!("Posições abertas ({})", status.positions.len()))
            .color(TEXT)
            .strong(),
    );
    positions(ui, data, shown);
}

/// The wallet against the same money just held: a full line and a dashed one, named.
fn chart(ui: &mut Ui, data: &Data, shown: Shown) {
    let currency = shown.currency;
    ui.horizontal(|ui| {
        let title = format!("Carteira contra só segurar ({})", currency.name());
        ui.label(RichText::new(title).color(TEXT).strong());
        ui.add_space(14.0);
        legend(ui, MINT, false, "Carteira do robô");
        legend(ui, TEXT, true, "Só segurar");
    });
    if data.equity.len() < 2 {
        ui.label(muted("O gráfico aparece depois de duas decisões."));
        return;
    }
    let drawn = move |amount: Usdt| Money::drawn(currency, shown.money(amount.0).units(currency));
    let points = |amount: fn(&robots::Point) -> Usdt| -> PlotPoints<'static> {
        let points = data.equity.iter();
        points.map(|p| [p.at_ms as f64, drawn(amount(p))]).collect()
    };
    let y = |mark: egui_plot::GridMark| decimal(mark.value, places(mark.step_size));
    plot("equity", CHART_HEIGHT, y)
        .label_formatter(move |hover| {
            let at = hovered(hover).x as i64;
            let point = data.equity.iter().rfind(|p| p.at_ms <= at)?;
            Some(format!(
                "{}\nCarteira: {}\nSó segurar: {}",
                health::when(point.at_ms),
                shown.plain(point.wallet_usdt.0),
                shown.plain(point.held_usdt.0),
            ))
        })
        .show(ui, |plot| {
            let held = Line::new("Só segurar", points(|p| p.held_usdt))
                .color(TEXT)
                .width(1.5)
                .style(LineStyle::dashed_loose());
            plot.line(held);
            let wallet = Line::new("Carteira do robô", points(|p| p.wallet_usdt))
                .color(MINT)
                .width(2.0);
            plot.line(wallet);
        });
}

fn legend(ui: &mut Ui, tint: Color32, dashed: bool, name: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 10.0), Sense::hover());
    let y = rect.center().y;
    let ends = [pos2(rect.left(), y), pos2(rect.right(), y)];
    let stroke = Stroke::new(2.0, tint);
    if dashed {
        ui.painter()
            .extend(Shape::dashed_line(&ends, stroke, 6.0, 4.0));
    } else {
        ui.painter().line_segment(ends, stroke);
    }
    ui.label(muted(name));
}

/// `BTC` for the pair `BTCUSDT`.
fn coin(symbol: &str) -> &str {
    symbol.strip_suffix("USDT").unwrap_or(symbol)
}

fn side(word: &str) -> &str {
    match word {
        "long" => "Comprado",
        "short" => "Vendido",
        other => other,
    }
}

/// A price as the robot wrote it, with a decimal comma.
fn price(figure: &robots::Figure) -> String {
    figure.0.replace('.', ",")
}

fn date(ms: i64) -> String {
    clock(ms as f64, "%d/%m %H:%M")
}

/// A result with its triangle, as the other lists have it.
/// Result of an open position against everything bought for it. A status written before
/// `bought_usdt` existed falls back to the value now less what it gained and the fees.
pub(crate) fn position_share(p: &robots::Position) -> String {
    let paid = if p.bought_usdt.0 > 0 {
        i128::from(p.bought_usdt.0)
    } else {
        i128::from(p.value_usdt.0) - i128::from(p.result_usdt.0) - i128::from(p.fees_usdt.0)
    };
    percent(p.result_usdt.0.into(), paid)
}

fn gain(ui: &mut Ui, shown: Shown, amount: Usdt) {
    value(ui, shown.result(amount.0));
    direction(ui, shown.money(amount.0).units(shown.currency));
}

fn text_cell(ui: &mut Ui, rect: egui::Rect, number: bool, text: String) {
    cell(ui, rect, number, |ui| value(ui, text));
}

/// Writes the leading cells of a row and gives back its last three: result, share, reason.
fn row_texts<const N: usize>(
    ui: &mut Ui,
    heads: &[Column],
    rect: egui::Rect,
    texts: [String; N],
) -> Option<[egui::Rect; 3]> {
    let rects = columns(heads, rect);
    for ((rect, head), text) in rects.iter().zip(heads).zip(texts) {
        text_cell(ui, *rect, head.number, text);
    }
    rects.last_chunk().copied()
}

fn positions(ui: &mut Ui, data: &Data, shown: Shown) {
    let Some(status) = &data.status else {
        return;
    };
    let heads = [
        text_column("Moeda", 74.0),
        text_column("Lado", 84.0),
        text_column("Entrada", 94.0),
        number_column("Valor", 84.0),
        number_column("Preço de entrada", 116.0),
        number_column("Preço agora", 104.0),
        number_column("Taxas", 66.0),
        number_column("Resultado", 92.0),
        number_column("%", 68.0),
        text_column("Motivo da entrada", 0.0),
    ];
    let len = status.positions.len();
    let empty = "Nenhuma posição aberta.";
    table(ui, "positions", &heads, len, empty, |ui, i| {
        let Some(p) = status.positions.get(i) else {
            return;
        };
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
        let texts = [
            coin(&p.symbol.0).to_owned(),
            side(&p.side.0).to_owned(),
            date(p.entry_ms),
            shown.number(p.value_usdt.0),
            price(&p.entry_price),
            price(&p.price),
            shown.number(p.fees_usdt.0),
        ];
        let Some([result, share, reason]) = row_texts(ui, &heads, rect, texts) else {
            return;
        };
        cell(ui, result, true, |ui| gain(ui, shown, p.result_usdt));
        let part = position_share(p);
        text_cell(ui, share, true, part);
        cell(ui, reason, false, |ui| {
            let said = ui.label(RichText::new(&p.reason.0).color(TEXT).size(13.0));
            said.on_hover_text(&p.reason.0);
        });
    });
}

fn trades_tab(ui: &mut Ui, data: &Data, shown: Shown, view: &mut View) {
    let empty = "Nenhum trade fechado ainda. O primeiro aparece quando uma posição fechar.";
    if data.trades.is_empty() {
        ui.label(muted(empty));
        return;
    }
    let summary = robots::summary(&data.trades);
    let none = || "–".to_owned();
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            let average = summary.average.map_or_else(none, |v| shown.signed(v));
            figure(ui, 160.0, "Média por trade", summary.average, average, 17.0);
            let count = data.trades.len().to_string();
            figure(ui, 90.0, "Trades feitos", None, count, 17.0);
            let fees = if summary.gross_gain > 0 {
                let part = percent(summary.fees, summary.gross_gain);
                part.trim_start_matches('+').to_owned()
            } else {
                none()
            };
            figure(ui, 130.0, "Taxas / ganho bruto", None, fees, 17.0);
            let side = |v: Option<i128>| v.map_or_else(none, |v| shown.result(v));
            let against = format!(
                "{} / {}",
                side(summary.average_gain),
                side(summary.average_loss)
            );
            figure(ui, 190.0, "Ganho médio / perda média", None, against, 17.0);
            let streak = summary.losing_streak.to_string();
            figure(ui, 150.0, "Maior série de perdas", None, streak, 17.0);
            let rest = summary.without_best_five;
            let words = rest.map_or_else(|| "menos de 6 trades".to_owned(), |v| shown.signed(v));
            figure(ui, 160.0, "Sem os 5 melhores", rest, words, 17.0);
        });
    });
    let mut said = match shown.currency {
        Currency::Usdt => "Valores e preços em USDT.".to_owned(),
        Currency::Bnb => "Valores em BNB, preços em USDT.".to_owned(),
    };
    said.push_str(" Clique numa linha para ver os detalhes.");
    if data.trades_cut {
        said.push_str(" Só os trades mais recentes.");
    }
    ui.label(muted(said));
    // shortcut: a window under 1280 points clips the last columns, as on "Robô ao vivo";
    // drop or wrap columns if it is used.
    let heads = [
        text_column("Moeda", 68.0),
        text_column("Lado", 80.0),
        text_column("Entrada", 88.0),
        text_column("Duração", 84.0),
        number_column("Valor", 76.0),
        number_column("Preço de entrada", 116.0),
        number_column("Preço de saída", 106.0),
        number_column("Taxas", 60.0),
        number_column("Resultado", 92.0),
        number_column("%", 68.0),
        text_column("Motivo da saída", 0.0),
    ];
    table(
        ui,
        "robot trades",
        &heads,
        data.trades.len(),
        empty,
        |ui, i| {
            let Some(t) = data.trades.get(i) else {
                return;
            };
            let key = (t.symbol.0.clone(), t.closed_ms);
            let selected = view.opened.as_ref() == Some(&key);
            let (rect, clicked) = open_row(ui, selected, || {
                format!(
                    "Ver detalhes do trade {} que saiu em {}",
                    coin(&t.symbol.0),
                    date(t.closed_ms)
                )
            });
            if clicked {
                view.opened = Some(key);
            }
            let texts = [
                coin(&t.symbol.0).to_owned(),
                side(&t.side.0).to_owned(),
                date(t.opened_ms),
                held(t.closed_ms.saturating_sub(t.opened_ms)),
                shown.number(t.value_usdt.0),
                price(&t.entry_price),
                price(&t.exit_price),
                shown.number(t.fees_usdt.0),
            ];
            let Some([result, share, reason]) = row_texts(ui, &heads, rect, texts) else {
                return;
            };
            cell(ui, result, true, |ui| gain(ui, shown, t.result_usdt));
            let part = percent(t.result_usdt.0.into(), t.value_usdt.0.into());
            text_cell(ui, share, true, part);
            text_cell(ui, reason, false, t.reason_out.0.clone());
        },
    );
    details(ui.ctx(), data, shown, view);
}

/// The window over the list, as on "Robô ao vivo".
fn details(ctx: &egui::Context, data: &Data, shown: Shown, view: &mut View) {
    let Some((symbol, closed_ms)) = &view.opened else {
        return;
    };
    let found = data
        .trades
        .iter()
        .rfind(|t| &t.symbol.0 == symbol && t.closed_ms == *closed_ms);
    let Some(t) = found else {
        view.opened = None;
        return;
    };
    let (closed, close) = detail::modal(ctx, "robot trade", 620.0, |ui| trade(ui, t, shown));
    if closed || close {
        view.opened = None;
    }
}

/// The details of one trade; `true` once "Fechar" is pressed.
fn trade(ui: &mut Ui, t: &Trade, shown: Shown) -> bool {
    let mut closed = false;
    ui.horizontal(|ui| {
        let title = format!("Trade {} · {}", coin(&t.symbol.0), side(&t.side.0));
        ui.label(RichText::new(title).color(TEXT).strong().size(18.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            closed = ui.button("Fechar").clicked();
        });
    });
    let part = percent(t.result_usdt.0.into(), t.value_usdt.0.into());
    let result = format!("{} ({part})", shown.signed(t.result_usdt.0));
    detail::facts(
        ui,
        "robot trade",
        &[
            ("Entrada", health::when(t.opened_ms)),
            ("Saída", health::when(t.closed_ms)),
            ("Duração", held(t.closed_ms.saturating_sub(t.opened_ms))),
            ("Valor", shown.plain(t.value_usdt.0)),
            (
                "Preço de entrada",
                format!("{} USDT", price(&t.entry_price)),
            ),
            ("Preço de saída", format!("{} USDT", price(&t.exit_price))),
            ("Taxas", shown.plain(t.fees_usdt.0)),
            ("Resultado", result),
        ],
    );
    for (name, why) in [
        ("Motivo da entrada", &t.reason_in),
        ("Motivo da saída", &t.reason_out),
    ] {
        ui.label(muted(name));
        ui.add(egui::Label::new(RichText::new(&why.0).color(TEXT).size(13.0)).wrap());
    }
    closed
}

fn settings_tab(
    ui: &mut Ui,
    robot: &'static Robot,
    data: &Data,
    ready: bool,
    window: &mut crate::View,
    now_ms: i64,
) {
    if !ready {
        ui.label(muted(
            "Os ajustes ficam disponíveis quando o robô estiver instalado neste computador.",
        ));
    }
    let crate::View {
        robot: view,
        controls,
        ..
    } = window;
    let width = ui.available_width().min(620.0);
    let panel = |ui: &mut Ui, name: &str, add: &mut dyn FnMut(&mut Ui)| {
        card_frame(EDGE).fill(CARD).show(ui, |ui| {
            ui.set_width(width);
            ui.label(RichText::new(name).color(TEXT).strong());
            add(ui);
        });
    };
    panel(ui, "Valor inicial da carteira", &mut |ui| {
        let current = data.status.as_ref().map(|s| s.start_usdt);
        let current =
            current.map_or_else(|| "1000,00".to_owned(), |v| v.written().replace('.', ","));
        let mut text = view.start.clone().unwrap_or(current);
        ui.horizontal(|ui| {
            let field = TextEdit::singleline(&mut text).desired_width(160.0);
            let field = ui.add_enabled(ready, field);
            let label = ui.label(RichText::new("USDT").color(TEXT));
            if field.labelled_by(label.id).changed() {
                view.start = Some(text.clone());
                view.error = None;
            }
            let button = egui::Button::new("Zerar e recomeçar");
            if ui.add_enabled(ready, button).clicked() {
                let typed = Usdt::try_from(text.trim().replace(',', "."));
                match typed {
                    Ok(start) if (1..=START_MAX).contains(&start.0) => {
                        view.error = None;
                        controls.ask(Action::Reset(robot, start), now_ms);
                    }
                    _ => {
                        view.error = Some(
                            "Digite um valor em USDT, como 1000,00 (até um milhão).".to_owned(),
                        );
                    }
                }
            }
        });
        if let Some(error) = &view.error {
            ui.label(RichText::new(error).color(AMBER).size(13.0));
        }
        ui.label(muted(
            "Zerar fecha as posições fictícias, arquiva o histórico e começa de novo.",
        ));
    });
    panel(ui, "Pausa", &mut |ui| {
        let paused =
            data.pause_asked || data.status.as_ref().is_some_and(|s| s.state.0 == "paused");
        let (action, words) = if paused {
            (Action::ResumeRobot(robot), "Retomar")
        } else {
            (
                Action::PauseRobot(robot),
                "Pausar (não abre novas posições)",
            )
        };
        let button = egui::Button::new(words);
        if ui.add_enabled(ready, button).clicked() {
            controls.ask(action, now_ms);
        }
        ui.label(muted(
            "Pausado, o robô não abre posições novas; as abertas fecham pelas regras dele.",
        ));
    });
}

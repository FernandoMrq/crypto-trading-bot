//! What a clicked row opens, over the list it was clicked in, and the wallet's two
//! questions. Amounts come converted from `money`; this only words them.

use eframe::egui::{
    self, Align, Button, Grid, Id, Key, Layout, Modal, RichText, ScrollArea, TextEdit, Ui,
};

use crate::audit::{Order, OrderKey, Trade};
use crate::money::{self, Currency, Money, RealMoney, Statement};
use crate::monitor::{
    Chart, Dialog, Opened, View, certainty, clock, copy_button, decimal, exit_reason, failure,
    held, key, percent, price_chart, short, verdict_words,
};
use crate::wallet::{self, Book, Wallet};
use crate::{AMBER, EDGE, TEXT, card_frame, muted};

const WIDTH: f32 = 760.0;
const NOT_MEASURED: &str = "não medido";
const NOT_YET: &str = "ainda não medido";

/// `id` is one per kind of window: an area keeps the size of what it showed last.
pub fn modal<T>(
    ctx: &egui::Context,
    id: impl std::hash::Hash + std::fmt::Debug,
    width: f32,
    add: impl FnOnce(&mut Ui) -> T,
) -> (T, bool) {
    let frame = card_frame(EDGE).inner_margin(18);
    let response = Modal::new(Id::unique(id)).frame(frame).show(ctx, |ui| {
        ui.set_width(width);
        add(ui)
    });
    let close = response.should_close();
    if close {
        // The frame that gives the focus back comes after the next one.
        ctx.request_repaint();
    }
    (response.inner, close)
}

/// The details of the opened row, if any.
pub fn show(
    ctx: &egui::Context,
    book: &Book,
    view: &mut View,
    chart: Option<&Chart>,
    currency: Currency,
    now_ms: i64,
) {
    let Some(mut opened) = view.opened.clone() else {
        return;
    };
    // A position that was sold while on screen is now the trade it became.
    if let Opened::Position(pair, at_ms) = &opened
        && book.ledger.open(pair).is_none()
        && let Some(trade) = book
            .ledger
            .trades
            .iter()
            .rfind(|t| &t.pair == pair && t.buy.at_ms == *at_ms)
    {
        view.open_trade(trade);
        opened = Opened::Trade(key(trade));
    }
    let height = ctx.content_rect().height() - 70.0;
    let kind = std::mem::discriminant(&opened);
    let (next, close) = modal(ctx, ("details", kind), WIDTH, |ui| {
        // Both bounds: the area remembers the size of what it showed last, which must not
        // cap what it shows now.
        ScrollArea::vertical()
            .max_height(height)
            .min_scrolled_height(height)
            .show(ui, |ui| match &opened {
                Opened::Trade(id) => {
                    let at = book.ledger.trades.iter().position(|t| &key(t) == id);
                    at.and_then(|i| Some((book.ledger.trades.get(i)?, book.amounts.trades.get(i)?)))
                        .map(|(t, row)| trade(ui, book, t, row, chart, currency))
                }
                Opened::Decision(id) => decision(ui, book, id, currency),
                Opened::Position(pair, _) => position(ui, book, pair, currency, now_ms),
            })
            .inner
    });
    match next {
        // What it showed is gone: a new run, or a wallet that no longer counts it.
        None => view.opened = None,
        Some(Next::Stay) if !close => {}
        Some(Next::Stay | Next::Close) => view.opened = None,
        Some(Next::Trade(trade)) => view.open_trade(&trade),
        Some(Next::Position(pair, at_ms)) => view.opened = Some(Opened::Position(pair, at_ms)),
    }
}

/// What the user asked of the details.
enum Next {
    Stay,
    Close,
    Trade(Box<Trade>),
    Position(String, i64),
}

fn title(ui: &mut Ui, text: String, address: &str) -> Next {
    let mut next = Next::Stay;
    ui.horizontal(|ui| {
        ui.label(RichText::new(text).color(TEXT).strong().size(18.0));
        copy_button(ui, address);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Fechar").clicked() {
                next = Next::Close;
            }
        });
    });
    next
}

fn text(ui: &mut Ui, value: impl Into<String>) {
    ui.label(RichText::new(value).color(TEXT).size(13.0));
}

/// Label and value, two of them to a line.
pub fn facts(ui: &mut Ui, id: &str, facts: &[(&str, String)]) {
    Grid::new(id)
        .num_columns(4)
        .spacing([14.0, 3.0])
        .min_col_width(150.0)
        .show(ui, |ui| {
            for pair in facts.chunks(2) {
                for (name, value) in pair {
                    ui.label(muted(*name));
                    text(ui, value.clone());
                }
                ui.end_row();
            }
        });
}

pub fn written(money: Money, currency: Currency) -> String {
    format!("{} {}", money::plain(money, currency), currency.name())
}

/// "0,35 ms", "12 ms", "1,2 s".
fn think(think_us: Option<u64>) -> String {
    match think_us {
        None => NOT_MEASURED.to_owned(),
        Some(us @ ..10_000) => format!("{} ms", decimal(us as f64 / 1e3, 2)),
        Some(us @ ..1_000_000) => format!("{} ms", us / 1000),
        Some(us) => format!("{} s", decimal(us as f64 / 1e6, 1)),
    }
}

/// Raw token units with the token's decimals, four places, truncated.
fn tokens(amount: u128, decimals: Option<u8>) -> Option<String> {
    let decimals = u32::from(decimals?);
    let one = 10u128.checked_pow(decimals)?;
    let places = decimals.min(4);
    let fraction = amount % one / 10u128.pow(decimals - places);
    let whole = amount / one;
    Some(if places == 0 {
        whole.to_string()
    } else {
        format!("{whole},{fraction:0width$}", width = places as usize)
    })
}

fn tax(order: Option<&Order>, measured: Option<bool>) -> String {
    let Some(bps) = order.and_then(|o| o.tax_bps) else {
        return NOT_MEASURED.to_owned();
    };
    let value = format!("{}%", decimal(bps as f64 / 100.0, 1));
    match measured {
        Some(true) => format!("{value} (medida)"),
        Some(false) => format!("{value} (presumida: não foi medida)"),
        None => value,
    }
}

fn order_key(pair: &str, order: &Order) -> OrderKey {
    (pair.to_owned(), order.buy, order.cursor.0, order.cursor.1)
}

/// What the real network answered for one order; `filled` words what it delivered.
fn real_order(book: &Book, id: &OrderKey, filled: impl Fn(u128) -> String) -> String {
    match book.real.as_ref().and_then(|log| log.get(id)) {
        None => NOT_YET.to_owned(),
        Some(r) => match r.outcome.as_str() {
            "unavailable" => "a rede não respondeu: não medido".to_owned(),
            "filled" => filled(r.amount_out),
            other => format!("não executaria: {}", failure(other)),
        },
    }
}

fn real_words(real: RealMoney, currency: Currency) -> String {
    match real {
        RealMoney::NotMeasured => NOT_YET.to_owned(),
        RealMoney::NotSold => "compraria, mas não venderia".to_owned(),
        RealMoney::NotBought(fee) => format!(
            "não compraria: só a taxa, {} {}",
            money::number(fee, currency),
            currency.name()
        ),
        RealMoney::Measured(money) => money::named(money, currency),
    }
}

fn trade(
    ui: &mut Ui,
    book: &Book,
    t: &Trade,
    row: &Statement,
    chart: Option<&Chart>,
    currency: Currency,
) -> Next {
    let next = title(ui, format!("Trade {}", short(&t.pair)), &t.pair);
    let p = &t.position;
    let time = |ms: i64| clock(ms as f64, "%d/%m %H:%M:%S");
    let spent = i128::try_from(p.spent()).unwrap_or(i128::MAX);
    let result = format!(
        "{} ({})",
        money::named(row.result, currency),
        percent(t.result_wei, spent)
    );
    let estimated = row
        .estimated
        .map_or_else(|| NOT_MEASURED.to_owned(), |m| money::named(m, currency));
    facts(
        ui,
        "trade",
        &[
            ("Entrada", time(t.buy.at_ms)),
            ("Saída", time(t.sell.at_ms)),
            ("Duração", held(t.sell.at_ms.saturating_sub(t.buy.at_ms))),
            ("Motivo da saída", exit_reason(&t.exit, &t.outcome)),
            ("Gasto", written(row.spent, currency)),
            ("Recebido", written(row.received, currency)),
            ("Taxas de rede", written(row.fees, currency)),
            ("Resultado simulado", result),
            ("Estimado antes de comprar", estimated),
            ("Real na rede", real_words(row.real, currency)),
            ("Confiança do modelo", certainty(p.chance)),
            ("Carteira depois (ao custo)", written(row.balance, currency)),
        ],
    );
    ui.separator();
    orders(ui, book, t, row, chart, currency);
    if row.unaffordable {
        let why = "A carteira não tinha saldo para esta compra: o robô não consulta a carteira.";
        ui.label(RichText::new(why).color(AMBER).size(13.0));
    }
    ui.separator();
    price_chart(ui, t, chart);
    ui.label(muted(match (currency, row.rate) {
        (Currency::Usdt, Some(rate)) => format!(
            "Em USDT pelo preço do BNB na saída (1 BNB = {} USDT); o estimado, pelo da decisão.",
            decimal(rate, 2)
        ),
        _ => "Valores exatos do registro, em BNB.".to_owned(),
    }));
    next
}

/// The buy beside the sale: what each asked, delivered, paid and took to decide.
fn orders(
    ui: &mut Ui,
    book: &Book,
    t: &Trade,
    row: &Statement,
    chart: Option<&Chart>,
    currency: Currency,
) {
    let p = &t.position;
    let buy = p.orders.iter().find(|o| o.buy && o.outcome == "filled");
    // The sale that closed the position is the last one sent.
    let sell = p.orders.iter().rfind(|o| !o.buy);
    let chart = chart.filter(|c| c.key == key(t));
    let amount = |raw: u128| match chart.and_then(|c| c.decimals) {
        None => "carregando…".to_owned(),
        Some(decimals) => {
            tokens(raw, decimals).map_or_else(|| NOT_MEASURED.to_owned(), |n| format!("{n} tokens"))
        }
    };
    let bnb_value = |wei: u128| {
        let wei = i128::try_from(wei).unwrap_or(i128::MAX);
        written(money::at_rate(wei, row.rate), currency)
    };
    let minimum = |order: Option<&Order>, word: &dyn Fn(u128) -> String| {
        order
            .and_then(|o| o.min_receive)
            .map_or_else(|| NOT_MEASURED.to_owned(), word)
    };
    let real = |order: Option<&Order>, word: &dyn Fn(u128) -> String| {
        order.map_or_else(
            || NOT_YET.to_owned(),
            |o| real_order(book, &order_key(&t.pair, o), word),
        )
    };
    let sold = if t.sell.wei == 0 {
        "perda total".to_owned()
    } else {
        written(row.received, currency)
    };
    let real_tax = |order: Option<&Order>| {
        order
            .and_then(|o| book.real.as_ref()?.get(&order_key(&t.pair, o))?.tax_bps)
            .map_or_else(String::new, |bps| {
                format!(" · na rede {}%", decimal(bps as f64 / 100.0, 1))
            })
    };
    let lines = [
        (
            "Mínimo aceito",
            minimum(buy, &amount),
            minimum(sell, &bnb_value),
        ),
        ("Simulado", amount(p.tokens_bought()), sold),
        ("Real na rede", real(buy, &amount), real(sell, &bnb_value)),
        (
            "Taxa do token (já no preço)",
            tax(buy, p.tax_measured) + &real_tax(buy),
            tax(sell, None) + &real_tax(sell),
        ),
        (
            "Tempo para decidir",
            think(buy.and_then(|o| o.think_us)),
            think(sell.and_then(|o| o.think_us)),
        ),
    ];
    Grid::new("orders")
        .num_columns(3)
        .spacing([14.0, 3.0])
        .min_col_width(230.0)
        .show(ui, |ui| {
            for head in ["", "Compra", "Venda"] {
                ui.label(muted(head));
            }
            ui.end_row();
            for (name, buy, sell) in lines {
                ui.label(muted(name));
                text(ui, buy);
                text(ui, sell);
                ui.end_row();
            }
        });
    text(
        ui,
        format!(
            "Tokens comprados: {} · vendidos: {}",
            amount(p.tokens_bought()),
            amount(p.tokens_sold())
        ),
    );
    ui.label(muted(
        "Taxa da corretora: 0,25% em cada lado, já dentro do preço; não é descontada de novo.",
    ));
}

fn decision(ui: &mut Ui, book: &Book, id: &OrderKey, currency: Currency) -> Option<Next> {
    let ledger = &book.ledger;
    let i = ledger.decisions.iter().position(|d| &d.key() == id)?;
    let d = ledger.decisions.get(i)?;
    let mut next = title(ui, format!("Decisão sobre {}", short(&d.pair)), &d.pair);
    let (_, word, reason) = verdict_words(&d.verdict);
    let estimated = book.amounts.decisions.get(i).copied().flatten();
    let spend = book.amounts.spends.get(i).copied().unwrap_or_default();
    let tax = match d.tax_measured {
        Some(true) => "medida",
        Some(false) => "não foi medida",
        None => NOT_MEASURED,
    };
    facts(
        ui,
        "decision",
        &[
            ("Hora", clock(d.at_ms as f64, "%d/%m %H:%M:%S")),
            ("Decisão", word.to_owned()),
            ("Confiança do modelo", certainty(d.chance)),
            (
                "Estimado antes de comprar",
                estimated.map_or_else(|| NOT_MEASURED.to_owned(), |m| money::named(m, currency)),
            ),
            ("Valor da ordem", written(spend, currency)),
            ("Tempo para decidir", think(d.think_us)),
            ("Taxa do token na decisão", tax.to_owned()),
            (
                "Real na rede",
                real_order(book, id, |_| "compraria".to_owned()),
            ),
        ],
    );
    if !reason.is_empty() {
        text(ui, format!("Motivo: {reason}."));
    }
    let made = |orders: &[Order]| orders.first().is_some_and(|o| o.cursor == (d.at_ms, d.seq));
    if let Some(t) = ledger
        .trades
        .iter()
        .find(|t| t.pair == d.pair && made(&t.position.orders))
    {
        if ui.button("Ver o trade que saiu desta decisão").clicked() {
            next = Next::Trade(Box::new(t.clone()));
        }
    } else if let Some(open) = ledger.open(&d.pair).filter(|o| made(&o.position.orders))
        && ui.button("Ver a posição aberta por esta decisão").clicked()
    {
        next = Next::Position(d.pair.clone(), open.entry.at_ms);
    }
    Some(next)
}

fn position(ui: &mut Ui, book: &Book, pair: &str, currency: Currency, now_ms: i64) -> Option<Next> {
    let open = book.ledger.open(pair)?;
    let next = title(ui, format!("Posição aberta em {}", short(pair)), pair);
    let p = &open.position;
    let buy = p.orders.iter().find(|o| o.buy && o.outcome == "filled");
    let of = |amounts: &std::collections::BTreeMap<String, Money>| {
        amounts.get(pair).copied().unwrap_or_default()
    };
    let estimated = book
        .amounts
        .estimated_open
        .get(pair)
        .map_or_else(|| NOT_MEASURED.to_owned(), |m| money::named(*m, currency));
    let real = buy.map_or_else(
        || NOT_YET.to_owned(),
        |o| real_order(book, &order_key(pair, o), |_| "compraria".to_owned()),
    );
    facts(
        ui,
        "position",
        &[
            ("Entrada", clock(open.entry.at_ms as f64, "%d/%m %H:%M:%S")),
            ("Aberta há", held(now_ms.saturating_sub(open.entry.at_ms))),
            ("Gasto", written(of(&book.amounts.open), currency)),
            (
                "Taxas de rede até agora",
                written(of(&book.amounts.open_fees), currency),
            ),
            ("Confiança do modelo", certainty(p.chance)),
            ("Estimado antes de comprar", estimated),
            ("Tempo para decidir", think(buy.and_then(|o| o.think_us))),
            ("Taxa do token na compra", tax(buy, p.tax_measured)),
            ("Real na rede", real),
        ],
    );
    ui.label(muted(
        "Recebido e resultado aparecem depois da venda. A posição conta ao custo.",
    ));
    Some(next)
}

/// Asks before the wallet is reset, and takes a new starting value.
pub fn wallet_dialog(
    ctx: &egui::Context,
    book: &Book,
    view: &mut View,
    currency: Currency,
    now_ms: i64,
) {
    let Some(mut dialog) = view.dialog.clone() else {
        return;
    };
    let current = book.stored.wallet;
    let initial = written(book.amounts.initial, currency);
    let kind = std::mem::discriminant(&dialog);
    let (answer, close) = modal(ctx, ("wallet", kind), 480.0, |ui| match &mut dialog {
        Dialog::Reset => {
            ui.label(
                RichText::new("Zerar a carteira?")
                    .color(TEXT)
                    .strong()
                    .size(18.0),
            );
            // The value is kept in BNB, so no USDT figure is promised for the new start.
            let what = "Totais, dias, curva e listas desta tela passam a começar agora, com o \
                        mesmo valor inicial em BNB; nada é apagado e \"Desfazer\" traz a \
                        carteira anterior.";
            ui.add(egui::Label::new(RichText::new(what).color(TEXT)).wrap());
            answers(ui, "Zerar").map(|yes| {
                yes.then_some(Wallet {
                    since_ms: now_ms,
                    ..current
                })
            })
        }
        Dialog::Edit { text, error } => {
            ui.label(
                RichText::new("Valor inicial da carteira")
                    .color(TEXT)
                    .strong()
                    .size(18.0),
            );
            ui.label(muted(format!(
                "Hoje: {initial}. A data de início da carteira não muda."
            )));
            let mut entered = false;
            ui.horizontal(|ui| {
                let field = ui.add(TextEdit::singleline(text).desired_width(180.0));
                entered = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if !field.has_focus() && !entered && text.is_empty() {
                    field.request_focus();
                }
                ui.label(RichText::new(currency.name()).color(TEXT));
            });
            if let Some(error) = error {
                ui.label(RichText::new(error.clone()).color(AMBER));
            }
            let asked = answers(ui, "Salvar").or(entered.then_some(true));
            match asked {
                Some(true) => match wallet::parse_amount(text, currency, book.start_price) {
                    Ok(initial_wei) => Some(Some(Wallet {
                        initial_wei,
                        ..current
                    })),
                    Err(why) => {
                        *error = Some(why);
                        None
                    }
                },
                Some(false) => Some(None),
                None => None,
            }
        }
    });
    match answer {
        Some(wallet) => {
            view.dialog = None;
            view.wallet = wallet;
        }
        None => view.dialog = (!close).then_some(dialog),
    }
}

/// Cancel and `yes`, on the right; `None` while neither is pressed.
fn answers(ui: &mut Ui, yes: &str) -> Option<bool> {
    let mut answer = None;
    ui.add_space(6.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ui.add(Button::new(yes)).clicked() {
            answer = Some(true);
        }
        if ui.button("Cancelar").clicked() {
            answer = Some(false);
        }
    });
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_token_amounts_are_written_without_rounding_up() {
        assert_eq!(think(None), "não medido");
        assert_eq!(think(Some(350)), "0,35 ms");
        assert_eq!(think(Some(12_900)), "12 ms");
        assert_eq!(think(Some(1_250_000)), "1,2 s");
        assert_eq!(held(55_000), "55 s");
        assert_eq!(held(115_000), "1 min 55 s");
        assert_eq!(held(7_500_000), "2 h 5 min");
        assert_eq!(held(47 * 3_600_000), "47 h 0 min");
        assert_eq!(held(50 * 3_600_000), "2 d 2 h");
        assert_eq!(
            tokens(25_094_716_565_639_936_760, Some(18)).as_deref(),
            Some("25,0947")
        );
        assert_eq!(tokens(1_234, Some(2)).as_deref(), Some("12,34"));
        assert_eq!(tokens(7, Some(0)).as_deref(), Some("7"));
        // Unknown decimals give no number, and absurd ones no panic.
        assert_eq!(tokens(7, None), None);
        assert_eq!(tokens(7, Some(200)), None);
    }
}

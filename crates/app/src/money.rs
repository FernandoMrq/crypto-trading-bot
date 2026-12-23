//! The money rule: an amount in USDT is at the BNB price of the moment it happened, so a
//! finished trade or day never changes value. Screens write amounts only through here.

use std::collections::BTreeMap;

use crate::audit::{Ledger, day_of};
use crate::candles::{self, Candle};
use crate::health::bnb;

/// USDT per BNB, by the close time of the 1 min candle that said so.
pub type Prices = BTreeMap<i64, f64>;

/// The oldest a candle may be to price an event.
pub const PRICE_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// Sums keep millionths of a USDT and are rounded only when written.
const MICRO: f64 = 1e6;
const MICRO_PER_CENT: i128 = 10_000;
/// The last digit a BNB amount shows.
const WEI_PER_SHOWN: i128 = 10_000_000_000_000;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Currency {
    #[default]
    Usdt,
    Bnb,
}

impl Currency {
    pub fn name(self) -> &'static str {
        match self {
            Currency::Usdt => "USDT",
            Currency::Bnb => "BNB",
        }
    }
}

/// One amount in both currencies: exact from the log, and converted when it happened.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Money {
    pub wei: i128,
    pub micro_usdt: i128,
}

impl Money {
    /// An amount known only as a number of `currency`'s own units.
    pub fn in_unit(currency: Currency, units: i128) -> Self {
        match currency {
            Currency::Usdt => Money {
                wei: 0,
                micro_usdt: units,
            },
            Currency::Bnb => Money {
                wei: units,
                micro_usdt: 0,
            },
        }
    }

    pub fn units(self, currency: Currency) -> i128 {
        match currency {
            Currency::Usdt => self.micro_usdt,
            Currency::Bnb => self.wei,
        }
    }

    pub fn add(self, other: Money) -> Money {
        Money {
            wei: self.wei.saturating_add(other.wei),
            micro_usdt: self.micro_usdt.saturating_add(other.micro_usdt),
        }
    }

    /// `self` less `part` as both are written, so that the three figures add up on screen.
    pub fn less_as_shown(self, part: Money) -> Money {
        let cents = |micro| shown_cents(micro).saturating_mul(MICRO_PER_CENT);
        let digits = |wei: i128| (wei / WEI_PER_SHOWN).saturating_mul(WEI_PER_SHOWN);
        Money {
            wei: digits(self.wei).saturating_sub(digits(part.wei)),
            micro_usdt: cents(self.micro_usdt).saturating_sub(cents(part.micro_usdt)),
        }
    }

    /// For drawing only.
    pub fn drawn(currency: Currency, units: i128) -> f64 {
        match currency {
            Currency::Usdt => units as f64 / MICRO,
            Currency::Bnb => units as f64 / 1e18,
        }
    }
}

/// Signed, without the unit: `+45,20` in USDT, `+0,07081` in BNB.
pub fn number(money: Money, currency: Currency) -> String {
    if currency == Currency::Bnb {
        return bnb(money.wei).trim_end_matches(" BNB").to_owned();
    }
    let micro = money.micro_usdt;
    let sign = match micro.signum() {
        1 => "+",
        -1 => "-",
        _ => return "0,00".to_owned(),
    };
    if micro.unsigned_abs() < MICRO_PER_CENT.unsigned_abs() {
        return format!("{sign}<0,01");
    }
    let cents = shown_cents(micro).unsigned_abs();
    format!("{sign}{},{:02}", cents / 100, cents % 100)
}

/// To the nearest cent, halves away from zero.
fn shown_cents(micro: i128) -> i128 {
    let half = micro.signum() * (MICRO_PER_CENT / 2);
    micro.saturating_add(half) / MICRO_PER_CENT
}

/// `+45,20 USDT`.
pub fn named(money: Money, currency: Currency) -> String {
    format!("{} {}", number(money, currency), currency.name())
}

/// The price an event at `at_ms` is converted at: the last candle closed at or before it.
pub fn price_at(prices: &Prices, at_ms: i64) -> Option<f64> {
    let (closed_ms, price) = prices.range(..=at_ms).next_back()?;
    (at_ms.saturating_sub(*closed_ms) <= PRICE_MAX_AGE_MS).then_some(*price)
}

/// Whether the amounts can be written in USDT.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Rates {
    /// Every amount has the price of its moment.
    Ready,
    /// The price history is still being read.
    #[default]
    Loading,
    /// Some amount has none.
    Missing,
}

/// A run's amounts, converted once per reading.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Amounts {
    pub rates: Rates,
    /// Every settled order.
    pub net: Money,
    /// Trades with a profit.
    pub gains: Money,
    pub winners: usize,
    /// Cost of the open positions, each at its entry.
    pub invested: Money,
    /// Result of each UTC day with a settled order, by the day's start.
    pub days: BTreeMap<i64, Money>,
    /// Aligned with `Ledger::trades`: the result at closing, and the price used.
    pub trades: Vec<(Money, Option<f64>)>,
    /// Cost of each open position, by pair.
    pub open: BTreeMap<String, Money>,
    /// Aligned with `Ledger::decisions`: the expected value.
    pub decisions: Vec<Option<Money>>,
    /// The accumulated result of each currency, from its own running balances.
    pub curve_usdt: Vec<Candle<i128>>,
    pub curve_bnb: Vec<Candle<i128>>,
    pub curve_step_ms: i64,
}

impl Amounts {
    /// The currency the screen can be in when `chosen` is asked for.
    pub fn shown(&self, chosen: Currency) -> Currency {
        if self.rates == Rates::Ready {
            chosen
        } else {
            Currency::Bnb
        }
    }

    pub fn curve(&self, currency: Currency) -> &[Candle<i128>] {
        match currency {
            Currency::Usdt => &self.curve_usdt,
            Currency::Bnb => &self.curve_bnb,
        }
    }

    /// Since a day's start; zero before the first settlement.
    pub fn since(&self, day_ms: i64) -> Money {
        self.days
            .range(day_ms..)
            .fold(Money::default(), |sum, (_, day)| sum.add(*day))
    }
}

/// `prices` is `None` while the history is being read.
pub fn convert(ledger: &Ledger, prices: Option<&Prices>) -> Amounts {
    let mut missing = false;
    // The amount of an event, with the price used; without one, only the exact amount.
    let mut at = |wei: i128, at_ms: i64| {
        let price = prices.and_then(|p| price_at(p, at_ms));
        missing |= price.is_none();
        let micro = price.map_or(0.0, |p| (wei as f64 / 1e18 * p * MICRO).round());
        let money = Money {
            wei,
            micro_usdt: micro as i128,
        };
        (money, price)
    };
    // The exact day totals are the ledger's; each settlement adds its conversion to its day.
    let days = ledger.by_day().into_iter().map(|(day, wei)| {
        let money = Money { wei, micro_usdt: 0 };
        (day, money)
    });
    let mut amounts = Amounts {
        days: days.collect(),
        ..Amounts::default()
    };
    let mut running = Vec::with_capacity(ledger.results.len());
    for (at_ms, wei) in &ledger.results {
        let (money, _) = at(*wei, *at_ms);
        amounts.net = amounts.net.add(money);
        running.push((*at_ms, amounts.net));
        let total = amounts.days.entry(day_of(*at_ms)).or_default();
        total.micro_usdt = total.micro_usdt.saturating_add(money.micro_usdt);
    }
    for trade in &ledger.trades {
        let (money, price) = at(trade.result_wei, trade.sell.at_ms);
        if trade.result_wei > 0 {
            amounts.gains = amounts.gains.add(money);
            amounts.winners += 1;
        }
        amounts.trades.push((money, price));
    }
    for position in ledger.book.positions() {
        let entry = ledger
            .entry(&position.pair)
            .map_or(position.opened_cursor.available_at_ms, |leg| leg.at_ms);
        let cost = i128::try_from(position.cost.0).unwrap_or(i128::MAX);
        let (money, _) = at(cost, entry);
        amounts.invested = amounts.invested.add(money);
        amounts.open.insert(position.pair.clone(), money);
    }
    for decision in &ledger.decisions {
        let wei = decision.expected_bnb.filter(|v| v.is_finite());
        let money = wei.map(|v| at((v * 1e18).round() as i128, decision.at_ms).0);
        amounts.decisions.push(money);
    }
    amounts.rates = match prices {
        None => Rates::Loading,
        Some(_) if missing => Rates::Missing,
        Some(_) => Rates::Ready,
    };
    if let (Some((first, _)), Some((last, _))) = (running.first(), running.last()) {
        let step = candles::interval(*first, *last);
        let offset = candles::local_offset_ms(*first);
        // Each currency from its own balances: converted candles would have other highs.
        let curve = |currency| {
            let points: Vec<_> = running
                .iter()
                .map(|(t, m)| (*t, m.units(currency)))
                .collect();
            candles::candles(&points, step, offset, Some(0))
        };
        amounts.curve_usdt = curve(Currency::Usdt);
        amounts.curve_bnb = curve(Currency::Bnb);
        amounts.curve_step_ms = step;
    }
    amounts
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::audit::tests::fixture;

    const BNB: i128 = 1_000_000_000_000_000_000;
    const MINUTE: i64 = 60 * 1000;

    /// A price that steps up every minute, so two events rarely share one.
    fn rising(ledger: &Ledger) -> Prices {
        let from = ledger.results.first().unwrap().0 - 60 * MINUTE;
        let to = ledger.results.last().unwrap().0 + 60 * MINUTE;
        (0..)
            .map(|i| (from + i * MINUTE, 500.0 + i as f64 * 0.37))
            .take_while(|(at, _)| *at <= to)
            .collect()
    }

    #[test]
    fn the_price_is_of_the_candle_closed_at_or_before_the_event() {
        let prices = Prices::from([(1_000, 600.0), (2_000, 700.0)]);

        assert_eq!(price_at(&prices, 999), None);
        assert_eq!(price_at(&prices, 1_000), Some(600.0));
        assert_eq!(price_at(&prices, 1_999), Some(600.0));
        assert_eq!(price_at(&prices, 2_000 + PRICE_MAX_AGE_MS), Some(700.0));
        assert_eq!(price_at(&prices, 2_001 + PRICE_MAX_AGE_MS), None);
    }

    #[test]
    fn each_event_is_converted_at_its_own_time_and_a_later_price_changes_nothing() {
        let mut ledger = Ledger::default();
        ledger.results = vec![(10_000, -BNB / 100), (90_000, 2 * BNB / 100)];
        let mut prices = Prices::from([(0, 500.0), (60_000, 700.0)]);

        let before = convert(&ledger, Some(&prices));
        prices.insert(120_000, 9_000.0);
        let after = convert(&ledger, Some(&prices));

        // -0,01 BNB at 500 and +0,02 BNB at 700.
        assert_eq!(before.net.micro_usdt, -5_000_000 + 14_000_000);
        assert_eq!(before.days, after.days);
        assert_eq!(before.net, after.net);
        assert_eq!(before.rates, Rates::Ready);
    }

    #[test]
    fn the_net_is_the_end_of_the_curve_and_the_sum_of_the_days() {
        let mut ledger = fixture();
        let last = ledger.results.last().unwrap().0;
        ledger.results.push((last + 86_400_000, -BNB / 3_000));

        let amounts = convert(&ledger, Some(&rising(&ledger)));

        assert_eq!(amounts.rates, Rates::Ready);
        for currency in [Currency::Usdt, Currency::Bnb] {
            let net = amounts.net.units(currency);
            assert_eq!(amounts.curve(currency).last().unwrap().close, net);
            let days = amounts.since(i64::MIN).units(currency);
            assert_eq!(days, net);
        }
        assert!(amounts.days.len() > 1);
        assert_eq!(amounts.trades.len(), ledger.trades.len());
    }

    #[test]
    fn the_three_totals_add_up_exactly_as_written() {
        // Rounded on their own, 1,006 gained and -1,996 left would give a loss of 3,00.
        let gains = Money {
            wei: 2_000_009_000_000_000,
            micro_usdt: 1_006_000,
        };
        let net = Money {
            wei: -999_999_000_000_000,
            micro_usdt: -1_996_000,
        };

        let lost = net.less_as_shown(gains);

        assert_eq!(number(gains, Currency::Usdt), "+1,01");
        assert_eq!(number(net, Currency::Usdt), "-2,00");
        assert_eq!(number(lost, Currency::Usdt), "-3,01");
        assert_eq!(number(gains, Currency::Bnb), "+0,00200");
        assert_eq!(number(net, Currency::Bnb), "-0,00099");
        assert_eq!(number(lost, Currency::Bnb), "-0,00299");
    }

    #[test]
    fn a_non_zero_amount_under_a_cent_is_not_written_as_zero() {
        let micro = |micro_usdt| Money { wei: 0, micro_usdt };
        assert_eq!(number(micro(1), Currency::Usdt), "+<0,01");
        assert_eq!(number(micro(-9_999), Currency::Usdt), "-<0,01");
        assert_eq!(number(micro(10_000), Currency::Usdt), "+0,01");
        assert_eq!(number(micro(0), Currency::Usdt), "0,00");
        assert_eq!(number(micro(-1_234_567_890), Currency::Usdt), "-1234,57");
        assert_eq!(named(micro(45_200_000), Currency::Usdt), "+45,20 USDT");
    }

    #[test]
    fn one_amount_without_a_price_leaves_everything_in_bnb() {
        let mut ledger = fixture();
        let prices = rising(&ledger);
        assert_eq!(convert(&ledger, Some(&prices)).rates, Rates::Ready);
        assert_eq!(convert(&ledger, None).rates, Rates::Loading);
        ledger.results.insert(0, (1, -1));

        let amounts = convert(&ledger, Some(&prices));

        assert_eq!(amounts.rates, Rates::Missing);
        assert_eq!(amounts.shown(Currency::Usdt), Currency::Bnb);
        // The exact amounts are there all the same.
        assert_eq!(amounts.curve_bnb.last().unwrap().close, amounts.net.wei);
    }
}

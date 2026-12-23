//! Candles for both charts: time-ordered points become open, high, low and close per
//! interval, and one function draws them.

use chrono::{Local, Offset, TimeZone};
use eframe::egui::{Color32, Stroke};
use egui_plot::{Line, PlotUi, Polygon};

use crate::MUTED;

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const INTERVALS: [(i64, &str); 9] = [
    (5 * SECOND, "5 s"),
    (15 * SECOND, "15 s"),
    (30 * SECOND, "30 s"),
    (MINUTE, "1 min"),
    (5 * MINUTE, "5 min"),
    (15 * MINUTE, "15 min"),
    (HOUR, "1 h"),
    (4 * HOUR, "4 h"),
    (24 * HOUR, "1 dia"),
];
const TARGET: i64 = 90;
/// Times are read from files: a damaged one must not ask for millions of candles.
const MAX: i64 = 200;
pub const GAIN: Color32 = Color32::from_rgb(0, 168, 136);
pub const LOSS: Color32 = Color32::from_rgb(235, 98, 99);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candle<T> {
    pub from_ms: i64,
    pub to_ms: i64,
    pub open: T,
    pub high: T,
    pub low: T,
    pub close: T,
}

impl<T: Copy> Candle<T> {
    pub fn map<U>(self, to: impl Fn(T) -> U) -> Candle<U> {
        Candle {
            from_ms: self.from_ms,
            to_ms: self.to_ms,
            open: to(self.open),
            high: to(self.high),
            low: to(self.low),
            close: to(self.close),
        }
    }
}

/// The smallest interval of the list that splits the span into about [`TARGET`] candles.
pub fn interval(from_ms: i64, to_ms: i64) -> i64 {
    INTERVALS
        .into_iter()
        .map(|(step, _)| step)
        .find(|step| {
            to_ms
                .div_euclid(*step)
                .saturating_sub(from_ms.div_euclid(*step))
                < TARGET
        })
        .unwrap_or(24 * HOUR)
}

pub fn interval_name(step: i64) -> &'static str {
    INTERVALS
        .into_iter()
        .find(|(s, _)| *s == step)
        .map_or("?", |(_, name)| name)
}

/// What local clocks are ahead of UTC at `at_ms`, so intervals start on round local times.
// shortcut: one offset per chart; a span across a daylight saving change is off by an hour.
pub fn local_offset_ms(at_ms: i64) -> i64 {
    Local.timestamp_millis_opt(at_ms).earliest().map_or(0, |t| {
        i64::from(t.offset().fix().local_minus_utc()) * SECOND
    })
}

/// One candle per interval from the first point to the last, oldest first. Each opens at
/// the close before it (`before`, or the first value); an interval without points is flat.
pub fn candles<T: Copy + PartialOrd>(
    points: &[(i64, T)],
    step: i64,
    offset_ms: i64,
    before: Option<T>,
) -> Vec<Candle<T>> {
    let (Some((start, first)), Some((end, _))) = (points.first(), points.last()) else {
        return Vec::new();
    };
    let slot = |ms: i64| ms.saturating_add(offset_ms).div_euclid(step);
    let last = slot(*end).max(slot(*start));
    let from = slot(*start).max(last.saturating_sub(MAX - 1));
    let mut close = before.unwrap_or(*first);
    let mut rest = points.iter().peekable();
    while let Some((_, value)) = rest.next_if(|(at, _)| slot(*at) < from) {
        close = *value;
    }
    (from..=last)
        .map(|i| {
            let from_ms = i.saturating_mul(step).saturating_sub(offset_ms);
            let mut c = Candle {
                from_ms,
                to_ms: from_ms.saturating_add(step),
                open: close,
                high: close,
                low: close,
                close,
            };
            // A point written out of order counts in the interval being built.
            while let Some((_, value)) = rest.next_if(|(at, _)| slot(*at) <= i) {
                if *value > c.high {
                    c.high = *value;
                }
                if *value < c.low {
                    c.low = *value;
                }
                c.close = *value;
            }
            close = c.close;
            c
        })
        .collect()
}

/// Candles of what happened up to `at_ms` and of what happened after, the interval that
/// contains that instant cut in two, so a later move never looks like part of the first.
pub fn split<T: Copy + PartialOrd>(
    points: &[(i64, T)],
    at_ms: i64,
    step: i64,
    offset_ms: i64,
) -> (Vec<Candle<T>>, Vec<Candle<T>>) {
    let cut = points.partition_point(|(at, _)| *at <= at_ms);
    let (held, later) = points.split_at(cut);
    let Some((_, sold)) = held.last().copied() else {
        return (Vec::new(), candles(later, step, offset_ms, None));
    };
    // The price held until the sale, and what came after starts from it.
    let until: Vec<_> = held.iter().copied().chain([(at_ms, sold)]).collect();
    let mut held = candles(&until, step, offset_ms, None);
    if let Some(last) = held.last_mut() {
        last.to_ms = last.to_ms.min(at_ms);
    }
    let mut after = Vec::new();
    if !later.is_empty() {
        let since: Vec<_> = [(at_ms, sold)]
            .into_iter()
            .chain(later.iter().copied())
            .collect();
        after = candles(&since, step, offset_ms, None);
        if let Some(first) = after.first_mut() {
            first.from_ms = first.from_ms.max(at_ms);
        }
    }
    (held, after)
}

/// The candle whose interval holds `at_ms`.
pub fn at<T>(candles: &[Candle<T>], at_ms: i64) -> Option<&Candle<T>> {
    candles
        .iter()
        .find(|c| (c.from_ms..c.to_ms).contains(&at_ms))
}

/// Hollow when rising, filled when falling, a neutral line when flat.
pub fn draw<'a>(plot: &mut PlotUi<'a>, candles: impl Iterator<Item = Candle<f64>>, muted: bool) {
    // Data units in one point of the screen; not finite before the first layout.
    let [dx, dy] = plot
        .transform()
        .dvalue_dpos()
        .map(|v| if v.is_finite() { v.abs() } else { 0.0 });
    for c in candles {
        let middle = c.from_ms as f64 / 2.0 + c.to_ms as f64 / 2.0;
        let half = (c.to_ms.saturating_sub(c.from_ms) as f64 * 0.36).max(dx / 2.0);
        let (left, right) = (middle - half, middle + half);
        let (bottom, top) = (c.open.min(c.close), c.open.max(c.close));
        let color = if muted || c.open == c.close {
            MUTED
        } else if c.close > c.open {
            GAIN
        } else {
            LOSS
        };
        let color = if muted {
            color.gamma_multiply(0.55)
        } else {
            color
        };
        let line = |plot: &mut PlotUi<'a>, from: [f64; 2], to: [f64; 2]| {
            plot.line(
                Line::new("", vec![from, to])
                    .color(color)
                    .width(1.0)
                    .allow_hover(false),
            );
        };
        // Wicks stop at the body: a hollow one stays hollow.
        if c.high > top {
            line(plot, [middle, top], [middle, c.high]);
        }
        if c.low < bottom {
            line(plot, [middle, c.low], [middle, bottom]);
        }
        if c.open == c.close {
            line(plot, [left, c.close], [right, c.close]);
            continue;
        }
        let top = top.max(bottom + dy);
        let fill = if c.close > c.open {
            Color32::TRANSPARENT
        } else {
            color
        };
        plot.polygon(
            Polygon::new(
                "",
                vec![[left, bottom], [right, bottom], [right, top], [left, top]],
            )
            .fill_color(fill)
            .stroke(Stroke::new(1.0, color))
            .allow_hover(false),
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn ohlc(c: &Candle<i64>) -> (i64, i64, i64, i64) {
        (c.open, c.high, c.low, c.close)
    }

    #[test]
    fn a_known_series_gives_its_open_high_low_and_close() {
        let points = [(1_000, 10), (20_000, 15), (40_000, 7), (59_000, 12)];
        let next = [(61_000, 9), (62_000, 20)];
        let all: Vec<_> = points.into_iter().chain(next).collect();

        let made = candles(&all, MINUTE, 0, Some(0));

        assert_eq!(made.len(), 2);
        assert_eq!((made[0].from_ms, made[0].to_ms), (0, MINUTE));
        assert_eq!(ohlc(&made[0]), (0, 15, 0, 12));
        // It opens at the close before, which is part of what the interval spanned.
        assert_eq!(ohlc(&made[1]), (12, 20, 9, 20));
    }

    #[test]
    fn an_interval_without_points_carries_the_close_and_one_point_is_one_candle() {
        let made = candles(&[(0, 5), (3 * MINUTE, 8)], MINUTE, 0, None);
        assert_eq!(made.len(), 4);
        assert_eq!(ohlc(&made[1]), (5, 5, 5, 5));
        assert_eq!(ohlc(&made[2]), (5, 5, 5, 5));
        assert_eq!(ohlc(&made[3]), (5, 8, 5, 8));

        let one = candles(&[(90_000, 3)], MINUTE, 0, None);
        assert_eq!((one.len(), ohlc(&one[0])), (1, (3, 3, 3, 3)));
        assert!(candles::<i64>(&[], MINUTE, 0, None).is_empty());
    }

    #[test]
    fn intervals_start_on_round_local_times() {
        // Local clocks three hours behind UTC: a day starts at 03:00 UTC.
        let made = candles(&[(4 * HOUR, 1)], 24 * HOUR, -3 * HOUR, None);
        assert_eq!(made[0].from_ms, 3 * HOUR);
    }

    #[test]
    fn the_interval_is_the_smallest_that_gives_about_ninety_candles() {
        assert_eq!(interval(0, 0), 5 * SECOND);
        assert_eq!(interval(0, 90 * 5 * SECOND - 1), 5 * SECOND);
        assert_eq!(interval(0, 90 * 5 * SECOND), 15 * SECOND);
        assert_eq!(interval(0, 90 * HOUR - 1), HOUR);
        assert_eq!(interval(0, 90 * HOUR), 4 * HOUR);
        assert_eq!(interval(0, 1_000 * 24 * HOUR), 24 * HOUR);
        assert_eq!(interval_name(MINUTE), "1 min");
    }

    #[test]
    fn damaged_times_neither_panic_nor_ask_for_endless_candles() {
        let points = [(i64::MIN, 1), (0, 2), (i64::MAX, 3)];
        let step = interval(i64::MIN, i64::MAX);

        let made = candles(&points, step, -3 * HOUR, None);

        assert!(!made.is_empty() && made.len() <= MAX as usize);
        assert_eq!(made.last().unwrap().close, 3);
        let (held, after) = split(&points, i64::MIN, step, 3 * HOUR);
        assert!(held.len() <= MAX as usize && after.len() <= MAX as usize);
        // Times out of order do not go back in time.
        let back = candles(&[(2 * MINUTE, 1), (0, 9)], MINUTE, 0, None);
        assert_eq!((back.len(), ohlc(&back[0])), (1, (1, 9, 1, 9)));
    }

    #[test]
    fn the_interval_of_a_sale_is_cut_at_the_sale() {
        // Sold at 90 s; the price collapses within the same minute.
        let points = [(0, 100), (70_000, 120), (100_000, 1), (130_000, 2)];

        let (held, after) = split(&points, 90_000, MINUTE, 0);

        let last = held.last().unwrap();
        assert_eq!((last.from_ms, last.to_ms), (MINUTE, 90_000));
        assert_eq!(ohlc(last), (100, 120, 100, 120));
        assert_eq!((after[0].from_ms, after[0].to_ms), (90_000, 2 * MINUTE));
        assert_eq!(ohlc(&after[0]), (120, 120, 1, 1));
        assert_eq!(after.len(), 2);
        // No price between the last one and the sale: it holds flat up to the sale.
        let (held, after) = split(&[(0, 100)], 150_000, MINUTE, 0);
        assert_eq!((held.len(), held[2].to_ms), (3, 150_000));
        assert!(after.is_empty());
    }
}

#![allow(clippy::unwrap_used)]
//! Parity with `btc_trend` in `research/confirm.py`, which made the fixture.

use strategies::btc_trend;

const FIXTURE: &str = include_str!("fixtures/btc_trend.csv");

#[test]
fn matches_the_python_rule_from_the_57th_day_on() {
    let rows: Vec<(f64, f64)> = FIXTURE
        .lines()
        .skip(1)
        .map(|line| {
            let mut fields = line.split(',').skip(1);
            let mut next = || fields.next().unwrap().parse().unwrap();
            (next(), next())
        })
        .collect();
    let closes: Vec<f64> = rows.iter().map(|r| r.0).collect();
    assert!(closes.len() > 600);
    for (i, (_, share)) in rows.iter().enumerate().skip(56) {
        let got = btc_trend(&closes[..=i]).unwrap().share;
        assert!((got - share).abs() <= 1e-9, "row {i}: {got} != {share}");
    }
}

#[test]
fn says_nothing_without_57_good_closes() {
    let mut closes = vec![100.0; 57];
    assert!(btc_trend(&closes).is_some());
    assert!(btc_trend(&closes[1..]).is_none());
    closes[3] = 0.0;
    assert!(btc_trend(&closes).is_none());
    closes[3] = f64::NAN;
    assert!(btc_trend(&closes).is_none());
}

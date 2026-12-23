from datetime import date, timedelta

import numpy as np
import pytest

import robots as r


def segment(days=420, coins=12, seed=1):
    rng = np.random.default_rng(seed)
    close = 100 * np.exp(np.cumsum(rng.normal(0, 0.04, (days, coins)), axis=0))
    open_ = np.vstack([close[:1], close[:-1]])
    top, bottom = np.maximum(open_, close) * 1.01, np.minimum(open_, close) * 0.99
    return {
        "days": [date(2018, 1, 1) + timedelta(i) for i in range(days)],
        "symbols": ["BTCUSDT"] + [f"C{i}USDT" for i in range(1, coins)],
        "open": open_,
        "high": top,
        "low": bottom,
        "close": close,
        "quote": rng.lognormal(15, 1, (days, coins)),
    }


def test_nothing_known_today_depends_on_tomorrow():
    seg, cut = segment(), 300
    later = {k: v.copy() if isinstance(v, np.ndarray) else v for k, v in seg.items()}
    for f in r.FIELDS:
        later[f][cut + 1 :] *= np.random.default_rng(2).uniform(0.2, 5, later[f][cut + 1 :].shape)
    a, b = (r.universe(s, size=6) for s in (seg, later))
    assert (a[: cut + 2] == b[: cut + 2]).all()  # the list of day cut + 1 comes from last month
    assert np.array_equal(r.trend_target(seg, a)[:cut], r.trend_target(later, b)[:cut])
    x, y = r.features(seg, a, True)[0], r.features(later, b, True)[0]
    assert np.array_equal(x[: cut + 1], y[: cut + 1], equal_nan=True)
    score = np.random.default_rng(4).normal(size=a.shape)
    one, two = (
        r.careful(s, u, np.where(a, score, np.nan), r.features(s, u)[2], True)
        for s, u in ((seg, a), (later, b))
    )
    assert np.array_equal(one[: cut + 1], two[: cut + 1]) and one.any()


def test_models_only_train_on_results_already_known(monkeypatch):
    seg = segment(days=700)
    allowed = r.universe(seg, size=8)
    seen = []

    def fit(x, y):
        seen.append(len(x))
        return r.Ridge(x, y)

    base, _, _ = r.walk_forward([seg], [allowed], fit)
    later = {k: v.copy() if isinstance(v, np.ndarray) else v for k, v in seg.items()}
    start = seg["days"].index(date(2019, 4, 1))
    for f in ("open", "high", "low", "close"):
        later[f][start:] *= 3 * np.exp(np.arange(len(seg["days"]) - start))[:, None]
    other, _, _ = r.walk_forward([later], [allowed], fit)
    assert seen[0] > 100
    assert np.array_equal(base[0][:start], other[0][:start], equal_nan=True)


def test_wallet_pays_for_what_it_trades_and_for_a_dead_coin():
    seg = segment(days=6, coins=1)
    for f in r.FIELDS:
        seg[f][:] = 100.0
    target = np.zeros((6, 1))
    target[0:2] = 1.0
    net, invested, traded = r.simulate(seg, target)
    assert net[:4] == pytest.approx([0, -r.COST, 0, -r.COST], abs=1e-5)
    assert invested[1:4].tolist() == [1, 1, 0]
    seg["open"][3:] = np.nan
    net, _, _ = r.simulate(seg, np.ones((6, 1)))
    assert net[1] == pytest.approx(-r.COST) and net[2] == pytest.approx(-0.01, abs=1e-5)
    assert net[3] == 0


def test_a_model_that_knows_the_answer_wins_and_noise_does_not():
    seg = segment(days=700, coins=20)
    allowed = r.universe(seg, size=15)
    vol = r.features(seg, allowed)[2]
    answer = np.where(allowed, r.next_week(seg), np.nan)
    good = r.simulate(seg, r.learner_target(seg, answer, vol))[0]
    noise = np.where(allowed, np.random.default_rng(3).normal(size=allowed.shape), np.nan)
    bad = r.simulate(seg, r.learner_target(seg, noise, vol))[0]
    assert good.mean() > 0.005 > abs(bad.mean())


def test_careful_version_skips_wild_coins_and_caps_the_wallet():
    seg = segment(days=300, coins=12)
    allowed = np.ones(seg["close"].shape, bool)
    vol = r.features(seg, allowed)[2]
    score = np.where(np.isfinite(vol), 1.0, np.nan)  # as in walk_forward
    plain = r.learner_target(seg, score, vol)
    safe = r.careful(seg, allowed, score, vol, wallet=0.005)
    daily = np.nan_to_num(r.change(seg["close"], 1))
    assert (daily[171:201] @ plain[200]).std() > 0.005
    assert (daily[171:201] @ safe[200]).std() == pytest.approx(0.005)
    seg["close"][200:, 0] *= 0.5  # a crash of one coin alone: nothing new is bought for a week
    after = r.careful(seg, allowed, score, vol, wallet=9)
    assert after[199, 0] > 0 and after[206, 0] < 1e-12 and after[215, 0] > 0


def test_renamed_coin_is_split_and_a_short_outage_is_not():
    day = date(2022, 5, 1)
    row = [80.0, 81.0, 79.0, 80.0, 1.0]
    halted = {day: row, day + timedelta(5): [8.0] * 5}
    outage = {day: row, day + timedelta(5): row}
    assert [len(p) for p in r.split_renamed(halted)] == [1, 1]
    assert [len(p) for p in r.split_renamed(outage)] == [2]
    assert not r.is_coin("BTCUPUSDT") and not r.is_coin("USDCUSDT") and r.is_coin("JUPUSDT")


def test_every_quarter_gets_a_prediction():
    seg = segment(days=760)
    allowed = r.universe(seg, size=8)
    scores, _, _ = r.walk_forward([seg], [allowed], r.Ridge)
    months = {d.month for d, s in zip(seg["days"], scores[0], strict=True) if np.isfinite(s).any()}
    assert months == set(range(1, 13))

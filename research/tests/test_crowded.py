import numpy as np
import pytest

import crowded as c


def test_signal_shorts_crowded_longs_and_never_looks_ahead():
    rng = np.random.default_rng(1)
    oi = 1000 * np.exp(np.cumsum(rng.normal(0, 0.002, c.N)))
    rate = np.repeat(rng.normal(1e-4, 1e-4, c.N // 96), 96)
    sig = c.signal(oi, rate)
    assert set(np.unique(sig)) == {-1, 0, 1}
    assert rate[sig == -1].mean() > rate.mean() > rate[sig == 1].mean()
    cut = 100 * c.DAY
    oi2, rate2 = oi.copy(), rate.copy()
    oi2[cut:] *= 5
    rate2[cut + 1 :] *= -3
    assert np.array_equal(sig[: cut + 1], c.signal(oi2, rate2)[: cut + 1])


def test_trade_waits_a_bar_pays_funding_and_sells_a_dead_contract():
    price = np.full(c.N, 100.0)
    price[50:] = 110.0
    paid = np.zeros(c.N)
    paid[60] = 0.001
    sig = np.zeros(c.N, int)
    sig[10] = 1
    allowed, btc = np.ones(c.DAYS, bool), np.full(c.N, 1.0)
    ((entry, side, gross, fund, hedge),) = c.trades(sig, price, price, paid, allowed, 96, 24, btc)
    assert (entry, side, hedge) == (12, 1, 0)
    assert gross == pytest.approx(0.1) and fund == pytest.approx(-0.001)
    dead = price.copy()
    dead[70:] = np.nan
    assert c.trades(sig, dead, dead, paid, allowed, 96, 24, btc)[0][2] == pytest.approx(0.089)
    assert c.trades(sig, price, price, paid, ~allowed, 96, 24, btc) == []

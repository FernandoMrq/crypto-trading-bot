import numpy as np
import pytest
from test_robots import segment

import ranking


def test_basket_buys_the_weak_shorts_the_strong_and_pays_costs_and_funding():
    seg = segment(days=200, coins=30)
    paid = np.zeros(seg["open"].shape)
    rows = ranking.baskets(seg, paid, 1, -1, False)
    assert len(rows) > 50
    assert ((rows[:, 1] - rows[:, 2]) >= 0.0016 - 1e-12).all()
    assert ((rows[:, 1] - rows[:, 2]) <= 0.0022 + 1e-12).all()
    other = ranking.baskets(seg, paid, 1, 1, False)
    assert rows[:, 1] == pytest.approx(-other[:, 1])
    t = int(rows[0, 0])
    past = seg["close"][t - 1] / seg["close"][t - 2] - 1
    order, day = np.argsort(past), seg["open"][t + 1] / seg["open"][t] - 1
    assert rows[0, 1] == pytest.approx((day[order[:6]].sum() - day[order[-6:]].sum()) / 12)
    paid[t, order[:6]] = 0.01  # the longs pay, the shorts have no funding that day
    assert ranking.baskets(seg, paid, 1, -1, False)[0, 2] == pytest.approx(rows[0, 2] - 0.005)

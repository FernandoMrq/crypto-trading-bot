import numpy as np
from test_robots import segment

import confirm
import robots as r


def later_changed(seg, cut):
    later = {k: v.copy() if isinstance(v, np.ndarray) else v for k, v in seg.items()}
    for f in r.FIELDS:
        noise = np.random.default_rng(2).uniform(0.5, 2, later[f][cut + 1 :].shape)
        later[f][cut + 1 :] *= noise
    return later


def test_rules_do_not_see_tomorrow():
    seg, cut = segment(days=300, coins=40), 200
    seg["quote"][:] = 1e8
    later = later_changed(seg, cut)
    a, b = (r.universe(s) for s in (seg, later))
    assert np.array_equal(confirm.btc_trend(seg)[0][:cut], confirm.btc_trend(later)[0][:cut])
    assert np.array_equal(confirm.brakes(seg, a)[:cut], confirm.brakes(later, b)[:cut])
    paid = np.random.default_rng(3).normal(0, 0.001, seg["open"].shape)
    other = paid.copy()
    other[cut + 1 :] = 1
    one, two = confirm.carry(seg, paid)[0], confirm.carry(later, other)[0]
    assert np.array_equal(one[:, :cut], two[:, :cut]) and one[0].any()


def test_carry_collects_funding_and_pays_for_trading():
    seg = segment(days=200, coins=40)
    seg["quote"][:] = 1e8
    paid = np.tile(np.where(np.arange(40) < 20, 0.001, -0.001), (200, 1))
    (price, funding, costs), active = confirm.carry(seg, paid)
    day = np.flatnonzero(active)[0] + 10
    assert np.isclose(funding[day], 0.002)  # twice the wallet, one tenth of a percent a day
    assert -0.002 < costs[day] < 0
    dead = {k: v.copy() if isinstance(v, np.ndarray) else v for k, v in seg.items()}
    for f in r.FIELDS:
        dead[f][150:, 39] = np.nan
    gone = confirm.carry(dead, paid)[0]
    assert np.isfinite(gone).all() and not np.array_equal(gone[0], price)

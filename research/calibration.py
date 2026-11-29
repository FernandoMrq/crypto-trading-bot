"""Probability calibration and the metrics that judge it.

The calibrators here are applied the same way in Rust (`crates/model/src/onnx.rs`): the
exported parameters are all it needs, so no sklearn object leaves Python.
"""

from __future__ import annotations

from dataclasses import dataclass

import numpy as np
from sklearn.isotonic import IsotonicRegression
from sklearn.linear_model import LogisticRegression

# Raw scores are clipped here before the logit, in Python and in Rust alike.
EPS = 1e-6
BINS = 10


def logit(p: np.ndarray) -> np.ndarray:
    p = np.clip(np.asarray(p, dtype=np.float64), EPS, 1.0 - EPS)
    return np.log(p / (1.0 - p))


@dataclass(frozen=True)
class Calibrator:
    """`platt`: sigmoid(a * logit(p) + b). `isotonic`: linear interpolation of (x, y), clipped."""

    kind: str
    a: float = 0.0
    b: float = 0.0
    x: tuple[float, ...] = ()
    y: tuple[float, ...] = ()

    def apply(self, p: np.ndarray) -> np.ndarray:
        if self.kind == "platt":
            return 1.0 / (1.0 + np.exp(-(self.a * logit(p) + self.b)))
        return np.interp(np.asarray(p, dtype=np.float64), self.x, self.y)

    def to_json(self) -> dict:
        if self.kind == "platt":
            return {"kind": "platt", "a": self.a, "b": self.b}
        return {"kind": "isotonic", "x": list(self.x), "y": list(self.y)}


def fit_platt(p: np.ndarray, y: np.ndarray) -> Calibrator:
    lr = LogisticRegression(C=1e6, max_iter=1000).fit(logit(p).reshape(-1, 1), y)
    return Calibrator("platt", a=float(lr.coef_[0, 0]), b=float(lr.intercept_[0]))


def fit_isotonic(p: np.ndarray, y: np.ndarray) -> Calibrator:
    iso = IsotonicRegression(y_min=0.0, y_max=1.0, out_of_bounds="clip").fit(p, y)
    return Calibrator(
        "isotonic",
        x=tuple(float(v) for v in iso.X_thresholds_),
        y=tuple(float(v) for v in iso.y_thresholds_),
    )


def brier(p: np.ndarray, y: np.ndarray) -> float:
    return float(np.mean((np.asarray(p, dtype=np.float64) - y) ** 2))


def log_loss(p: np.ndarray, y: np.ndarray) -> float:
    p = np.clip(np.asarray(p, dtype=np.float64), EPS, 1.0 - EPS)
    return float(-np.mean(y * np.log(p) + (1 - y) * np.log(1 - p)))


def reliability(p: np.ndarray, y: np.ndarray, bins: int = BINS) -> list[dict]:
    """Equal-width bins over [0, 1]; empty bins are left out."""
    idx = np.minimum((np.asarray(p) * bins).astype(int), bins - 1)
    rows = []
    for b in range(bins):
        m = idx == b
        if m.any():
            rows.append(
                {
                    "bin": [b / bins, (b + 1) / bins],
                    "n": int(m.sum()),
                    "mean_predicted": float(np.mean(p[m])),
                    "observed_rate": float(np.mean(y[m])),
                }
            )
    return rows


def ece(p: np.ndarray, y: np.ndarray, bins: int = BINS) -> float:
    """Expected calibration error: bin-weighted gap between predicted and observed rate."""
    if len(p) == 0:
        return 0.0
    return float(
        sum(r["n"] * abs(r["mean_predicted"] - r["observed_rate"]) for r in reliability(p, y, bins))
        / len(p)
    )


def precision_at_top_decile(score: np.ndarray, y: np.ndarray) -> tuple[float, int]:
    """Share of positives among the best 10% by `score` (ties broken by row order)."""
    k = max(1, len(score) // 10)
    top = np.argsort(-np.asarray(score), kind="stable")[:k]
    return float(np.mean(y[top])), int(k)


def choose_calibrator(p: np.ndarray, y: np.ndarray) -> tuple[Calibrator, dict]:
    """Picks Platt or isotonic by Brier score, then fits the winner on all of `p`.

    The Brier score is measured out of sample: two contiguous time blocks, each calibrated on
    the other, so isotonic regression cannot win by memorising the data it is scored on.
    """
    half = len(p) // 2
    blocks = [(slice(0, half), slice(half, len(p))), (slice(half, len(p)), slice(0, half))]
    fitters = {"platt": fit_platt, "isotonic": fit_isotonic}
    scores = {}
    for name, fit in fitters.items():
        out = np.empty(len(p))
        for fit_on, score_on in blocks:
            if len(np.unique(y[fit_on])) < 2:
                raise ValueError("calibration needs both classes in each half of the data")
            out[score_on] = fit(p[fit_on], y[fit_on]).apply(p[score_on])
        scores[name] = brier(out, y)
    winner = min(scores, key=lambda k: (scores[k], k != "platt"))
    return fitters[winner](p, y), {"cross_fit_brier": scores, "chosen": winner}

//! Features of one new pair: its pool, its trades, its token's snapshot, its creator.
//!
//! A window feature needs the whole window inside the pair's life, no delivered pair-data
//! gap in it, and every swap of it still kept by the context; otherwise it is missing.

use std::collections::BTreeMap;

use super::{FeatureConfig, FeatureSpec};
use crate::{Amount, Context, PairEventKind, PairOutcome, PairState, Sellable, Table};

const WBNB_DECIMALS: u8 = 18;
const PAIR_GAPS: [Table; 2] = [Table::Pairs, Table::PairEvents];

#[derive(Debug, Clone, Copy)]
pub(super) enum Feature {
    AgeBlocks,
    LiquidityBnb,
    ReserveChange(i64),
    Buys(i64),
    Sells(i64),
    BuyVolumeBnb(i64),
    SellVolumeBnb(i64),
    UniqueBuyers,
    LargestBuyerShare,
    AvgBuyBnbSinceCreation,
    RepeatBuyerShare,
    BuyerHhi,
    BuyTaxBps,
    SellTaxBps,
    Sellable,
    SnapshotMethod,
    LpBurnedShareBps,
    CreatorPriorPairs,
    CreatorKnownOutcomes,
    CreatorRugShare,
}

pub(super) fn features(cfg: &FeatureConfig) -> Vec<(FeatureSpec, Feature)> {
    let spec = |name: String, inputs: &str, f| {
        (
            FeatureSpec {
                name,
                version: 1,
                inputs: inputs.to_owned(),
            },
            f,
        )
    };
    let mut out = vec![
        spec(
            "age_blocks".into(),
            "pairs.block_number; latest delivered block",
            Feature::AgeBlocks,
        ),
        spec(
            "liquidity_bnb".into(),
            "latest Sync quote reserve",
            Feature::LiquidityBnb,
        ),
    ];
    for &w in &cfg.windows_ms {
        let s = w / 1000;
        let reserves = format!("Sync quote reserve now and {s}s ago");
        let swaps = format!("Swap events of the last {s}s");
        out.push(spec(
            format!("reserve_change_{s}s"),
            &reserves,
            Feature::ReserveChange(w),
        ));
        out.push(spec(format!("buys_{s}s"), &swaps, Feature::Buys(w)));
        out.push(spec(format!("sells_{s}s"), &swaps, Feature::Sells(w)));
        out.push(spec(
            format!("buy_volume_bnb_{s}s"),
            &swaps,
            Feature::BuyVolumeBnb(w),
        ));
        out.push(spec(
            format!("sell_volume_bnb_{s}s"),
            &swaps,
            Feature::SellVolumeBnb(w),
        ));
    }
    let since_creation = "Swap events since creation, buyer = `to`";
    let snapshot = "latest delivered token snapshot";
    out.extend([
        spec(
            "unique_buyers".into(),
            since_creation,
            Feature::UniqueBuyers,
        ),
        spec(
            "largest_buyer_share".into(),
            since_creation,
            Feature::LargestBuyerShare,
        ),
        spec(
            "avg_buy_bnb_since_creation".into(),
            "Swap events since creation, buyer = `to`; total buy BNB / buy count",
            Feature::AvgBuyBnbSinceCreation,
        ),
        spec(
            "repeat_buyer_share".into(),
            "Swap events since creation, buyer = `to`; buyers with >=2 buys / unique buyers",
            Feature::RepeatBuyerShare,
        ),
        spec(
            "buyer_hhi".into(),
            "Swap events since creation, buyer = `to`; sum over buyers of (buyer buy BNB / total buy BNB)^2",
            Feature::BuyerHhi,
        ),
        spec("buy_tax_bps".into(), snapshot, Feature::BuyTaxBps),
        spec("sell_tax_bps".into(), snapshot, Feature::SellTaxBps),
        spec(
            "sellable".into(),
            "latest delivered token snapshot; yes=1, no=0, unknown=missing",
            Feature::Sellable,
        ),
        spec(
            "snapshot_method".into(),
            "latest delivered token snapshot; index in snapshot_methods",
            Feature::SnapshotMethod,
        ),
        spec(
            "lp_burned_share_bps".into(),
            snapshot,
            Feature::LpBurnedShareBps,
        ),
    ]);
    let creator = "earlier pairs of the snapshot creator, outcomes settled before now";
    out.extend([
        spec(
            "creator_prior_pairs".into(),
            creator,
            Feature::CreatorPriorPairs,
        ),
        spec(
            "creator_known_outcomes".into(),
            creator,
            Feature::CreatorKnownOutcomes,
        ),
        spec(
            "creator_rug_share".into(),
            creator,
            Feature::CreatorRugShare,
        ),
    ]);
    out
}

pub(super) fn eval(
    f: &Feature,
    ctx: &Context,
    pair: &PairState,
    cfg: &FeatureConfig,
) -> Option<f64> {
    let snap = pair.snapshot();
    match *f {
        Feature::AgeBlocks => ctx
            .last_block()?
            .checked_sub(pair.pair().block_number)
            .map(|b| b as f64),
        Feature::LiquidityBnb => {
            // No `Sync` in a complete history means the pool never held liquidity.
            window_start(ctx, pair, age(ctx, pair))?;
            token_is_0(pair, &cfg.quote_token)?;
            let held = quote_reserve(pair, &cfg.quote_token, true);
            Some(held.map_or(0.0, |q| q.to_f64_lossy(WBNB_DECIMALS)))
        }
        Feature::ReserveChange(w) => {
            let start = window_start(ctx, pair, w)?;
            let now = quote_reserve(pair, &cfg.quote_token, true)?;
            let before = quote_at(pair, &cfg.quote_token, start)?;
            (before.0 > 0).then(|| now.0 as f64 / before.0 as f64 - 1.0)
        }
        Feature::Buys(w) => trades(pair, cfg, window_start(ctx, pair, w)?).map(|t| t.buys as f64),
        Feature::Sells(w) => trades(pair, cfg, window_start(ctx, pair, w)?).map(|t| t.sells as f64),
        Feature::BuyVolumeBnb(w) => {
            trades(pair, cfg, window_start(ctx, pair, w)?).map(|t| t.buy_volume)
        }
        Feature::SellVolumeBnb(w) => {
            trades(pair, cfg, window_start(ctx, pair, w)?).map(|t| t.sell_volume)
        }
        Feature::UniqueBuyers => {
            let t = trades(pair, cfg, window_start(ctx, pair, age(ctx, pair))?)?;
            Some(t.by_buyer.len() as f64)
        }
        Feature::LargestBuyerShare => {
            let t = trades(pair, cfg, window_start(ctx, pair, age(ctx, pair))?)?;
            let largest = t.by_buyer.values().copied().fold(0.0, f64::max);
            (t.buy_volume > 0.0).then(|| largest / t.buy_volume)
        }
        Feature::AvgBuyBnbSinceCreation => {
            let t = trades(pair, cfg, window_start(ctx, pair, age(ctx, pair))?)?;
            (t.buys > 0).then(|| t.buy_volume / t.buys as f64)
        }
        Feature::RepeatBuyerShare => {
            let t = trades(pair, cfg, window_start(ctx, pair, age(ctx, pair))?)?;
            let unique = t.by_buyer.len();
            (unique > 0).then(|| {
                let repeat = t.buy_counts.values().filter(|n| **n >= 2).count();
                repeat as f64 / unique as f64
            })
        }
        Feature::BuyerHhi => {
            let t = trades(pair, cfg, window_start(ctx, pair, age(ctx, pair))?)?;
            (t.buy_volume > 0.0).then(|| {
                t.by_buyer
                    .values()
                    .map(|v| (v / t.buy_volume).powi(2))
                    .sum()
            })
        }
        Feature::BuyTaxBps => snap?.buy_tax_bps.map(f64::from),
        Feature::SellTaxBps => snap?.sell_tax_bps.map(f64::from),
        Feature::Sellable => match snap?.sellable {
            Sellable::Yes => Some(1.0),
            Sellable::No => Some(0.0),
            Sellable::Unknown => None,
        },
        Feature::SnapshotMethod => {
            let method = &snap?.method;
            let id = cfg.snapshot_methods.iter().position(|m| m == method)?;
            Some(id as f64)
        }
        Feature::LpBurnedShareBps => snap?.lp_burned_share_bps.map(f64::from),
        Feature::CreatorPriorPairs => creator_history(ctx, pair).map(|h| h.len() as f64),
        Feature::CreatorKnownOutcomes => creator_history(ctx, pair).map(|h| {
            h.iter()
                .filter(|o| matches!(o, PairOutcome::Rugged | PairOutcome::Survived))
                .count() as f64
        }),
        Feature::CreatorRugShare => {
            let h = creator_history(ctx, pair)?;
            let known = h
                .iter()
                .filter(|o| matches!(o, PairOutcome::Rugged | PairOutcome::Survived))
                .count();
            let rugged = h.iter().filter(|o| **o == PairOutcome::Rugged).count();
            (known > 0).then(|| rugged as f64 / known as f64)
        }
    }
}

fn age(ctx: &Context, pair: &PairState) -> i64 {
    ctx.now_ms() - pair.pair().available_at_ms
}

/// Start of the last `w` ms when it lies inside the pair's life and its data is whole.
fn window_start(ctx: &Context, pair: &PairState, w: i64) -> Option<i64> {
    let start = ctx.now_ms() - w;
    let whole = age(ctx, pair) >= w
        && w > 0
        && !pair.is_stale()
        && !ctx.gap_overlaps(&PAIR_GAPS, start, ctx.now_ms());
    whole.then_some(start)
}

fn token_is_0(pair: &PairState, quote: &str) -> Option<bool> {
    let p = pair.pair();
    if p.token1.eq_ignore_ascii_case(quote) {
        Some(true)
    } else if p.token0.eq_ignore_ascii_case(quote) {
        Some(false)
    } else {
        None
    }
}

fn pick(r: (Amount, Amount), token_is_0: bool) -> Amount {
    if token_is_0 { r.1 } else { r.0 }
}

fn quote_reserve(pair: &PairState, quote: &str, usable: bool) -> Option<Amount> {
    let is_0 = token_is_0(pair, quote)?;
    usable.then(|| pair.reserves().map(|r| pick(r, is_0)))?
}

fn quote_at(pair: &PairState, quote: &str, ms: i64) -> Option<Amount> {
    Some(pick(pair.reserves_at(ms)?, token_is_0(pair, quote)?))
}

#[derive(Default)]
struct Trades {
    buys: u64,
    sells: u64,
    buy_volume: f64,
    sell_volume: f64,
    by_buyer: BTreeMap<String, f64>,
    buy_counts: BTreeMap<String, u64>,
}

/// Swaps delivered after `since_ms`, classified by direction; `None` when the context no
/// longer holds all of them or the pair is not against the quote token.
fn trades(pair: &PairState, cfg: &FeatureConfig, since_ms: i64) -> Option<Trades> {
    let is_0 = token_is_0(pair, &cfg.quote_token)?;
    if !pair.swaps_complete_since(since_ms) {
        return None;
    }
    let mut t = Trades::default();
    for e in pair.swaps().iter().filter(|e| e.available_at_ms > since_ms) {
        let PairEventKind::Swap {
            to,
            amount0_in,
            amount1_in,
            amount0_out,
            amount1_out,
            ..
        } = &e.kind
        else {
            continue;
        };
        let ((tok_in, tok_out), (q_in, q_out)) = if is_0 {
            ((amount0_in, amount0_out), (amount1_in, amount1_out))
        } else {
            ((amount1_in, amount1_out), (amount0_in, amount0_out))
        };
        if tok_out.0 > 0 && q_in.0 > 0 {
            let bnb = q_in.to_f64_lossy(WBNB_DECIMALS);
            t.buys += 1;
            t.buy_volume += bnb;
            let buyer = to.to_lowercase();
            *t.by_buyer.entry(buyer.clone()).or_default() += bnb;
            *t.buy_counts.entry(buyer).or_default() += 1;
        } else if tok_in.0 > 0 && q_out.0 > 0 {
            t.sells += 1;
            t.sell_volume += q_out.to_f64_lossy(WBNB_DECIMALS);
        }
    }
    Some(t)
}

/// Outcomes of the creator's earlier pairs, as known now; `None` while no snapshot has
/// named the creator.
fn creator_history(ctx: &Context, pair: &PairState) -> Option<Vec<PairOutcome>> {
    let own = pair.pair();
    Some(
        ctx.creator_pairs(pair.creator()?)
            .filter(|e| e.pair != own.pair && e.created_ms < own.available_at_ms)
            .map(|e| e.outcome)
            .collect(),
    )
}

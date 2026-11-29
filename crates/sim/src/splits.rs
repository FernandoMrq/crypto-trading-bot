//! Chronological walk-forward folds with an embargo. There is no random split.

/// One fold: validate on `[valid_from_ms, valid_to_ms)`, train on rows decided at or
/// before `train_until_ms` (`valid_from_ms - embargo_ms`). With `embargo_ms >= horizon_ms`
/// every training label closed before validation starts, so no label overlaps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldWindow {
    pub index: usize,
    pub train_until_ms: i64,
    pub valid_from_ms: i64,
    pub valid_to_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Train,
    Valid,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Train => "train",
            Role::Valid => "valid",
        }
    }
}

impl FoldWindow {
    pub fn role(&self, decision_ms: i64) -> Option<Role> {
        if decision_ms <= self.train_until_ms {
            Some(Role::Train)
        } else if (self.valid_from_ms..self.valid_to_ms).contains(&decision_ms) {
            Some(Role::Valid)
        } else {
            None
        }
    }
}

/// Cuts the labelled decision times (`times`, any order) into `folds + 1` blocks of equal
/// row count; fold `i` (1-based) validates on block `i` and trains on what ended before
/// it. Equal counts, not equal durations: new pairs arrive unevenly, with outages, so
/// equal spans of time would leave folds empty.
pub fn walk_forward(
    times: &[i64],
    folds: usize,
    horizon_ms: i64,
    embargo_ms: i64,
) -> Result<Vec<FoldWindow>, String> {
    if embargo_ms < horizon_ms {
        return Err(format!(
            "embargo {embargo_ms} ms is shorter than the label horizon {horizon_ms} ms: \
             training labels would overlap validation"
        ));
    }
    let blocks = folds + 1;
    if folds == 0 || times.len() < blocks {
        return Err(format!(
            "{} labelled rows cannot make {folds} folds (at least 1 fold and {blocks} rows)",
            times.len()
        ));
    }
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    let start = |block: usize| sorted[block * sorted.len() / blocks];
    Ok((1..=folds)
        .map(|i| FoldWindow {
            index: i,
            train_until_ms: start(i) - embargo_ms,
            valid_from_ms: start(i),
            valid_to_ms: if i == folds { i64::MAX } else { start(i + 1) },
        })
        .collect())
}

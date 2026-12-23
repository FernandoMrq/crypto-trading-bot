//! Training data: feature rows taken at decision points, their labels, and the folds.
//!
//! Features come from the same `Context` a strategy sees (`ReplayFeed` + `Context::apply`
//! + `FeatureSet::compute`), so a row is what the bot would have computed live.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{ArrayRef, Float64Array, Int32Array, Int64Array, StringArray};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::record_batch::RecordBatch;
use bot_core::features::{DecisionClock, FeatureConfig, FeatureManifest, FeatureSet};
use bot_core::{Context, ContextConfig, Cursor, EventFeed, TokenSnapshot};
use parquet::arrow::ArrowWriter;
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use serde::{Deserialize, Serialize};
use store::Store;

use crate::holdout::{Holdout, HoldoutError};
use crate::labels::{Label, LabelClass, LabelConfig, ProbeFactory, label_rows};
use crate::report::{manifest_hash, sha256_hex};
use crate::splits::{Role, walk_forward};
use crate::{Progress, ReplayFeed, ReplayOptions, SimConfig, SimError};

const WEI_PER_BNB: f64 = 1e18;
const MANIFEST_KEY: &str = "cryptobot.feature_manifest_sha256";

/// One decision point: a pair at a configured age, with its features at that instant.
#[derive(Debug, Clone, PartialEq)]
pub struct FeatureRow {
    pub pair: String,
    pub age_index: usize,
    /// The tick the point was reached on.
    pub decision_ms: i64,
    /// Newest instant any input of the row became known (the context's clock).
    pub input_ms: i64,
    pub values: Vec<Option<f64>>,
}

#[derive(Debug)]
pub enum DatasetError {
    Holdout(HoldoutError),
    Config(String),
    Sim(SimError),
    Io(String),
    /// An exported column holds a value that became known after the row's decision time.
    FutureColumn {
        column: String,
        row: usize,
    },
}

impl fmt::Display for DatasetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DatasetError::Holdout(e) => write!(f, "{e}"),
            DatasetError::Config(e) => write!(f, "{e}"),
            DatasetError::Sim(e) => write!(f, "replay failed: {e}"),
            DatasetError::Io(e) => write!(f, "cannot write the dataset: {e}"),
            DatasetError::FutureColumn { column, row } => write!(
                f,
                "column {column:?} row {row} is available only after its decision time"
            ),
        }
    }
}

impl std::error::Error for DatasetError {}

impl From<HoldoutError> for DatasetError {
    fn from(e: HoldoutError) -> Self {
        DatasetError::Holdout(e)
    }
}

impl From<SimError> for DatasetError {
    fn from(e: SimError) -> Self {
        DatasetError::Sim(e)
    }
}

impl From<bot_core::FeedError> for DatasetError {
    fn from(e: bot_core::FeedError) -> Self {
        DatasetError::Sim(e.into())
    }
}

macro_rules! io_error {
    ($($t:ty),*) => {$(
        impl From<$t> for DatasetError {
            fn from(e: $t) -> Self {
                DatasetError::Io(e.to_string())
            }
        }
    )*};
}
io_error!(
    std::io::Error,
    serde_json::Error,
    arrow::error::ArrowError,
    parquet::errors::ParquetError
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeatureFile {
    quote_token: String,
    decision_ages_ms: Vec<i64>,
    windows_ms: Vec<i64>,
    market_symbols: Vec<String>,
    kline_interval: String,
    kline_windows: Vec<u32>,
    snapshot_methods: Vec<String>,
}

/// Parses `config/features.toml`; unknown or missing fields are errors.
pub fn feature_set_from_toml(text: &str) -> Result<FeatureSet, String> {
    let f: FeatureFile = toml::from_str(text).map_err(|e| e.to_string())?;
    FeatureSet::new(FeatureConfig {
        quote_token: f.quote_token,
        decision_ages_ms: f.decision_ages_ms,
        windows_ms: f.windows_ms,
        market_symbols: f.market_symbols,
        kline_interval: f.kline_interval,
        kline_windows: f.kline_windows,
        snapshot_methods: f.snapshot_methods,
    })
}

/// SHA-256 (hex) of the manifest's canonical text: the manifest's content hash.
pub fn feature_manifest_sha256(m: &FeatureManifest) -> String {
    sha256_hex(m.canonical().as_bytes())
}

/// Every decision point of `[from_ms, to_ms)`, in the order the replay reached them.
pub fn collect_features(
    store: &Store,
    set: &FeatureSet,
    range: (i64, i64),
) -> Result<Vec<FeatureRow>, DatasetError> {
    features_of(store, set, range, None)
}

fn features_of(
    store: &Store,
    set: &FeatureSet,
    (from_ms, to_ms): (i64, i64),
    progress: Option<&Progress>,
) -> Result<Vec<FeatureRow>, DatasetError> {
    let mut feed = ReplayFeed::new(store, from_ms, to_ms - 1, ReplayOptions::default())?
        .with_progress(progress);
    let mut ctx = Context::new(ContextConfig::default());
    let mut clock = DecisionClock::new(set.config());
    let mut rows = Vec::new();
    while let Some(event) = feed.next() {
        let event = event?;
        ctx.apply(&event)?;
        for d in clock.due(&ctx, &event) {
            let Some(state) = ctx.pair(&d.pair) else {
                continue;
            };
            rows.push(FeatureRow {
                pair: d.pair,
                age_index: d.age_index,
                decision_ms: ctx.now_ms(),
                input_ms: ctx.cursor().available_at_ms,
                values: set.compute(&ctx, state),
            });
        }
    }
    Ok(rows)
}

/// Share of rows in which each feature is missing, in manifest order.
pub fn missing_share(rows: &[FeatureRow], features: usize) -> Vec<f64> {
    (0..features)
        .map(|i| {
            let missing = rows.iter().filter(|r| r.values[i].is_none()).count();
            if rows.is_empty() {
                0.0
            } else {
                missing as f64 / rows.len() as f64
            }
        })
        .collect()
}

/// A column added to the feature table by the caller, with the instant each value became
/// known. Anything that became known after its row's decision time is refused.
pub struct ExportColumn {
    pub name: String,
    pub values: Vec<Option<f64>>,
    pub available_at_ms: Vec<i64>,
}

fn write_parquet(
    path: &Path,
    fields: Vec<Field>,
    columns: Vec<ArrayRef>,
    metadata: Vec<KeyValue>,
) -> Result<(), DatasetError> {
    let schema = Arc::new(Schema::new(fields));
    let batch = RecordBatch::try_new(Arc::clone(&schema), columns)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let props = WriterProperties::builder()
        .set_key_value_metadata(Some(metadata))
        .build();
    let mut writer = ArrowWriter::try_new(File::create(path)?, schema, Some(props))?;
    writer.write(&batch)?;
    writer.close()?;
    Ok(())
}

fn ids(rows: usize) -> ArrayRef {
    Arc::new(Int64Array::from_iter_values(0..rows as i64))
}

/// Writes `rows` with the manifest hash in the file metadata. Columns: `row_id`, `pair`,
/// `age_index`, `decision_ms`, one nullable `Float64` per feature, then `extra`.
pub fn write_features(
    path: &Path,
    set: &FeatureSet,
    rows: &[FeatureRow],
    extra: &[ExportColumn],
) -> Result<(), DatasetError> {
    for (i, r) in rows.iter().enumerate() {
        if r.input_ms > r.decision_ms {
            return Err(DatasetError::FutureColumn {
                column: "features".into(),
                row: i,
            });
        }
    }
    for c in extra {
        let shape_ok = c.values.len() == rows.len() && c.available_at_ms.len() == rows.len();
        let late = c
            .available_at_ms
            .iter()
            .zip(rows)
            .position(|(at, r)| *at > r.decision_ms);
        if let (true, Some(row)) = (shape_ok, late) {
            return Err(DatasetError::FutureColumn {
                column: c.name.clone(),
                row,
            });
        }
        if !shape_ok {
            return Err(DatasetError::Config(format!(
                "column {:?} does not have one value per row",
                c.name
            )));
        }
    }
    let mut fields = vec![
        Field::new("row_id", DataType::Int64, false),
        Field::new("pair", DataType::Utf8, false),
        Field::new("age_index", DataType::Int32, false),
        Field::new("decision_ms", DataType::Int64, false),
    ];
    let mut columns: Vec<ArrayRef> = vec![
        ids(rows.len()),
        Arc::new(StringArray::from_iter_values(
            rows.iter().map(|r| r.pair.as_str()),
        )),
        Arc::new(Int32Array::from_iter_values(
            rows.iter().map(|r| r.age_index as i32),
        )),
        Arc::new(Int64Array::from_iter_values(
            rows.iter().map(|r| r.decision_ms),
        )),
    ];
    for (i, name) in set.manifest().names().enumerate() {
        fields.push(Field::new(name, DataType::Float64, true));
        columns.push(Arc::new(Float64Array::from_iter(
            rows.iter().map(|r| r.values[i]),
        )));
    }
    for c in extra {
        fields.push(Field::new(&c.name, DataType::Float64, true));
        columns.push(Arc::new(Float64Array::from_iter(c.values.iter().copied())));
    }
    let metadata = vec![
        KeyValue::new(MANIFEST_KEY.into(), feature_manifest_sha256(set.manifest())),
        KeyValue::new(
            "cryptobot.feature_manifest".into(),
            set.manifest().canonical(),
        ),
    ];
    write_parquet(path, fields, columns, metadata)
}

/// Latest snapshot text delivered at or before each row's decision clock; snapshots
/// delivered later are ignored and absent snapshots stay `None`.
fn text_for_rows(
    store: &Store,
    rows: &[FeatureRow],
    from_ms: i64,
) -> Result<Vec<Option<(String, String)>>, DatasetError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let max_decision = rows.iter().map(|r| r.decision_ms).max().unwrap_or(i64::MIN);
    let mut snapshots = store
        .scan_range::<TokenSnapshot>(
            Cursor::end_of(from_ms.saturating_sub(1)),
            Cursor::end_of(max_decision),
        )
        .map_err(|e| DatasetError::Io(e.to_string()))?;
    snapshots.sort_by_key(TokenSnapshot::cursor);
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by_key(|&i| (rows[i].decision_ms, i));
    let mut latest: HashMap<String, (String, String)> = HashMap::new();
    let mut out: Vec<Option<(String, String)>> = vec![None; rows.len()];
    let mut next = 0;
    for idx in order {
        let decision = rows[idx].decision_ms;
        while next < snapshots.len() && snapshots[next].available_at_ms <= decision {
            let s = &snapshots[next];
            latest.insert(s.pair.clone(), (s.name.clone(), s.symbol.clone()));
            next += 1;
        }
        if let Some(text) = latest.get(&rows[idx].pair) {
            out[idx] = Some(text.clone());
        }
    }
    Ok(out)
}

fn write_text(
    path: &Path,
    texts: &[Option<(String, String)>],
    dataset_id: &str,
) -> Result<(), DatasetError> {
    let names: Vec<Option<&str>> = texts
        .iter()
        .map(|t| t.as_ref().map(|(name, _)| name.as_str()))
        .collect();
    let symbols: Vec<Option<&str>> = texts
        .iter()
        .map(|t| t.as_ref().map(|(_, symbol)| symbol.as_str()))
        .collect();
    write_parquet(
        path,
        vec![
            Field::new("row_id", DataType::Int64, false),
            Field::new("token_name", DataType::Utf8, true),
            Field::new("token_symbol", DataType::Utf8, true),
        ],
        vec![
            ids(texts.len()),
            Arc::new(StringArray::from(names)),
            Arc::new(StringArray::from(symbols)),
        ],
        vec![KeyValue::new(
            "cryptobot.dataset_id".into(),
            dataset_id.to_owned(),
        )],
    )
}

fn guard_holdout(
    holdout_toml: &str,
    range: (i64, i64),
    unlock: bool,
    now_ms: i64,
    runs_dir: &Path,
    hashes: &[(&str, &str)],
) -> Result<(), DatasetError> {
    Holdout::from_toml(holdout_toml)?.guard(
        range,
        unlock,
        now_ms,
        &runs_dir.join("holdout-access.log"),
        hashes,
    )?;
    Ok(())
}

pub struct ExportRequest<'a> {
    pub store: &'a Store,
    pub features_toml: &'a str,
    pub holdout_toml: &'a str,
    pub from_ms: i64,
    pub to_ms: i64,
    pub unlock_holdout: bool,
    pub out: &'a Path,
    /// Where `holdout-access.log` goes.
    pub runs_dir: &'a Path,
    /// Wall clock, for the holdout log only.
    pub now_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct ExportSummary {
    pub path: PathBuf,
    pub rows: usize,
    pub feature_manifest_sha256: String,
    pub missing_share: BTreeMap<String, f64>,
}

fn missing_by_name(set: &FeatureSet, rows: &[FeatureRow]) -> BTreeMap<String, f64> {
    let share = missing_share(rows, set.manifest().specs.len());
    set.manifest()
        .names()
        .map(str::to_owned)
        .zip(share)
        .collect()
}

/// `cryptobot features export`: the decision points of the range as one Parquet file.
pub fn export_features(req: &ExportRequest) -> Result<ExportSummary, DatasetError> {
    if req.from_ms >= req.to_ms {
        return Err(DatasetError::Config("--from must be before --to".into()));
    }
    let set = feature_set_from_toml(req.features_toml).map_err(DatasetError::Config)?;
    let manifest_sha = feature_manifest_sha256(set.manifest());
    guard_holdout(
        req.holdout_toml,
        (req.from_ms, req.to_ms),
        req.unlock_holdout,
        req.now_ms,
        req.runs_dir,
        &[
            ("feature_manifest", &manifest_sha),
            ("holdout_config", &sha256_hex(req.holdout_toml.as_bytes())),
        ],
    )?;
    let rows = collect_features(req.store, &set, (req.from_ms, req.to_ms))?;
    write_features(req.out, &set, &rows, &[])?;
    Ok(ExportSummary {
        path: req.out.to_path_buf(),
        rows: rows.len(),
        feature_manifest_sha256: manifest_sha,
        missing_share: missing_by_name(&set, &rows),
    })
}

pub struct BuildRequest<'a> {
    pub store: &'a Store,
    pub features_toml: &'a str,
    pub labels_toml: &'a str,
    pub sim_toml: &'a str,
    pub holdout_toml: &'a str,
    pub probe: &'a ProbeFactory<'a>,
    pub from_ms: i64,
    pub to_ms: i64,
    pub unlock_holdout: bool,
    /// The dataset goes to `<out_dir>/<dataset id>/`.
    pub out_dir: &'a Path,
    pub runs_dir: &'a Path,
    pub now_ms: i64,
    pub progress: Option<&'a Progress>,
}

#[derive(Debug, Serialize)]
pub struct FoldSummary {
    pub fold: usize,
    pub train_until_ms: i64,
    pub valid_from_ms: i64,
    pub valid_to_ms: i64,
    pub train: BTreeMap<String, u64>,
    pub valid: BTreeMap<String, u64>,
}

#[derive(Debug, Serialize)]
pub struct BuildSummary {
    pub dataset_id: String,
    pub dir: PathBuf,
    pub from_ms: i64,
    pub to_ms: i64,
    pub rows: usize,
    pub classes: BTreeMap<String, u64>,
    pub horizon_ms: i64,
    pub embargo_ms: i64,
    pub folds: Vec<FoldSummary>,
    pub missing_share: BTreeMap<String, f64>,
    pub feature_manifest_sha256: String,
    pub data_manifest_sha256: String,
    pub data_manifest_segments: usize,
    pub probe_config_hash: String,
}

fn class_counts<'a>(classes: impl Iterator<Item = &'a LabelClass>) -> BTreeMap<String, u64> {
    let mut counts: BTreeMap<String, u64> = LabelClass::ALL
        .iter()
        .map(|c| (c.as_str().to_owned(), 0))
        .collect();
    for c in classes {
        *counts.entry(c.as_str().to_owned()).or_default() += 1;
    }
    counts
}

/// `cryptobot dataset build`: features, labels, fold assignments and a summary.
///
/// The dataset id is the SHA-256 of the data manifest of the range, the feature manifest,
/// the label configuration (labels, sim, exits and sizing through the probe's hash) and
/// the range itself. `unknown` rows are counted but belong to no fold.
pub fn build_dataset(req: &BuildRequest) -> Result<BuildSummary, DatasetError> {
    if req.from_ms >= req.to_ms {
        return Err(DatasetError::Config("--from must be before --to".into()));
    }
    let set = feature_set_from_toml(req.features_toml).map_err(DatasetError::Config)?;
    let label_cfg = LabelConfig::from_toml(req.labels_toml).map_err(DatasetError::Config)?;
    let sim = SimConfig::from_toml(req.sim_toml).map_err(DatasetError::Config)?;
    let probe0 = (req.probe)(0, 0).map_err(DatasetError::Config)?;
    let (feature_sha, labels_sha, sim_sha) = (
        feature_manifest_sha256(set.manifest()),
        sha256_hex(req.labels_toml.as_bytes()),
        sha256_hex(req.sim_toml.as_bytes()),
    );
    guard_holdout(
        req.holdout_toml,
        (req.from_ms, req.to_ms),
        req.unlock_holdout,
        req.now_ms,
        req.runs_dir,
        &[
            ("feature_manifest", &feature_sha),
            ("labels_config", &labels_sha),
            ("sim_config", &sim_sha),
            ("probe_config", &probe0.config_hash),
            ("holdout_config", &sha256_hex(req.holdout_toml.as_bytes())),
        ],
    )?;
    let (data_sha, segments) = manifest_hash(req.store, req.from_ms, req.to_ms)
        .map_err(|e| DatasetError::Io(e.to_string()))?;
    let id = sha256_hex(
        format!(
            "{data_sha}|{feature_sha}|{labels_sha}|{sim_sha}|{}|{}|{}",
            probe0.config_hash, req.from_ms, req.to_ms
        )
        .as_bytes(),
    );

    let range = (req.from_ms, req.to_ms);
    if let Some(p) = req.progress {
        // One pass for the features, then one per decision age for its labels.
        p.plan(&vec![range; 1 + set.config().decision_ages_ms.len()]);
    }
    let rows = features_of(req.store, &set, range, req.progress)?;
    let labels: Vec<Label> =
        label_rows(req, &rows, &set.config().decision_ages_ms, &sim, &label_cfg)?;
    let horizon_ms = probe0.max_hold_ms + label_cfg.settle_grace_ms;
    let embargo_ms = horizon_ms + label_cfg.embargo_extra_ms;
    let labelled: Vec<i64> = rows
        .iter()
        .zip(&labels)
        .filter(|(_, l)| l.class != LabelClass::Unknown)
        .map(|(r, _)| r.decision_ms)
        .collect();
    let windows = walk_forward(&labelled, label_cfg.folds, horizon_ms, embargo_ms)
        .map_err(DatasetError::Config)?;

    let mut assignments: Vec<(usize, usize, Role)> = Vec::new();
    let mut folds = Vec::new();
    for w in &windows {
        let mut members: [Vec<&LabelClass>; 2] = [Vec::new(), Vec::new()];
        for (i, (row, label)) in rows.iter().zip(&labels).enumerate() {
            if label.class == LabelClass::Unknown {
                continue;
            }
            if let Some(role) = w.role(row.decision_ms) {
                assignments.push((i, w.index, role));
                members[usize::from(role == Role::Valid)].push(&label.class);
            }
        }
        folds.push(FoldSummary {
            fold: w.index,
            train_until_ms: w.train_until_ms,
            valid_from_ms: w.valid_from_ms,
            valid_to_ms: w.valid_to_ms,
            train: class_counts(members[0].iter().copied()),
            valid: class_counts(members[1].iter().copied()),
        });
    }

    let dir = req.out_dir.join(&id);
    write_features(&dir.join("features.parquet"), &set, &rows, &[])?;
    let texts = text_for_rows(req.store, &rows, req.from_ms)?;
    write_text(&dir.join("text.parquet"), &texts, &id)?;
    write_parquet(
        &dir.join("labels.parquet"),
        vec![
            Field::new("row_id", DataType::Int64, false),
            Field::new("class", DataType::Utf8, false),
            Field::new("net_bnb", DataType::Float64, false),
            Field::new("horizon_end_ms", DataType::Int64, false),
        ],
        vec![
            ids(rows.len()),
            Arc::new(StringArray::from_iter_values(
                labels.iter().map(|l| l.class.as_str()),
            )),
            Arc::new(Float64Array::from_iter_values(
                labels.iter().map(|l| l.net_wei as f64 / WEI_PER_BNB),
            )),
            Arc::new(Int64Array::from_iter_values(
                labels.iter().map(|l| l.horizon_end_ms),
            )),
        ],
        vec![KeyValue::new("cryptobot.dataset_id".into(), id.clone())],
    )?;
    write_parquet(
        &dir.join("folds.parquet"),
        vec![
            Field::new("row_id", DataType::Int64, false),
            Field::new("fold", DataType::Int32, false),
            Field::new("role", DataType::Utf8, false),
        ],
        vec![
            Arc::new(Int64Array::from_iter_values(
                assignments.iter().map(|a| a.0 as i64),
            )),
            Arc::new(Int32Array::from_iter_values(
                assignments.iter().map(|a| a.1 as i32),
            )),
            Arc::new(StringArray::from_iter_values(
                assignments.iter().map(|a| a.2.as_str()),
            )),
        ],
        vec![KeyValue::new("cryptobot.dataset_id".into(), id.clone())],
    )?;
    let summary = BuildSummary {
        dataset_id: id,
        dir,
        from_ms: req.from_ms,
        to_ms: req.to_ms,
        rows: rows.len(),
        classes: class_counts(labels.iter().map(|l| &l.class)),
        horizon_ms,
        embargo_ms,
        folds,
        missing_share: missing_by_name(&set, &rows),
        feature_manifest_sha256: feature_sha,
        data_manifest_sha256: data_sha,
        data_manifest_segments: segments,
        probe_config_hash: probe0.config_hash,
    };
    std::fs::write(
        summary.dir.join("summary.json"),
        serde_json::to_string_pretty(&summary)?,
    )?;
    Ok(summary)
}

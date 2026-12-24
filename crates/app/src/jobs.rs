//! Long jobs as transient systemd user services: they keep running when the window closes,
//! write `job.json`, `job.log` and `progress.json` in `<data-dir>/jobs/<name>/`, and can be
//! cancelled as a whole. Only typed commands are started; nothing here uses a shell.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use eframe::egui::{self, Align, Button, Id, Layout, Modal, RichText, ScrollArea, Ui};
use serde::{Deserialize, Serialize};

use crate::health::{self, Service, Snapshot, State};
use crate::system::{self, SYSTEMCTL, System};
use crate::wallet;
use crate::{AMBER, EDGE, TEXT, card_frame, muted, state_icon};

/// The only program used to start a job, by full path: nothing on `PATH` stands in.
pub const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
pub const JOB_UNIT_PREFIX: &str = "cryptobot-job-";
pub const JOBS_DIR: &str = "jobs";
pub const JOB_FILE: &str = "job.json";
pub const LOG_FILE: &str = "job.log";
pub const PROGRESS_FILE: &str = "progress.json";
pub const GB: u64 = 1 << 30;
/// A heavy job needs this much free space before it starts.
pub const MIN_FREE_BYTES: u64 = 40 * GB;
/// Low priority and a ceiling on memory, as the deployed user units do.
pub const NICE: u32 = 10;
pub const MEMORY_MAX: &str = "2G";
/// `systemd-run` answers once the transient unit was created.
pub const START_LIMIT: Duration = Duration::from_secs(30);
/// A job is stopped through its cgroup, with the unit's own stop timeout.
pub const STOP_LIMIT: Duration = Duration::from_secs(60);
const NAME_MAX: usize = 48;
const META_CAP: u64 = 64 * 1024;
const LOG_TAIL_BYTES: u64 = 64 * 1024;
const LOG_LINES: usize = 80;
const LINE_CAP: usize = 2000;

/// Where the window runs its jobs: the data folder, the repository it was built from and
/// the `cryptobot` binary beside the app.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub data: PathBuf,
    pub repo: PathBuf,
    pub binary: PathBuf,
}

impl Config {
    pub fn new(data: PathBuf, repo: PathBuf, binary: PathBuf) -> Self {
        Self { data, repo, binary }
    }

    /// The binary installed beside `cryptobot-app`; the target folder when run with cargo.
    pub fn beside_app(data: PathBuf, repo: PathBuf) -> Self {
        let binary = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("cryptobot")))
            .unwrap_or_else(|| repo.join("target/release/cryptobot"));
        Self::new(data, repo, binary)
    }
}

/// The strategies `cryptobot replay` knows. Kept as an enum so a job carries a typed value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    NoTrade,
    BuyEveryNewPair,
    FilteredNewPair,
    ModelSignal,
    KlineMomentum,
}

impl Strategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoTrade => "no_trade",
            Self::BuyEveryNewPair => "buy_every_new_pair",
            Self::FilteredNewPair => "filtered_new_pair",
            Self::ModelSignal => "model_signal",
            Self::KlineMomentum => "kline_momentum",
        }
    }
}

/// A UTC date as the replay command takes it, `YYYY-MM-DD`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Day(String);

impl Day {
    pub fn parse(text: &str) -> Result<Self, String> {
        NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .map_err(|_| format!("data inválida: {text:?} (use AAAA-MM-DD)"))?;
        Ok(Self(text.to_owned()))
    }

    pub fn from_ms(ms: i64) -> Result<Self, String> {
        let at = DateTime::<Utc>::from_timestamp_millis(ms)
            .ok_or_else(|| format!("instante inválido: {ms}"))?;
        Ok(Self(at.format("%Y-%m-%d").to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Day {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<Day> for String {
    fn from(day: Day) -> String {
        day.0
    }
}

impl std::fmt::Display for Day {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A replay of a span, with every argument typed before it becomes one list entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayJob {
    pub strategy: Strategy,
    pub from: Day,
    pub to: Day,
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub runs_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_dir: Option<PathBuf>,
    #[serde(default)]
    pub no_risk: bool,
}

impl ReplayJob {
    pub fn validate(&self) -> Result<(), String> {
        if self.from.as_str() >= self.to.as_str() {
            return Err("A data inicial precisa ser anterior à data final.".to_owned());
        }
        if self.strategy == Strategy::ModelSignal
            && self
                .model_dir
                .as_ref()
                .is_none_or(|dir| dir.as_os_str().is_empty())
        {
            return Err("A estratégia sinal do modelo precisa da pasta do modelo.".to_owned());
        }
        for (name, path) in [
            ("dados", &self.data_dir),
            ("configuração", &self.config_dir),
            ("resultados", &self.runs_dir),
        ] {
            if path.as_os_str().is_empty() {
                return Err(format!("A pasta de {name} não foi informada."));
            }
        }
        Ok(())
    }

    /// One entry per argument, never a joined command line.
    pub fn arguments(&self) -> Vec<OsString> {
        let mut args = vec![
            OsString::from("--strategy"),
            OsString::from(self.strategy.as_str()),
            OsString::from("--from"),
            OsString::from(self.from.as_str()),
            OsString::from("--to"),
            OsString::from(self.to.as_str()),
            OsString::from("--data-dir"),
            self.data_dir.as_os_str().to_os_string(),
            OsString::from("--config-dir"),
            self.config_dir.as_os_str().to_os_string(),
            OsString::from("--runs-dir"),
            self.runs_dir.as_os_str().to_os_string(),
        ];
        if let Some(latency) = self.latency {
            args.push(OsString::from("--latency"));
            args.push(OsString::from(latency.to_string()));
        }
        if let Some(model_dir) = &self.model_dir {
            args.push(OsString::from("--model-dir"));
            args.push(model_dir.as_os_str().to_os_string());
        }
        if self.no_risk {
            args.push(OsString::from("--diagnostic-no-risk"));
        }
        args.push(OsString::from("--progress"));
        args
    }

    /// The closed UTC day before `now_ms`, with the baseline new-coins strategy.
    pub fn last_day(data: &Path, repo: &Path, now_ms: i64) -> Result<Self, String> {
        const DAY_MS: i64 = 86_400_000;
        let today = now_ms - now_ms.rem_euclid(DAY_MS);
        let from_ms = today
            .checked_sub(DAY_MS)
            .ok_or_else(|| "relógio fora do intervalo".to_owned())?;
        let job = Self {
            strategy: Strategy::FilteredNewPair,
            from: Day::from_ms(from_ms)?,
            to: Day::from_ms(today)?,
            data_dir: data.to_path_buf(),
            config_dir: repo.join("config"),
            runs_dir: data.join("runs"),
            latency: None,
            model_dir: None,
            no_risk: false,
        };
        job.validate()?;
        Ok(job)
    }
}

/// The command a job runs. Only typed variants are accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobCommand {
    Replay(ReplayJob),
}

impl JobCommand {
    pub fn slug(&self) -> &'static str {
        match self {
            Self::Replay(_) => "replay",
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Replay(job) => job.validate(),
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Replay(job) => format!(
                "Replay de {} a {} ({})",
                job.from,
                job.to,
                job.strategy.as_str()
            ),
        }
    }

    /// The subcommand and its argument entries, after the binary.
    pub fn arguments(&self) -> Vec<OsString> {
        match self {
            Self::Replay(job) => {
                let mut args = vec![OsString::from("replay")];
                args.extend(job.arguments());
                args
            }
        }
    }
}

/// `job.json`: what started and how to find its unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobMeta {
    pub name: String,
    pub unit: String,
    pub started_ms: i64,
    pub command: JobCommand,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_ms: Option<i64>,
}

/// One machine-readable progress line of `--progress`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub step: u64,
    pub steps: u64,
    pub done: u64,
    pub total: u64,
}

impl Progress {
    pub fn parse(line: &str) -> Option<Self> {
        let progress: Self = serde_json::from_str(line).ok()?;
        let valid = progress.steps > 0
            && progress.total > 0
            && progress.step >= 1
            && progress.step <= progress.steps
            && progress.done <= progress.total;
        valid.then_some(progress)
    }

    pub fn is_final(self) -> bool {
        self.total > 0 && self.done >= self.total && self.step >= self.steps
    }

    pub fn fraction(self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }

    pub fn percent(self) -> u64 {
        self.done
            .saturating_mul(100)
            .checked_div(self.total)
            .unwrap_or(0)
            .min(100)
    }

    pub fn sentence(self) -> String {
        let percent = self.percent();
        if self.steps > 1 {
            format!(
                "{} de {} · {}% · passo {} de {}",
                self.done, self.total, percent, self.step, self.steps
            )
        } else {
            format!("{} de {} · {}%", self.done, self.total, percent)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Running,
    Finished,
    Cancelled,
    Failed(String),
    Unknown(String),
}

impl JobState {
    pub fn running(&self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn level(&self) -> State {
        match self {
            Self::Running | Self::Finished => State::Ok,
            Self::Cancelled => State::Warn,
            Self::Failed(_) => State::Problem,
            Self::Unknown(_) => State::Unknown,
        }
    }

    pub fn word(&self) -> &'static str {
        match self {
            Self::Running => "Em andamento",
            Self::Finished => "Concluído",
            Self::Cancelled => "Cancelado",
            Self::Failed(_) => "Falhou",
            Self::Unknown(_) => "Sem leitura",
        }
    }

    #[cfg(test)]
    fn reason(&self) -> Option<&str> {
        match self {
            Self::Failed(reason) | Self::Unknown(reason) => Some(reason),
            _ => None,
        }
    }
}

/// One job as the window reads it back from its folder and systemd.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub meta: JobMeta,
    pub state: JobState,
    pub progress: Option<Progress>,
    /// The last non-progress lines of the log, oldest first.
    pub log_tail: Vec<String>,
    /// Why the log could not be read, when it exists and is not a readable file.
    pub log_error: Option<String>,
}

impl Job {
    pub fn title(&self) -> String {
        self.meta.command.title()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    /// Newest first.
    pub jobs: Vec<Job>,
}

/// A fixed character set for job names and unit names: lowercase ASCII, digits and hyphen,
/// without a leading or trailing hyphen. No slash, space, dot or shell character can enter.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn unit_for(name: &str) -> String {
    format!("{JOB_UNIT_PREFIX}{name}.service")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Start { command: JobCommand, now_ms: i64 },
    Cancel { name: String, now_ms: i64 },
}

impl Action {
    pub fn doing(&self) -> String {
        match self {
            Self::Start { .. } => "Iniciando o trabalho".to_owned(),
            Self::Cancel { name, .. } => format!("Cancelando o trabalho {name}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    pub text: String,
}

/// Runs a start or a cancel and reports what happened. Blocks while systemd answers.
pub fn perform<S: System>(system: &S, config: &Config, action: Action) -> Outcome {
    match action {
        Action::Start { command, now_ms } => match start(system, config, command, now_ms) {
            Ok(job) => Outcome {
                ok: true,
                text: format!("Trabalho iniciado: {} ({}).", job.title(), job.meta.name),
            },
            Err(e) => Outcome {
                ok: false,
                text: format!("Não foi possível iniciar o trabalho: {e}"),
            },
        },
        Action::Cancel { name, now_ms } => match cancel(system, config, &name, now_ms) {
            Ok(()) => Outcome {
                ok: true,
                text: format!("Trabalho cancelado: {name}."),
            },
            Err(e) => Outcome {
                ok: false,
                text: format!("Não foi possível cancelar o trabalho: {e}"),
            },
        },
    }
}

/// Starts `command` as a transient user service, after checking disk and other heavy jobs.
pub fn start<S: System>(
    system: &S,
    config: &Config,
    command: JobCommand,
    now_ms: i64,
) -> Result<Job, String> {
    command.validate()?;
    if now_ms < 0 {
        return Err("relógio inválido para nomear o trabalho".to_owned());
    }
    let name = format!("{}-{now_ms}", command.slug());
    if !valid_name(&name) {
        return Err(format!("nome de trabalho inválido: {name}"));
    }
    let disk = system::disk(system, &config.data)
        .ok_or_else(|| "Não deu para ler o espaço livre em disco.".to_owned())?;
    if disk.free < MIN_FREE_BYTES {
        return Err(format!(
            "Pouco espaço livre em disco: {:.1} GB livres; são necessários 40 GB.",
            disk.free as f64 / GB as f64
        ));
    }
    let existing = scan(&config.data);
    if let Some(active) = running_of(system, &existing)? {
        return Err(format!(
            "Já existe um trabalho pesado em andamento: {active}."
        ));
    }
    let unit = unit_for(&name);
    let meta = JobMeta {
        name: name.clone(),
        unit,
        started_ms: now_ms,
        command,
        cancelled_ms: None,
    };
    let root = config.data.join(JOBS_DIR);
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("Não foi possível criar a pasta de trabalhos: {e}"))?;
    let folder = root.join(&name);
    std::fs::create_dir(&folder).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            "Já existe um trabalho com esse nome.".to_owned()
        } else {
            format!("Não foi possível criar a pasta do trabalho: {e}")
        }
    })?;
    let prepared = (|| -> std::io::Result<()> {
        write_job(&folder, &meta)?;
        create_file(&folder.join(LOG_FILE))?;
        write_atomic(&folder.join(PROGRESS_FILE), "null\n")
    })();
    if let Err(e) = prepared {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(format!("Não foi possível gravar o trabalho: {e}"));
    }
    let folder = std::fs::canonicalize(&folder).unwrap_or(folder);
    let log = folder.join(LOG_FILE);
    let args = run_args(config, &meta.unit, &meta.name, &log, &meta.command);
    let refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    match system.output(SYSTEMD_RUN, &refs, START_LIMIT) {
        Ok(_) => Ok(Job {
            meta,
            state: JobState::Running,
            progress: None,
            log_tail: Vec::new(),
            log_error: None,
        }),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&folder);
            Err(format!("systemd-run falhou: {e}"))
        }
    }
}

/// Stops the transient unit, which stops its whole cgroup, and marks the job cancelled.
pub fn cancel<S: System>(
    system: &S,
    config: &Config,
    name: &str,
    now_ms: i64,
) -> Result<(), String> {
    if !valid_name(name) {
        return Err(format!("nome de trabalho inválido: {name}"));
    }
    let folder = config.data.join(JOBS_DIR).join(name);
    let mut meta = read_meta(&folder).map_err(|e| format!("trabalho {name}: {e}"))?;
    if meta.name != name || meta.unit != unit_for(name) {
        return Err(format!("job.json de {name} não corresponde à pasta"));
    }
    if meta.cancelled_ms.is_some() {
        return Ok(());
    }
    let unit = unit_for(name);
    let args = [
        OsStr::new("--user"),
        OsStr::new("stop"),
        OsStr::new(unit.as_str()),
    ];
    system
        .output(SYSTEMCTL, &args, STOP_LIMIT)
        .map_err(|e| format!("o comando falhou: {e}"))?;
    if let Ok(show) = system::show(system, &[unit.as_str()])
        && system::service(Some(&show), &unit).is_some_and(|state| is_active(&state))
    {
        return Err("o comando terminou, mas o trabalho continua rodando".to_owned());
    }
    meta.cancelled_ms = Some(now_ms);
    write_job(&folder, &meta).map_err(|e| {
        format!("o trabalho parou, mas não foi possível registrar o cancelamento: {e}")
    })
}

fn run_args(
    config: &Config,
    unit: &str,
    name: &str,
    log: &Path,
    command: &JobCommand,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--user"),
        OsString::from(format!("--unit={unit}")),
        OsString::from(format!("--description=cryptobot job {name}")),
        OsString::from(format!("--property=Nice={NICE}")),
        OsString::from(format!("--property=MemoryMax={MEMORY_MAX}")),
        OsString::from("--property=KillMode=control-group"),
        OsString::from("--property=TimeoutStopSec=30"),
        OsString::from(format!(
            "--property=StandardOutput=append:{}",
            log.display()
        )),
        OsString::from(format!("--property=StandardError=append:{}", log.display())),
    ];
    if !config.repo.as_os_str().is_empty() {
        args.push(OsString::from(format!(
            "--working-directory={}",
            config.repo.display()
        )));
    }
    args.push(OsString::from("--"));
    args.push(config.binary.as_os_str().to_os_string());
    args.extend(command.arguments());
    args
}

fn is_active(service: &Service) -> bool {
    matches!(
        service.active_state.as_str(),
        "active" | "activating" | "reloading" | "deactivating"
    )
}

fn running_of<S: System>(
    system: &S,
    metas: &[(PathBuf, JobMeta)],
) -> Result<Option<String>, String> {
    if metas.is_empty() {
        return Ok(None);
    }
    let units: Vec<String> = metas.iter().map(|(_, meta)| meta.unit.clone()).collect();
    let refs: Vec<&str> = units.iter().map(String::as_str).collect();
    let show = system::show(system, &refs)
        .map_err(|e| format!("Não deu para verificar se há outro trabalho em andamento: {e}"))?;
    for (_, meta) in metas {
        if system::service(Some(&show), &meta.unit).is_some_and(|state| is_active(&state)) {
            return Ok(Some(meta.name.clone()));
        }
    }
    Ok(None)
}

/// Every job folder that holds a valid `job.json`, newest first. Reads no commands.
pub fn scan(data: &Path) -> Vec<(PathBuf, JobMeta)> {
    let root = data.join(JOBS_DIR);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let folder = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !valid_name(&name) {
            continue;
        }
        let Ok(meta) = read_meta(&folder) else {
            continue;
        };
        if meta.name != name || meta.unit != unit_for(&name) || meta.command.validate().is_err() {
            continue;
        }
        found.push((folder, meta));
    }
    found.sort_by(|a, b| {
        b.1.started_ms
            .cmp(&a.1.started_ms)
            .then_with(|| b.1.name.cmp(&a.1.name))
    });
    found
}

/// Reads every job, its progress from the log and its unit state from systemd.
pub fn read<S: System>(system: &S, data: &Path) -> Reading {
    let metas = scan(data);
    if metas.is_empty() {
        return Reading::default();
    }
    let units: Vec<String> = metas.iter().map(|(_, meta)| meta.unit.clone()).collect();
    let refs: Vec<&str> = units.iter().map(String::as_str).collect();
    let show = system::show(system, &refs).ok();
    let jobs = metas
        .into_iter()
        .map(|(folder, meta)| {
            let (progress, log_tail, log_error) = read_outputs(&folder);
            keep_progress_file(&folder, progress);
            let service = system::service(show.as_deref(), &meta.unit);
            let state = state_of(
                &meta,
                show.is_some(),
                service.as_ref(),
                progress.as_ref(),
                &log_tail,
            );
            Job {
                meta,
                state,
                progress,
                log_tail,
                log_error,
            }
        })
        .collect();
    Reading { jobs }
}

fn state_of(
    meta: &JobMeta,
    readable: bool,
    service: Option<&Service>,
    progress: Option<&Progress>,
    tail: &[String],
) -> JobState {
    if service.is_some_and(is_active) {
        return JobState::Running;
    }
    if meta.cancelled_ms.is_some() {
        return JobState::Cancelled;
    }
    let failed = service
        .filter(|state| state.load_state != "not-found")
        .is_some_and(|state| {
            state.active_state == "failed"
                || (!state.result.is_empty() && state.result != "success")
        });
    if failed {
        let result = service
            .map(|state| state.result.as_str())
            .filter(|result| !result.is_empty())
            .unwrap_or("sem resultado");
        let last = tail
            .last()
            .map(|line| format!(" Última linha: {line}"))
            .unwrap_or_default();
        return JobState::Failed(format!("O serviço falhou ({result}).{last}"));
    }
    if progress.is_some_and(|progress| progress.is_final()) {
        return JobState::Finished;
    }
    if !readable {
        return JobState::Unknown("Não deu para ler o estado do systemd.".to_owned());
    }
    match service {
        Some(state) if state.load_state == "not-found" => {
            JobState::Failed("O serviço do trabalho não existe mais.".to_owned())
        }
        None => JobState::Failed("O serviço do trabalho não existe mais.".to_owned()),
        Some(_) => {
            let last = tail
                .last()
                .map(|line| format!(" Última linha: {line}"))
                .unwrap_or_default();
            JobState::Failed(format!(
                "O processo terminou sem escrever a linha final de progresso.{last}"
            ))
        }
    }
}

fn read_outputs(folder: &Path) -> (Option<Progress>, Vec<String>, Option<String>) {
    let path = folder.join(LOG_FILE);
    match wallet::tail(&path, LOG_TAIL_BYTES) {
        Ok((text, cut)) => {
            let mut lines = text.lines();
            if cut {
                lines.next();
            }
            let mut progress = None;
            let mut tail: Vec<String> = Vec::new();
            for line in lines {
                let line = line.trim_end_matches('\r');
                if let Some(found) = Progress::parse(line) {
                    progress = Some(found);
                    continue;
                }
                if line.trim().is_empty() {
                    continue;
                }
                tail.push(cut_line(line));
            }
            if tail.len() > LOG_LINES {
                tail.drain(..tail.len() - LOG_LINES);
            }
            (progress, tail, None)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, Vec::new(), None),
        Err(e) => (None, Vec::new(), Some(e.to_string())),
    }
}

fn cut_line(line: &str) -> String {
    match line.char_indices().nth(LINE_CAP) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

fn keep_progress_file(folder: &Path, progress: Option<Progress>) {
    let content = match progress {
        Some(progress) => match serde_json::to_string(&progress) {
            Ok(mut line) => {
                line.push('\n');
                line
            }
            Err(_) => return,
        },
        None => "null\n".to_owned(),
    };
    let path = folder.join(PROGRESS_FILE);
    let same = std::fs::read_to_string(&path)
        .ok()
        .is_some_and(|held| held == content);
    if !same {
        let _ = write_atomic(&path, &content);
    }
}

fn read_meta(folder: &Path) -> std::io::Result<JobMeta> {
    let bytes = exec::read_regular(&folder.join(JOB_FILE), META_CAP)?;
    serde_json::from_slice(&bytes).map_err(std::io::Error::other)
}

fn write_job(folder: &Path, meta: &JobMeta) -> std::io::Result<()> {
    let mut text = serde_json::to_string(meta).map_err(std::io::Error::other)?;
    text.push('\n');
    write_atomic(&folder.join(JOB_FILE), &text)
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::other("arquivo sem nome"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_file_name(format!(".{name}.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&temporary)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other(format!(
            "{name} temporário não é um arquivo comum"
        )));
    }
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, path)
}

fn create_file(path: &Path) -> std::io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("não é um arquivo comum"));
    }
    Ok(())
}

#[derive(Default)]
pub struct View {
    pub config: Config,
    /// Waiting for the confirmation inside the window.
    pub confirm: Option<String>,
    /// The job action running and since when.
    pub busy: Option<(String, i64)>,
    /// How the last job action ended.
    pub outcome: Option<Outcome>,
    /// The job whose log is open.
    pub opened: Option<String>,
    /// Picked up by the window, in the order of the clicks.
    pub requests: Vec<Action>,
}

impl View {
    fn run(&mut self, action: Action, now_ms: i64) {
        self.confirm = None;
        self.outcome = None;
        self.busy = Some((action.doing(), now_ms));
        self.requests.push(action);
    }

    pub fn finish(&mut self, outcome: Outcome) {
        self.busy = None;
        self.outcome = Some(outcome);
    }
}

pub fn screen(ui: &mut Ui, snapshot: Option<&Snapshot>, view: &mut View, now_ms: i64) {
    ui.label(RichText::new("Trabalhos").size(24.0).strong().color(TEXT));
    ui.label(muted(
        "Comandos longos rodam como serviços do usuário e continuam se a janela fechar. \
         Um trabalho pesado de cada vez.",
    ));
    progress(ui, view, now_ms);
    start_panel(ui, snapshot, view, now_ms);
    ui.add_space(4.0);
    match snapshot {
        None => {
            ui.label(muted("Lendo os trabalhos…"));
        }
        Some(snapshot) if snapshot.jobs.jobs.is_empty() => {
            ui.label(muted("Nenhum trabalho ainda."));
        }
        Some(snapshot) => {
            ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
            for job in &snapshot.jobs.jobs {
                job_card(ui, job, view, now_ms);
            }
        }
    }
    confirm_modal(ui, view, now_ms);
}

fn progress(ui: &mut Ui, view: &View, now_ms: i64) {
    if let Some((doing, since)) = &view.busy {
        ui.horizontal(|ui| {
            state_icon(ui, State::Unknown);
            let waited = health::duration(now_ms.saturating_sub(*since));
            ui.label(RichText::new(format!("{doing}… há {waited}")).color(TEXT));
        });
    } else if let Some(outcome) = &view.outcome {
        ui.horizontal(|ui| {
            state_icon(
                ui,
                if outcome.ok {
                    State::Ok
                } else {
                    State::Problem
                },
            );
            ui.add(egui::Label::new(RichText::new(&outcome.text).color(TEXT).size(13.0)).wrap());
        });
    }
}

fn start_panel(ui: &mut Ui, snapshot: Option<&Snapshot>, view: &mut View, now_ms: i64) {
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Novo trabalho")
                .color(TEXT)
                .strong()
                .size(15.0),
        );
        ui.add(
            egui::Label::new(muted(
                "Replay do último dia fechado (UTC, 00:00 a 00:00) com a estratégia de moedas \
                 novas filtradas, gravado em <dados>/runs. Recusa abaixo de 40 GB livres ou com \
                 outro trabalho em andamento.",
            ))
            .wrap(),
        );
        if let Some(disk) = snapshot.and_then(|snapshot| snapshot.disk) {
            ui.label(muted(format!(
                "Espaço livre em disco: {:.1} GB.",
                disk.free as f64 / GB as f64
            )));
        }
        let run = Button::new(RichText::new("Rodar replay do último dia").size(14.0));
        if ui.add_enabled(view.busy.is_none(), run).clicked() {
            match ReplayJob::last_day(&view.config.data, &view.config.repo, now_ms) {
                Ok(replay) => view.run(
                    Action::Start {
                        command: JobCommand::Replay(replay),
                        now_ms,
                    },
                    now_ms,
                ),
                Err(e) => {
                    view.outcome = Some(Outcome {
                        ok: false,
                        text: format!("Não foi possível montar o replay: {e}"),
                    });
                }
            }
        }
    });
}

fn job_card(ui: &mut Ui, job: &Job, view: &mut View, now_ms: i64) {
    let level = job.state.level();
    let edge = if level >= State::Warn {
        crate::color(level).gamma_multiply(0.6)
    } else {
        EDGE
    };
    card_frame(edge).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(job.title()).color(TEXT).strong().size(15.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(job.state.word())
                        .color(crate::color(level))
                        .strong()
                        .size(13.0),
                );
                state_icon(ui, level);
            });
        });
        ui.label(muted(format!(
            "{} · {} · iniciado em {}",
            job.meta.name,
            job.meta.unit,
            health::when(job.meta.started_ms)
        )));
        let reason = match &job.state {
            JobState::Running => format!(
                "Em andamento há {}.",
                health::duration(now_ms.saturating_sub(job.meta.started_ms))
            ),
            JobState::Finished => "Concluído.".to_owned(),
            JobState::Cancelled => match job.meta.cancelled_ms {
                Some(at_ms) => format!("Cancelado em {}.", health::when(at_ms)),
                None => "Cancelado.".to_owned(),
            },
            JobState::Failed(reason) | JobState::Unknown(reason) => reason.clone(),
        };
        ui.add(egui::Label::new(RichText::new(reason).color(TEXT).size(13.0)).wrap());
        if let Some(progress) = job.progress {
            ui.label(
                RichText::new(format!("Progresso: {}", progress.sentence()))
                    .color(TEXT)
                    .size(13.0),
            );
            ui.add(egui::ProgressBar::new(progress.fraction()).desired_width(320.0));
        }
        if let Some(error) = &job.log_error {
            ui.add(
                egui::Label::new(
                    RichText::new(format!("Não deu para ler o registro: {error}")).color(AMBER),
                )
                .wrap(),
            );
        }
        ui.horizontal(|ui| {
            let open = view.opened.as_deref() == Some(job.meta.name.as_str());
            if ui
                .button(if open {
                    "Ocultar registro"
                } else {
                    "Ver registro"
                })
                .clicked()
            {
                view.opened = if open {
                    None
                } else {
                    Some(job.meta.name.clone())
                };
            }
            if job.state.running() {
                let cancel = Button::new(RichText::new("Cancelar trabalho").size(14.0));
                if ui.add_enabled(view.busy.is_none(), cancel).clicked() {
                    view.confirm = Some(job.meta.name.clone());
                }
            }
        });
        if view.opened.as_deref() == Some(job.meta.name.as_str()) {
            if job.log_tail.is_empty() {
                ui.label(muted("Sem saída registrada."));
            } else {
                ui.label(muted("Últimas linhas do registro"));
                ScrollArea::vertical()
                    .max_height(180.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(job.log_tail.join("\n"))
                                    .color(TEXT)
                                    .size(12.0),
                            )
                            .wrap(),
                        );
                    });
            }
        }
    });
}

fn confirm_modal(ui: &mut Ui, view: &mut View, now_ms: i64) {
    let Some(name) = view.confirm.clone() else {
        return;
    };
    let frame = card_frame(EDGE).inner_margin(20);
    let modal = Modal::new(Id::unique("job-cancel")).frame(frame);
    let response = modal.show(ui.ctx(), |ui| {
        ui.set_width(460.0);
        ui.label(
            RichText::new("Cancelar o trabalho?")
                .color(TEXT)
                .strong()
                .size(18.0),
        );
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "O serviço do trabalho {name} e tudo o que ele iniciou serão parados. \
                     O registro e o progresso ficam guardados."
                ))
                .color(TEXT)
                .size(14.0),
            )
            .wrap(),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let confirm = Button::new("Confirmar");
                if ui.add_enabled(view.busy.is_none(), confirm).clicked() {
                    view.run(
                        Action::Cancel {
                            name: name.clone(),
                            now_ms,
                        },
                        now_ms,
                    );
                }
                if ui.button("Cancelar").clicked() {
                    view.confirm = None;
                }
            });
        });
    });
    if response.should_close() {
        view.confirm = None;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::cell::RefCell;

    use super::*;
    use crate::system::READ_LIMIT;

    /// A systemd that records its calls, shows the chosen units and answers `df`.
    struct Fake {
        calls: RefCell<Vec<Vec<String>>>,
        free_bytes: u64,
        show: String,
        show_after_stop: Option<String>,
        stopped: RefCell<bool>,
        fail_run: bool,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                calls: RefCell::default(),
                free_bytes: 200 * GB,
                show: String::new(),
                show_after_stop: None,
                stopped: RefCell::default(),
                fail_run: false,
            }
        }

        fn showing(mut self, show: String) -> Self {
            self.show = show;
            self
        }

        fn after_stop(mut self, show: String) -> Self {
            self.show_after_stop = Some(show);
            self
        }

        fn with_free(mut self, free_bytes: u64) -> Self {
            self.free_bytes = free_bytes;
            self
        }

        fn commands(&self) -> Vec<String> {
            self.calls
                .borrow()
                .iter()
                .map(|args| {
                    args.iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        }
    }

    impl System for Fake {
        fn output(
            &self,
            program: &str,
            args: &[&OsStr],
            limit: Duration,
        ) -> Result<String, String> {
            let line: Vec<String> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            self.calls.borrow_mut().push(
                std::iter::once(program.to_owned())
                    .chain(line.iter().cloned())
                    .collect(),
            );
            match program {
                system::DF => {
                    assert_eq!(limit, READ_LIMIT);
                    Ok(format!("Avail 1B-blocks\n{} 1000\n", self.free_bytes))
                }
                system::SYSTEMCTL => {
                    let expected = if line[1] == "stop" {
                        STOP_LIMIT
                    } else {
                        READ_LIMIT
                    };
                    assert_eq!(limit, expected, "{line:?}");
                    if line[1] == "stop" {
                        *self.stopped.borrow_mut() = true;
                        return Ok(String::new());
                    }
                    if *self.stopped.borrow() && self.show_after_stop.is_some() {
                        return Ok(self.show_after_stop.clone().unwrap_or_default());
                    }
                    Ok(self.show.clone())
                }
                SYSTEMD_RUN => {
                    assert_eq!(limit, START_LIMIT);
                    if self.fail_run {
                        return Err("Failed to start transient service".into());
                    }
                    Ok(String::new())
                }
                other => panic!("unexpected command {other}"),
            }
        }
    }

    fn config(dir: &Path) -> Config {
        Config::new(
            dir.join("data"),
            dir.join("repo"),
            dir.join("bin/cryptobot"),
        )
    }

    fn replay(dir: &Path, from: &str, to: &str) -> JobCommand {
        JobCommand::Replay(ReplayJob {
            strategy: Strategy::FilteredNewPair,
            from: Day::parse(from).unwrap(),
            to: Day::parse(to).unwrap(),
            data_dir: dir.join("data"),
            config_dir: dir.join("repo/config"),
            runs_dir: dir.join("data/runs"),
            latency: Some(2),
            model_dir: None,
            no_risk: false,
        })
    }

    fn block(unit: &str, active: &str, result: &str) -> String {
        format!(
            "Id={unit}\nLoadState=loaded\nActiveState={active}\nSubState=dead\n\
             Result={result}\nActiveEnterTimestamp=\nUnitFileState=\n"
        )
    }

    fn show_units(blocks: &[String]) -> String {
        blocks.join("\n")
    }

    #[test]
    fn a_job_runs_as_a_limited_transient_service_with_one_entry_per_argument() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::create_dir_all(dir.path().join("repo/config")).unwrap();
        let system = Fake::new();
        let config = config(dir.path());

        let job = start(
            &system,
            &config,
            replay(dir.path(), "2026-12-23", "2026-12-24"),
            1_798_025_000_000,
        )
        .unwrap();

        assert_eq!(job.state, JobState::Running);
        assert!(valid_name(&job.meta.name));
        assert_eq!(job.meta.name, "replay-1798025000000");
        assert_eq!(job.meta.unit, "cryptobot-job-replay-1798025000000.service");
        let commands = system.commands();
        let run = commands
            .iter()
            .find(|line| line.starts_with(SYSTEMD_RUN))
            .unwrap();
        // Every property and every command argument is its own list entry.
        assert!(run.contains("--unit=cryptobot-job-replay-1798025000000.service"));
        assert!(run.contains("--property=Nice=10"));
        assert!(run.contains("--property=MemoryMax=2G"));
        assert!(run.contains("--property=KillMode=control-group"));
        assert!(run.contains(&format!(
            "--property=StandardOutput=append:{}",
            dir.path().join("data/jobs/replay-1798025000000/job.log").display()
        )));
        assert!(run.contains("--"));
        assert!(run.contains(&dir.path().join("bin/cryptobot").display().to_string()));
        assert!(run.contains("replay"));
        assert!(run.contains("--strategy"));
        assert!(run.contains("filtered_new_pair"));
        assert!(run.contains("--from"));
        assert!(run.contains("2026-12-23"));
        assert!(run.contains("--to"));
        assert!(run.contains("2026-12-24"));
        assert!(run.contains("--progress"));
        assert!(run.contains("--latency"));
        assert!(run.contains("2"));
        assert!(!run.contains("sh -c"));
        assert!(!run.contains("; rm"));

        let folder = dir.path().join("data/jobs/replay-1798025000000");
        assert!(folder.join(JOB_FILE).is_file());
        assert!(folder.join(LOG_FILE).is_file());
        assert!(folder.join(PROGRESS_FILE).is_file());
        let meta: JobMeta =
            serde_json::from_slice(&std::fs::read(folder.join(JOB_FILE)).unwrap()).unwrap();
        assert_eq!(meta.command, replay(dir.path(), "2026-12-23", "2026-12-24"));
    }

    #[test]
    fn reopening_finds_running_finished_cancelled_and_failed_jobs() {
        let dir = tempfile::TempDir::new().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let progress = |step, steps, done, total| {
            format!(r#"{{"step":{step},"steps":{steps},"done":{done},"total":{total}}}"#)
        };
        let write_job = |name: &str, started_ms: i64, log: &str, cancelled: bool| {
            let folder = data.join("jobs").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(JOB_FILE), format!(
                r#"{{"name":"{name}","unit":"{}","started_ms":{started_ms},"command":{{"kind":"replay","strategy":"filtered_new_pair","from":"2026-12-23","to":"2026-12-24","data_dir":"{}","config_dir":"{}","runs_dir":"{}"}},"cancelled_ms":{}}}"#,
                unit_for(name),
                data.display(),
                dir.path().join("repo/config").display(),
                data.join("runs").display(),
                if cancelled { "7".to_owned() } else { "null".to_owned() },
            )).unwrap();
            std::fs::write(folder.join(LOG_FILE), log).unwrap();
            folder
        };
        let running = write_job(
            "replay-10",
            10,
            &format!("{}\nerr still going\n", progress(1, 1, 3, 24)),
            false,
        );
        let finished = write_job(
            "replay-20",
            20,
            &format!("{}\nrun folder: runs/x\n", progress(1, 1, 24, 24)),
            false,
        );
        let died = write_job(
            "replay-30",
            30,
            &format!("{}\nfatal: store missing\n", progress(1, 1, 5, 24)),
            false,
        );
        let cancelled = write_job(
            "replay-40",
            40,
            &format!("{}\n", progress(1, 1, 2, 24)),
            true,
        );

        let show = show_units(&[
            block(&unit_for("replay-10"), "active", "success"),
            block(&unit_for("replay-20"), "inactive", "success"),
            block(&unit_for("replay-30"), "failed", "exit-code"),
            block(&unit_for("replay-40"), "inactive", "success"),
        ]);
        let system = Fake::new().showing(show.clone());
        let reading = read(&system, &data);

        for folder in [&running, &finished, &died, &cancelled] {
            assert!(folder.join(PROGRESS_FILE).exists());
        }
        assert_eq!(reading.jobs.len(), 4);
        let by_name = |name: &str| {
            reading
                .jobs
                .iter()
                .find(|job| job.meta.name == name)
                .unwrap()
        };
        let run = by_name("replay-10");
        assert_eq!(run.state, JobState::Running);
        assert_eq!(run.progress.unwrap().done, 3);
        assert_eq!(run.log_tail, ["err still going"]);
        assert_eq!(
            std::fs::read_to_string(running.join(PROGRESS_FILE)).unwrap(),
            format!("{}\n", progress(1, 1, 3, 24))
        );

        // Reopening reads the same running job again from its folder.
        let again = read(&Fake::new().showing(show.clone()), &data);
        assert_eq!(again, reading);

        let done = by_name("replay-20");
        assert_eq!(done.state, JobState::Finished);
        assert_eq!(done.progress.unwrap().done, 24);
        assert_eq!(done.log_tail, ["run folder: runs/x"]);

        let failed = by_name("replay-30");
        assert_eq!(failed.state.level(), State::Problem);
        assert!(failed.state.word() == "Falhou");
        let reason = failed.state.reason().unwrap();
        assert!(reason.contains("exit-code") && reason.contains("fatal: store missing"));

        let cancelled = by_name("replay-40");
        assert_eq!(cancelled.state, JobState::Cancelled);
    }

    #[test]
    fn a_job_that_stops_without_the_final_line_is_failed_and_a_failed_unit_keeps_its_reason() {
        let dir = tempfile::TempDir::new().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let config = config(dir.path());
        let command = replay(dir.path(), "2026-12-23", "2026-12-24");
        let system = Fake::new();
        let job = start(&system, &config, command, 100).unwrap();
        let folder = data.join("jobs").join(&job.meta.name);
        std::fs::write(
            folder.join(LOG_FILE),
            "{\"step\":1,\"steps\":1,\"done\":4,\"total\":24}\nboom\n",
        )
        .unwrap();
        let show = show_units(&[block(&job.meta.unit, "inactive", "success")]);
        let reading = read(&Fake::new().showing(show), &data);
        let state = &reading.jobs[0].state;
        assert_eq!(state.level(), State::Problem);
        assert!(
            state
                .reason()
                .unwrap()
                .contains("sem escrever a linha final de progresso")
        );
        assert!(state.reason().unwrap().contains("boom"));

        // A failed unit with no final progress line reports systemd's result and the log.
        let show = show_units(&[block(&job.meta.unit, "failed", "exit-code")]);
        let reading = read(&Fake::new().showing(show), &data);
        assert_eq!(reading.jobs[0].state.level(), State::Problem);
        assert!(
            reading.jobs[0]
                .state
                .reason()
                .unwrap()
                .contains("exit-code")
        );
    }

    #[test]
    fn start_refuses_low_disk_or_another_heavy_job_and_says_why() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = config(dir.path());
        std::fs::create_dir_all(&config.data).unwrap();

        let low = Fake::new().with_free(39 * GB);
        let error = start(
            &low,
            &config,
            replay(dir.path(), "2026-12-23", "2026-12-24"),
            1,
        )
        .unwrap_err();
        assert!(error.contains("40 GB"), "{error}");
        assert!(error.contains("Pouco espaço"), "{error}");
        assert!(
            low.commands()
                .iter()
                .all(|line| !line.starts_with(SYSTEMD_RUN))
        );
        assert!(!config.data.join("jobs/replay-1").exists());

        let first = start(
            &Fake::new(),
            &config,
            replay(dir.path(), "2026-12-23", "2026-12-24"),
            5,
        )
        .unwrap();
        let show = show_units(&[block(&first.meta.unit, "active", "success")]);
        let busy = Fake::new().showing(show);
        let error = start(
            &busy,
            &config,
            replay(dir.path(), "2026-12-23", "2026-12-24"),
            6,
        )
        .unwrap_err();
        assert!(
            error.contains("Já existe um trabalho pesado em andamento"),
            "{error}"
        );
        assert!(error.contains(&first.meta.name), "{error}");
        assert!(
            busy.commands()
                .iter()
                .all(|line| !line.starts_with(SYSTEMD_RUN))
        );
        assert!(!config.data.join("jobs/replay-6").exists());
    }

    #[test]
    fn cancel_stops_the_unit_as_a_whole_and_marks_the_job_cancelled() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = config(dir.path());
        std::fs::create_dir_all(&config.data).unwrap();
        let job = start(
            &Fake::new(),
            &config,
            replay(dir.path(), "2026-12-23", "2026-12-24"),
            10,
        )
        .unwrap();
        let show = show_units(&[block(&job.meta.unit, "active", "success")]);
        let system = Fake::new().showing(show).after_stop(show_units(&[block(
            &job.meta.unit,
            "inactive",
            "success",
        )]));

        assert!(cancel(&system, &config, "../bad", 11).is_err());
        cancel(&system, &config, &job.meta.name, 12).unwrap();

        let stop = format!("{SYSTEMCTL} --user stop {}", job.meta.unit);
        assert!(
            system.commands().iter().any(|line| line == &stop),
            "{:?}",
            system.commands()
        );
        let meta = read_meta(&config.data.join("jobs").join(&job.meta.name)).unwrap();
        assert_eq!(meta.cancelled_ms, Some(12));
        let reading = read(
            &Fake::new().showing(show_units(&[block(&job.meta.unit, "inactive", "success")])),
            &config.data,
        );
        assert_eq!(reading.jobs[0].state, JobState::Cancelled);
    }

    #[test]
    fn typed_arguments_refuse_bad_names_dates_and_missing_model_folder() {
        assert!(valid_name("replay-1798025000000"));
        for bad in [
            "", "Replay-1", "a/b", "a b", ".hidden", "-lead", "end-", "a.b",
        ] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        for bad in ["2026-13-01", "23/12/2026", "2026-12-23T00:00:00Z", ""] {
            assert!(Day::parse(bad).is_err(), "{bad:?}");
        }
        let dir = Path::new("/tmp/example");
        let mut job = ReplayJob {
            strategy: Strategy::ModelSignal,
            from: Day::parse("2026-12-24").unwrap(),
            to: Day::parse("2026-12-23").unwrap(),
            data_dir: dir.join("data"),
            config_dir: dir.join("config"),
            runs_dir: dir.join("runs"),
            latency: None,
            model_dir: None,
            no_risk: false,
        };
        assert!(job.validate().is_err());
        job.from = Day::parse("2026-12-22").unwrap();
        job.to = Day::parse("2026-12-23").unwrap();
        assert!(job.validate().is_err());
        job.model_dir = Some(dir.join("model"));
        assert!(job.validate().is_ok());
        let args = job.arguments();
        assert!(args.contains(&OsString::from("--model-dir")));
        assert!(args.contains(&dir.join("model").as_os_str().to_os_string()));
    }

    #[test]
    fn progress_lines_parse_bounded_and_final_only_at_the_end() {
        assert_eq!(Progress::parse("not json"), None);
        assert_eq!(
            Progress::parse(r#"{"step":0,"steps":1,"done":0,"total":10}"#),
            None
        );
        assert_eq!(
            Progress::parse(r#"{"step":1,"steps":1,"done":11,"total":10}"#),
            None
        );
        let line = Progress::parse(r#"{"step":2,"steps":2,"done":20,"total":20}"#).unwrap();
        assert_eq!(line.percent(), 100);
        assert!(line.is_final());
        assert!(
            !Progress::parse(r#"{"step":1,"steps":2,"done":19,"total":20}"#)
                .unwrap()
                .is_final()
        );
    }
}

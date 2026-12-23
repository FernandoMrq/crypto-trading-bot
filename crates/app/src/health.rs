//! Health rules: what was read (`Snapshot`) plus the time now gives the cards on screen.
//! Pure functions; the only environment they use is the local time zone, to show times.

use std::sync::Arc;

use chrono::{DateTime, Local};
use exec::PaperStatus;

use crate::audit::Ledger;
use crate::live_gate::Requirement;

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const GB: u64 = 1 << 30;
const WEI_PER_BNB: u128 = 1_000_000_000_000_000_000;

/// A time this far ahead of the clock means the clock (or the writer's) is wrong.
const CLOCK_SLACK_MS: i64 = 30 * SECOND;
/// Newest chain event is normally 4 to 10 s old.
const EVENT_OK_MS: i64 = 30 * SECOND;
const EVENT_WARN_MS: i64 = 2 * MINUTE;
/// Newest 1m candle is normally under 90 s old: one bar plus the fetch.
const CANDLE_OK_MS: i64 = 2 * MINUTE;
const CANDLE_WARN_MS: i64 = 5 * MINUTE;
/// A token snapshot arrives every second or so, but depends on new pairs showing up.
const SNAPSHOT_OK_MS: i64 = 30 * SECOND;
const SNAPSHOT_WARN_MS: i64 = 3 * MINUTE;
/// The paper run waits 90 s on purpose, so its newest row is normally about 95 s old.
const ROW_OK_MS: i64 = 150 * SECOND;
const ROW_WARN_MS: i64 = 5 * MINUTE;
/// `status.json` is rewritten every few seconds while the run receives events.
const STATUS_STALE_MS: i64 = 2 * MINUTE;
/// The data folder is about 64 GB and grows every day.
const DISK_OK: u64 = 50 * GB;
const DISK_WARN: u64 = 10 * GB;
/// Older alerts are history, listed but not flagged.
const ALERT_RECENT_MS: i64 = HOUR;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Ok,
    Unknown,
    Warn,
    Problem,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Ok => "ok",
            State::Unknown => "sem dados",
            State::Warn => "atenção",
            State::Problem => "problema",
        }
    }
}

/// What `systemctl --user show` said about one unit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Service {
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    pub result: String,
    pub restarts: u32,
    pub since_ms: Option<i64>,
    /// `enabled` starts with the machine.
    pub unit_file_state: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Disk {
    pub free: u64,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlertLine {
    pub at_ms: i64,
    pub kind: String,
    pub text: String,
    /// How many times in a row the same alert was written.
    pub count: u32,
}

/// One reading of the machine. `None` is "could not be read".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub read_ms: i64,
    pub collector: Option<Service>,
    pub paper: Option<Service>,
    pub newest_event_ms: Option<i64>,
    pub newest_candle_ms: Option<i64>,
    pub newest_snapshot_ms: Option<i64>,
    pub disk: Option<Disk>,
    pub run: Option<PaperStatus>,
    pub buys_paused: bool,
    /// Oldest first.
    pub alerts: Option<Vec<AlertLine>>,
    /// The current run's audit log.
    pub ledger: Option<Arc<Ledger>>,
    /// Since when the log's total of the day has differed from `status.json`.
    pub total_differs_since: Option<i64>,
    /// Why real money is off.
    pub gate: Vec<Requirement>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: &'static str,
    pub value: String,
    pub state: State,
    pub reason: String,
}

fn check(
    name: &'static str,
    state: State,
    value: impl Into<String>,
    reason: impl Into<String>,
) -> Check {
    Check {
        name,
        value: value.into(),
        state,
        reason: reason.into(),
    }
}

/// The cards, in the order shown: services and run, data, machine and model, alerts.
pub fn checks(s: &Snapshot, now_ms: i64) -> [Check; 9] {
    [
        service("Coletor de dados", s.collector.as_ref()),
        service("Serviço do robô", s.paper.as_ref()),
        run(s, now_ms),
        age(
            "Evento mais novo na rede",
            s.newest_event_ms,
            now_ms,
            (EVENT_OK_MS, EVENT_WARN_MS),
            "4 a 10 s",
        ),
        age(
            "Vela de 1 min mais nova",
            s.newest_candle_ms,
            now_ms,
            (CANDLE_OK_MS, CANDLE_WARN_MS),
            "menos de 90 s",
        ),
        age(
            "Foto de token mais nova",
            s.newest_snapshot_ms,
            now_ms,
            (SNAPSHOT_OK_MS, SNAPSHOT_WARN_MS),
            "cerca de 1 por segundo",
        ),
        disk(s.disk),
        model(s.run.as_ref()),
        alerts(s, now_ms),
    ]
}

pub fn service(name: &'static str, service: Option<&Service>) -> Check {
    let Some(s) = service else {
        return check(
            name,
            State::Unknown,
            "–",
            "Não foi possível consultar o systemd.",
        );
    };
    if s.load_state == "not-found" {
        return check(
            name,
            State::Problem,
            "não instalado",
            "O serviço não está instalado nesta máquina.",
        );
    }
    match s.active_state.as_str() {
        "active" | "reloading" => {
            let since = s
                .since_ms
                .map_or_else(String::new, |ms| format!(" desde {}", when(ms)));
            if s.restarts > 0 {
                let times = plural(s.restarts, "vez", "vezes");
                let reason = format!("Reiniciou sozinho {times}; no ar{since}.");
                check(name, State::Warn, "rodando", reason)
            } else {
                check(name, State::Ok, "rodando", format!("No ar{since}."))
            }
        }
        "activating" if s.sub_state == "auto-restart" => check(
            name,
            State::Problem,
            "reiniciando",
            format!("Caiu ({}) e o systemd vai tentar de novo.", s.result),
        ),
        "activating" => check(
            name,
            State::Warn,
            "iniciando",
            "Ainda subindo; pode estar esperando o relógio sincronizar.",
        ),
        "deactivating" => check(name, State::Warn, "parando", "O serviço está sendo parado."),
        "failed" => check(
            name,
            State::Problem,
            "falhou",
            format!("O serviço falhou ({}).", s.result),
        ),
        _ => check(
            name,
            State::Problem,
            "parado",
            "O serviço não está rodando.",
        ),
    }
}

fn age(
    name: &'static str,
    newest_ms: Option<i64>,
    now_ms: i64,
    (ok, warn): (i64, i64),
    normal: &str,
) -> Check {
    let Some(newest) = newest_ms else {
        return check(name, State::Unknown, "–", "Não há dado gravado para ler.");
    };
    let old = now_ms.saturating_sub(newest);
    if old < -CLOCK_SLACK_MS {
        let reason = format!(
            "Gravado com horário no futuro ({}): confira o relógio.",
            when(newest)
        );
        return check(name, State::Problem, "no futuro", reason);
    }
    let (state, reason) = if old <= ok {
        (State::Ok, format!("Chegando em dia (normal: {normal})."))
    } else if old <= warn {
        (State::Warn, format!("Atrasado; o normal é {normal}."))
    } else {
        (
            State::Problem,
            format!("Parou de chegar; o normal é {normal}."),
        )
    };
    check(name, state, format!("há {}", duration(old)), reason)
}

/// The run's state in one word, for the card and the top bar.
pub fn run_state(s: &Snapshot, now_ms: i64) -> (State, &'static str) {
    let Some(run) = &s.run else {
        return (State::Unknown, "sem dados");
    };
    if run.state != "running" {
        return (State::Warn, "parado");
    }
    let silent = now_ms.saturating_sub(run.updated_ms);
    let service_down = s
        .paper
        .as_ref()
        .is_some_and(|p| !matches!(p.active_state.as_str(), "active" | "reloading"));
    if !(-CLOCK_SLACK_MS..=STATUS_STALE_MS).contains(&silent) || service_down {
        (State::Problem, "sem resposta")
    } else if s.buys_paused {
        (State::Warn, "compras pausadas")
    } else {
        (State::Ok, "rodando")
    }
}

fn run(s: &Snapshot, now_ms: i64) -> Check {
    const NAME: &str = "Execução atual";
    let Some(run) = &s.run else {
        return check(
            NAME,
            State::Unknown,
            "–",
            "Nenhuma execução do robô foi encontrada.",
        );
    };
    let (state, word) = run_state(s, now_ms);
    let open = plural(
        run.open_positions.len() as u32,
        "posição aberta",
        "posições abertas",
    );
    let value = format!("{word} · {open}");
    if run.state != "running" {
        let reason = format!("A execução terminou em {}.", when(run.updated_ms));
        return check(NAME, state, value, reason);
    }
    if state == State::Problem {
        let silent = now_ms.saturating_sub(run.updated_ms);
        let reason = if silent < -CLOCK_SLACK_MS {
            "O status tem horário no futuro: confira o relógio.".to_owned()
        } else if silent > STATUS_STALE_MS {
            format!("O status não é atualizado há {}.", duration(silent))
        } else {
            "O status diz rodando, mas o serviço não está no ar.".to_owned()
        };
        return check(NAME, state, value, reason);
    }
    let Some(row) = run.last_row_ms else {
        let reason = "O robô ainda não recebeu nenhum dado.";
        return check(NAME, State::Warn, value, reason);
    };
    let old = now_ms.saturating_sub(row);
    let behind = duration(old);
    let (data, mut reason) = if old <= ROW_OK_MS {
        (
            State::Ok,
            format!("Último dado há {behind} (espera 90 s de propósito)."),
        )
    } else {
        let data = if old <= ROW_WARN_MS {
            State::Warn
        } else {
            State::Problem
        };
        (
            data,
            format!("Atrasado: último dado há {behind}; o normal é 95 s."),
        )
    };
    if s.buys_paused {
        reason = format!("Botão de parada ligado: não compra. {reason}");
    }
    check(NAME, state.max(data), value, reason)
}

fn disk(disk: Option<Disk>) -> Check {
    const NAME: &str = "Espaço livre em disco";
    let Some(d) = disk else {
        return check(NAME, State::Unknown, "–", "Não foi possível medir o disco.");
    };
    let total = d.total / GB;
    let (state, reason) = if d.free >= DISK_OK {
        (State::Ok, format!("De {total} GB no disco dos dados."))
    } else if d.free >= DISK_WARN {
        (
            State::Warn,
            format!("Abaixo de 50 GB (disco de {total} GB): libere espaço."),
        )
    } else {
        (
            State::Problem,
            format!("Abaixo de 10 GB (disco de {total} GB): a coleta pode parar."),
        )
    };
    check(NAME, state, format!("{} GB", d.free / GB), reason)
}

fn model(run: Option<&PaperStatus>) -> Check {
    const NAME: &str = "Modelo em uso";
    match run {
        None => check(
            NAME,
            State::Unknown,
            "–",
            "Sem execução, não há modelo para mostrar.",
        ),
        Some(r) if r.model == "none" => check(
            NAME,
            State::Ok,
            "sem modelo",
            format!("A estratégia {} usa só regras.", r.strategy),
        ),
        Some(r) => check(
            NAME,
            State::Ok,
            r.model.clone(),
            format!("Estratégia {}, versão {}.", r.strategy, r.strategy_version),
        ),
    }
}

fn alerts(s: &Snapshot, now_ms: i64) -> Check {
    const NAME: &str = "Últimos avisos";
    let Some(alerts) = &s.alerts else {
        let reason = if s.run.is_none() {
            "Sem execução do robô, não há avisos para ler."
        } else {
            "Não foi possível ler os avisos."
        };
        return check(NAME, State::Unknown, "–", reason);
    };
    // The daily summary is information, not a warning.
    let recent: u32 = alerts
        .iter()
        .filter(|a| a.kind != "daily_summary" && now_ms.saturating_sub(a.at_ms) <= ALERT_RECENT_MS)
        .map(|a| a.count)
        .sum();
    if recent > 0 {
        let value = plural(recent, "aviso recente", "avisos recentes");
        check(NAME, State::Warn, value, "Na última hora:")
    } else if alerts.is_empty() {
        check(NAME, State::Ok, "nenhum", "Nenhum aviso registrado.")
    } else {
        check(
            NAME,
            State::Ok,
            "nenhum recente",
            "Nada na última hora. Anteriores:",
        )
    }
}

/// The alert kinds of `exec::AlertKind`, in the user's words.
pub fn alert_label(kind: &str) -> &str {
    match kind {
        "collector_stalled" => "coleta parada",
        "data_gap" => "buraco nos dados",
        "daily_loss_lock" => "limite de perda do dia atingido",
        "kill_switch" => "botão de parada alterado",
        "daily_summary" => "resumo do dia",
        other => other,
    }
}

/// The run's result of the day in BNB, with the instant that day started.
pub fn day_result(run: Option<&PaperStatus>) -> Option<(String, i64)> {
    let run = run?;
    let wei: i128 = run.today_result_wei.parse().ok()?;
    Some((bnb(wei), run.day_start_ms))
}

/// Signed wei as `+0,07081 BNB`: five decimals, truncated.
pub fn bnb(wei: i128) -> String {
    let sign = match wei.signum() {
        1 => "+",
        -1 => "-",
        _ => "",
    };
    let units = wei.unsigned_abs() / (WEI_PER_BNB / 100_000);
    format!("{sign}{},{:05} BNB", units / 100_000, units % 100_000)
}

/// Local date and time, as `22/12 17:01`.
pub fn when(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms).map_or_else(
        || "?".into(),
        |d| d.with_timezone(&Local).format("%d/%m %H:%M").to_string(),
    )
}

pub fn duration(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 2 * MINUTE {
        format!("{} s", ms / SECOND)
    } else if ms < 2 * HOUR {
        format!("{} min", ms / MINUTE)
    } else if ms < 2 * DAY {
        format!("{} h", ms / HOUR)
    } else {
        format!("{} dias", ms / DAY)
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[cfg(test)]
pub mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    pub const NOW: i64 = 1_798_025_000_000;

    fn running_service() -> Service {
        Service {
            load_state: "loaded".into(),
            active_state: "active".into(),
            sub_state: "running".into(),
            result: "success".into(),
            restarts: 0,
            since_ms: Some(NOW - DAY),
            unit_file_state: "enabled".into(),
        }
    }

    pub fn healthy() -> Snapshot {
        Snapshot {
            read_ms: NOW,
            collector: Some(running_service()),
            paper: Some(running_service()),
            newest_event_ms: Some(NOW - 6 * SECOND),
            newest_candle_ms: Some(NOW - 45 * SECOND),
            newest_snapshot_ms: Some(NOW - SECOND),
            disk: Some(Disk {
                free: 357 * GB,
                total: 915 * GB,
            }),
            run: Some(PaperStatus {
                mode: "paper".into(),
                run_id: "1-model_signal".into(),
                state: "running".into(),
                strategy: "model_signal".into(),
                strategy_version: "1".into(),
                model: "gbt-test".into(),
                started_ms: NOW - DAY,
                updated_ms: NOW - 2 * SECOND,
                event_ms: Some(NOW - 95 * SECOND),
                last_row_ms: Some(NOW - 95 * SECOND),
                open_positions: vec!["0xabc".into()],
                day_start_ms: NOW - NOW % DAY,
                today_result_wei: "64589218302234523".into(),
            }),
            buys_paused: false,
            alerts: Some(Vec::new()),
            ledger: None,
            total_differs_since: None,
            gate: Vec::new(),
        }
    }

    pub fn broken() -> Snapshot {
        let mut s = healthy();
        s.collector = Some(Service {
            load_state: "loaded".into(),
            active_state: "failed".into(),
            result: "exit-code".into(),
            ..Service::default()
        });
        s.paper = None;
        s.newest_event_ms = Some(NOW - HOUR);
        s.newest_candle_ms = None;
        s.newest_snapshot_ms = Some(NOW - MINUTE);
        s.disk = Some(Disk {
            free: GB,
            total: 915 * GB,
        });
        s.run = None;
        s.alerts = Some(vec![AlertLine {
            at_ms: NOW - MINUTE,
            kind: "data_gap".into(),
            text: "gap".into(),
            count: 3,
        }]);
        s
    }

    fn states(s: &Snapshot) -> Vec<State> {
        checks(s, NOW).iter().map(|c| c.state).collect()
    }

    #[test]
    fn absurd_times_in_files_do_not_panic() {
        for time in [i64::MIN, i64::MAX] {
            let mut s = healthy();
            let run = s.run.as_mut().unwrap();
            (run.updated_ms, run.last_row_ms, run.day_start_ms) = (time, Some(time), time);
            s.newest_event_ms = Some(time);
            s.alerts = Some(vec![AlertLine {
                at_ms: time,
                kind: "data_gap".into(),
                text: "g".into(),
                count: 1,
            }]);

            checks(&s, NOW);
            run_state(&s, NOW);
        }
    }

    #[test]
    fn healthy_readings_are_all_ok() {
        assert_eq!(states(&healthy()), [State::Ok; 9]);
    }

    #[test]
    fn each_failure_is_named() {
        use State::{Ok, Problem, Unknown, Warn};
        assert_eq!(
            states(&broken()),
            [
                Problem, Unknown, Unknown, Problem, Unknown, Warn, Problem, Unknown, Warn
            ]
        );
        assert_eq!(states(&Snapshot::default())[..8], [Unknown; 8]);
        let mut s = healthy();
        s.newest_event_ms = Some(NOW + HOUR);
        assert_eq!(states(&s)[3], Problem);
        s.newest_event_ms = Some(NOW - EVENT_OK_MS);
        assert_eq!(states(&s)[3], Ok);
        s.newest_event_ms = Some(NOW - EVENT_OK_MS - 1);
        assert_eq!(states(&s)[3], Warn);
    }

    #[test]
    fn a_run_is_judged_by_its_status_service_and_pause() {
        let mut s = healthy();
        s.buys_paused = true;
        assert_eq!(run_state(&s, NOW), (State::Warn, "compras pausadas"));
        // A pause does not hide late data.
        s.run.as_mut().unwrap().last_row_ms = Some(NOW - HOUR);
        assert_eq!(checks(&s, NOW)[2].state, State::Problem);

        let mut s = healthy();
        s.run.as_mut().unwrap().updated_ms = NOW - HOUR;
        assert_eq!(run_state(&s, NOW).0, State::Problem);

        let mut s = healthy();
        s.paper.as_mut().unwrap().active_state = "inactive".into();
        assert_eq!(run_state(&s, NOW).0, State::Problem);

        s.run.as_mut().unwrap().state = "stopped".into();
        assert_eq!(run_state(&s, NOW), (State::Warn, "parado"));
    }

    #[test]
    fn the_day_result_is_signed_bnb_with_a_comma() {
        let mut run = healthy().run.unwrap();
        assert_eq!(day_result(Some(&run)).unwrap().0, "+0,06458 BNB");
        run.today_result_wei = "-1500000000000000000".into();
        assert_eq!(day_result(Some(&run)).unwrap().0, "-1,50000 BNB");
        run.today_result_wei = "0".into();
        assert_eq!(day_result(Some(&run)).unwrap().0, "0,00000 BNB");
        run.today_result_wei = "x".into();
        assert_eq!(day_result(Some(&run)), None);
    }

    #[test]
    fn durations_use_one_unit() {
        assert_eq!(duration(6_400), "6 s");
        assert_eq!(duration(5 * MINUTE), "5 min");
        assert_eq!(duration(3 * HOUR), "3 h");
        assert_eq!(duration(3 * DAY), "3 dias");
    }
}

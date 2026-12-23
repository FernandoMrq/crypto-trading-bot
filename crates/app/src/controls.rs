//! Everything the window can change: the stop flag, the robots' `control.jsonl`, and start,
//! stop, enable and disable of units named by constants. Every service outcome is read back
//! from systemd, never assumed from the click. Real money has no control here, only the
//! reasons it is off.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, Button, Id, Layout, Modal, RichText, Role, Sense, Stroke, Ui, WidgetInfo, vec2,
};
use exec::{AlertKind, Alerter, AlertsConfig, KillSwitch};

use crate::health::{self, Snapshot, State};
use crate::live_gate::Met;
use crate::robots::{Robot, Usdt};
use crate::system::{self, COLLECTOR_UNIT, PAPER_UNIT, SERVICE_LIMIT, SYSTEMCTL, System};
use crate::{CARD, EDGE, MINT, MUTED, TEXT, card_frame, muted, state_icon};

/// Seconds a new run needs per hour of data it replays: 36 h took 377 s on 2026-12-23.
const REPLAY_S_PER_HOUR: i64 = 10;
/// Reading the store before the first event.
const LOAD_S: i64 = 30;
/// `alerts.toml` is a few lines.
const ALERTS_CONFIG_CAP: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Pause,
    Resume,
    Start,
    Stop,
    Restart,
    RestartCollector,
    /// A robot's switch: start and enable, or stop and disable.
    On(&'static Robot),
    Off(&'static Robot),
    /// Written to a candle robot's `control.jsonl`.
    PauseRobot(&'static Robot),
    ResumeRobot(&'static Robot),
    Reset(&'static Robot, Usdt),
}

impl Action {
    /// The `systemctl` verb and unit; the stop flag and the robots' files need neither.
    fn unit(self) -> Option<(&'static [&'static str], &'static str)> {
        match self {
            Action::Pause | Action::Resume => None,
            Action::PauseRobot(_) | Action::ResumeRobot(_) | Action::Reset(..) => None,
            Action::Start => Some((&["start"], PAPER_UNIT)),
            Action::Stop => Some((&["stop"], PAPER_UNIT)),
            Action::Restart => Some((&["restart"], PAPER_UNIT)),
            Action::RestartCollector => Some((&["restart"], COLLECTOR_UNIT)),
            Action::On(robot) => Some((&["enable", "--now"], robot.unit)),
            Action::Off(robot) => Some((&["disable", "--now"], robot.unit)),
        }
    }

    /// The candle robot the action is about, if it is about one.
    fn candle(self) -> Option<&'static Robot> {
        match self {
            Action::On(robot) | Action::Off(robot) => Some(robot),
            Action::PauseRobot(robot) | Action::ResumeRobot(robot) | Action::Reset(robot, _) => {
                Some(robot)
            }
            _ => None,
        }
        .filter(|robot| !robot.is_new_coins())
    }

    fn label(self) -> String {
        match self {
            Action::Pause => "Pausar compras".into(),
            Action::Resume => "Retomar compras".into(),
            Action::Start => "Iniciar robô".into(),
            Action::Stop => "Parar robô".into(),
            Action::Restart => "Reiniciar robô".into(),
            Action::RestartCollector => "Reiniciar coletor".into(),
            Action::On(robot) => format!("Ligar {}", robot.name),
            Action::Off(robot) => format!("Desligar {}", robot.name),
            Action::PauseRobot(robot) => format!("Pausar {}", robot.name),
            Action::ResumeRobot(robot) => format!("Retomar {}", robot.name),
            Action::Reset(robot, _) => format!("Zerar {}", robot.name),
        }
    }

    fn doing(self) -> String {
        match self {
            Action::Pause => "Pausando as compras".into(),
            Action::Resume => "Retomando as compras".into(),
            Action::Start => "Iniciando o robô".into(),
            Action::Stop => "Parando o robô".into(),
            Action::Restart => "Reiniciando o robô".into(),
            Action::RestartCollector => "Reiniciando o coletor".into(),
            Action::On(robot) => format!("Ligando {}", robot.name),
            Action::Off(robot) => format!("Desligando {}", robot.name),
            Action::PauseRobot(robot) => format!("Pausando {}", robot.name),
            Action::ResumeRobot(robot) => format!("Retomando {}", robot.name),
            Action::Reset(robot, _) => format!("Zerando {}", robot.name),
        }
    }

    /// Said only once systemd shows it, or once the robot's file holds it; the stop flag
    /// words its own.
    pub fn done(self) -> String {
        match self {
            Action::Pause => "Compras pausadas.".into(),
            Action::Resume => "Compras retomadas.".into(),
            Action::Start => "Robô iniciado.".into(),
            Action::Stop => "Robô parado.".into(),
            Action::Restart => "Robô reiniciado.".into(),
            Action::RestartCollector => "Coletor reiniciado.".into(),
            Action::On(robot) => format!("{}: ligado.", robot.name),
            Action::Off(robot) => format!("{}: desligado.", robot.name),
            Action::PauseRobot(robot) => format!("{}: pausa pedida ao robô.", robot.name),
            Action::ResumeRobot(robot) => format!("{}: retomada pedida ao robô.", robot.name),
            Action::Reset(robot, _) => format!("{}: reinício pedido ao robô.", robot.name),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub text: String,
}

/// How a pause or a resume ended.
#[derive(Debug, Clone)]
pub struct Pressed {
    /// What the flag said right after.
    pub paused: bool,
    pub outcome: Outcome,
}

/// The emergency stop: the flag `cryptobot stop` and `resume` write, with their history
/// record and their alert. A few small file operations, made on the window's own thread in
/// the order of the clicks: nothing can queue behind a service action, and no resume asked
/// earlier can run after a later pause.
pub struct StopFlag {
    paper: PathBuf,
    alerts_config: PathBuf,
}

impl StopFlag {
    /// `data` is the data folder and `repo` holds `config/alerts.toml`.
    pub fn new(data: &Path, repo: &Path) -> Self {
        Self {
            paper: data.join("paper"),
            alerts_config: repo.join("config/alerts.toml"),
        }
    }

    pub fn is_set(&self) -> bool {
        KillSwitch::new(&self.paper).is_set()
    }

    pub fn press(&self, pause: bool, now_ms: i64) -> Pressed {
        let switch = KillSwitch::new(&self.paper);
        let done = if pause {
            switch.set(now_ms, "cryptobot-app")
        } else {
            switch.clear(now_ms)
        };
        let paused = switch.is_set();
        let state = if paused {
            "As compras estão pausadas; as posições abertas continuam sendo vendidas."
        } else {
            "As compras estão liberadas."
        };
        let mut text = match &done {
            Ok(true) if paused == pause => state.to_owned(),
            Ok(false) if paused == pause => format!("Nada a mudar. {state}"),
            Ok(_) => format!("O botão de parada não mudou. {state}"),
            Err(e) => format!("Falhou: {e}. {state}"),
        };
        if matches!(done, Ok(true))
            && let Err(e) = self.alert(pause, now_ms)
        {
            text = format!("{text} O aviso não foi registrado: {e}");
        }
        Pressed {
            paused,
            outcome: Outcome {
                ok: done.is_ok() && paused == pause,
                text,
            },
        }
    }

    /// The alert `cryptobot stop` and `resume` send, to the same place.
    fn alert(&self, pause: bool, now_ms: i64) -> Result<(), String> {
        let bytes = exec::read_regular(&self.alerts_config, ALERTS_CONFIG_CAP)
            .map_err(|e| format!("alerts.toml: {e}"))?;
        let config = AlertsConfig::from_toml(&String::from_utf8_lossy(&bytes))?;
        // Writing to a pipe would wait for a reader, on the window's thread.
        let log = self.paper.join(&config.path);
        if std::fs::metadata(&log).is_ok_and(|m| !m.is_file()) {
            return Err(format!("{} não é um arquivo comum", log.display()));
        }
        let text = if pause {
            "kill switch SET (cryptobot-app)"
        } else {
            "kill switch CLEARED"
        };
        let alerter = Alerter::new(config.sink(&self.paper), Vec::new());
        alerter.send(AlertKind::KillSwitch, now_ms, text);
        alerter.failures().into_iter().next().map_or(Ok(()), Err)
    }
}

/// Runs a service action and reports what is true afterwards; `None` for the stop flag's
/// actions, which are not a service's. Blocks for as long as systemd does, up to
/// `SERVICE_LIMIT`.
pub fn perform<S: System>(system: &S, action: Action, now_ms: i64) -> Option<Outcome> {
    let (verbs, unit) = action.unit()?;
    let args: Vec<&OsStr> = ["--user"]
        .iter()
        .chain(verbs)
        .chain([&unit])
        .map(OsStr::new)
        .collect();
    let command = system.output(SYSTEMCTL, &args, SERVICE_LIMIT);
    let shown = system::show(system, &[unit]).ok();
    let state = system::service(shown.as_deref(), unit);
    let now = match &state {
        Some(s) => {
            let card = health::service("", Some(s));
            format!("Agora: {}", state_sentence(&card))
        }
        None => "Não deu para ler o estado do serviço.".to_owned(),
    };
    // systemd reports the start in whole seconds.
    let started_now =
        |since: Option<i64>| since.is_some_and(|ms| ms >= now_ms.saturating_sub(1_000));
    let reached = state.as_ref().is_some_and(|s| {
        let active = s.active_state == "active";
        let stopped = matches!(s.active_state.as_str(), "inactive" | "failed");
        let enabled = s.unit_file_state == "enabled";
        match action {
            Action::Start => active,
            Action::Stop => stopped,
            Action::On(_) => active && enabled,
            Action::Off(_) => stopped && !enabled,
            _ => active && started_now(s.since_ms),
        }
    });
    Some(match command {
        Err(e) => Outcome {
            ok: false,
            text: format!("O comando falhou: {e}\n{now}"),
        },
        Ok(_) if reached => Outcome {
            ok: true,
            text: format!("{} {now}", action.done()),
        },
        Ok(_) => Outcome {
            ok: false,
            text: format!("O comando terminou, mas o serviço não está como esperado. {now}"),
        },
    })
}

/// What the user asked of the controls and how it ended.
#[derive(Default)]
pub struct View {
    /// Waiting for the confirmation inside the window.
    pub confirm: Option<Action>,
    /// The service action running and since when; the service buttons wait for it.
    pub busy: Option<(Action, i64)>,
    /// How the last service action ended.
    pub outcome: Option<Outcome>,
    /// How the last pause or resume ended, apart from the services.
    pub pressed: Option<Pressed>,
    /// How the last order written to a candle robot ended.
    pub written: Option<Outcome>,
    /// Picked up by the window, in the order of the clicks.
    pub requests: Vec<Action>,
    /// The data folder in use, and whether it is another than the services'.
    pub data: PathBuf,
    pub other_data: bool,
}

impl View {
    /// What the flag says now: an outcome it contradicts is no longer true.
    pub fn flag_is(&mut self, paused: bool) {
        if self.pressed.as_ref().is_some_and(|p| p.paused != paused) {
            self.pressed = None;
        }
    }

    /// A pause is the emergency stop and needs one click; everything else asks first.
    pub fn ask(&mut self, action: Action, now_ms: i64) {
        if matches!(action, Action::Pause | Action::PauseRobot(_)) {
            self.run(action, now_ms);
        } else {
            self.confirm = Some(action);
        }
    }

    fn run(&mut self, action: Action, now_ms: i64) {
        self.confirm = None;
        if action.unit().is_some() {
            self.written = None;
            self.outcome = None;
            self.busy = Some((action, now_ms));
        }
        self.requests.push(action);
    }
}

fn action_button(ui: &mut Ui, view: &mut View, action: Action, enabled: bool, now_ms: i64) {
    let button = Button::new(RichText::new(action.label()).size(14.0));
    // Only the services wait for each other.
    let free = action.unit().is_none() || view.busy.is_none();
    if ui.add_enabled(enabled && free, button).clicked() {
        view.ask(action, now_ms);
    }
}

/// Pause or resume, whichever applies to what the flag says now. Never disabled, and
/// without a reading it pauses.
pub fn buy_button(ui: &mut Ui, snapshot: Option<&Snapshot>, view: &mut View, now_ms: i64) {
    let paused = snapshot.is_some_and(|s| s.buys_paused);
    let action = if paused {
        Action::Resume
    } else {
        Action::Pause
    };
    action_button(ui, view, action, true, now_ms);
}

fn outcome_line(ui: &mut Ui, outcome: &Outcome) {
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

/// How the last pause or resume ended, then the service action running or the last one.
pub fn progress(ui: &mut Ui, view: &View, now_ms: i64) {
    if let Some(pressed) = &view.pressed {
        outcome_line(ui, &pressed.outcome);
    }
    if let Some(written) = &view.written {
        outcome_line(ui, written);
    }
    if let Some((action, since)) = view.busy {
        ui.horizontal(|ui| {
            state_icon(ui, State::Unknown);
            let waited = health::duration(now_ms.saturating_sub(since));
            ui.label(RichText::new(format!("{}… há {waited}", action.doing())).color(TEXT));
        });
    } else if let Some(outcome) = &view.outcome {
        outcome_line(ui, outcome);
    }
}

pub fn screen(ui: &mut Ui, snapshot: Option<&Snapshot>, view: &mut View, now_ms: i64) {
    ui.label(RichText::new("Controles").size(24.0).strong().color(TEXT));
    ui.label(muted(format!("Pasta de dados: {}", view.data.display())));
    progress(ui, view, now_ms);
    ui.columns(2, |columns| {
        let [left, right] = columns else {
            return;
        };
        left.with_layout(Layout::top_down(Align::Min), |ui| {
            // The stop button needs no reading.
            panel(ui, "Compras", |ui| {
                let (state, text) = match snapshot.map(|s| s.buys_paused) {
                    Some(true) => (State::Warn, "Pausadas: o robô só vende o que já tem."),
                    Some(false) => (State::Ok, "Liberadas."),
                    None => (State::Unknown, "Lendo os dados…"),
                };
                status_line(ui, state, text);
                ui.label(muted(
                    "Pausar só impede compras novas; as vendas continuam.",
                ));
                buy_button(ui, snapshot, view, now_ms);
            });
            if let Some(snapshot) = snapshot {
                services(ui, snapshot, view, now_ms);
            }
        });
        right.with_layout(Layout::top_down(Align::Min), |ui| {
            if let Some(snapshot) = snapshot {
                real_money(ui, snapshot);
            }
        });
    });
}

fn panel(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    card_frame(EDGE).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).color(TEXT).strong().size(15.0));
        add(ui);
    });
}

/// Said beside the service buttons when the window reads another folder than the bot's.
const OTHER_DATA: &str = "Atenção: a pasta de dados não é a padrão, mas estes botões agem \
                          nos serviços reais desta máquina.";

fn other_data_line(ui: &mut Ui, view: &View) {
    if view.other_data {
        status_line(ui, State::Warn, OTHER_DATA);
    }
}

fn services(ui: &mut Ui, snapshot: &Snapshot, view: &mut View, now_ms: i64) {
    panel(ui, "Robô (cryptobot-paper)", |ui| {
        let service = snapshot.paper.as_ref();
        let card = health::service("", service);
        status_line(ui, card.state, &state_sentence(&card));
        other_data_line(ui, view);
        let up = service.map(|s| {
            matches!(
                s.active_state.as_str(),
                "active" | "reloading" | "activating"
            )
        });
        ui.horizontal(|ui| {
            action_button(ui, view, Action::Start, up != Some(true), now_ms);
            action_button(ui, view, Action::Stop, up != Some(false), now_ms);
            action_button(ui, view, Action::Restart, true, now_ms);
        });
    });
    panel(ui, "Coletor de dados (cryptobot-collect)", |ui| {
        let card = health::service("", snapshot.collector.as_ref());
        status_line(ui, card.state, &state_sentence(&card));
        other_data_line(ui, view);
        action_button(ui, view, Action::RestartCollector, true, now_ms);
    });
}

/// "Rodando. No ar desde …", from the health card of a unit.
fn state_sentence(card: &health::Check) -> String {
    let mut value = card.value.chars();
    let first: String = value
        .next()
        .map(char::to_uppercase)
        .into_iter()
        .flatten()
        .collect();
    format!("{first}{}. {}", value.as_str(), card.reason)
}

fn status_line(ui: &mut Ui, state: State, text: &str) {
    ui.horizontal(|ui| {
        state_icon(ui, state);
        ui.add(egui::Label::new(muted(text)).wrap());
    });
}

/// A switch that says where it is by its place as much as by its color; `name` is what a
/// screen reader hears.
pub fn switch(ui: &mut Ui, on: bool, enabled: bool, name: &str) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(44.0, 22.0), sense);
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, on, name));
    let (fill, knob) = match (on, enabled) {
        (true, true) => (MINT, CARD),
        (false, true) => (EDGE, TEXT),
        (_, false) => (CARD, MUTED),
    };
    let painter = ui.painter();
    let edge = Stroke::new(1.0, MUTED);
    painter.rect(rect, 11.0, fill, edge, egui::StrokeKind::Inside);
    let x = if on { rect.width() - 11.0 } else { 11.0 };
    painter.circle_filled(rect.left_center() + vec2(x, 0.0), 7.0, knob);
    if response.has_focus() {
        let ring = Stroke::new(2.0, TEXT);
        painter.rect_stroke(rect.expand(2.0), 11.0, ring, egui::StrokeKind::Outside);
    }
    response
}

fn real_money(ui: &mut Ui, snapshot: &Snapshot) {
    panel(ui, "Dinheiro real", |ui| {
        ui.horizontal(|ui| {
            switch(ui, false, false, "Ligar com dinheiro real");
            ui.label(RichText::new("Ligar com dinheiro real").color(TEXT));
            ui.label(muted("· trancado"));
        });
        ui.add(
            egui::Label::new(muted(
                "Esta janela não liga dinheiro real: o comando para operar com dinheiro real \
                 ainda não existe.",
            ))
            .wrap(),
        );
        for requirement in &snapshot.gate {
            let state = match requirement.met {
                Met::Yes => State::Ok,
                Met::No => State::Problem,
                Met::Unreadable | Met::Unverified => State::Unknown,
            };
            ui.horizontal_top(|ui| {
                state_icon(ui, state);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    // Only the icon is colored; the words say the same.
                    let title = RichText::new(&requirement.title).color(TEXT).size(13.0);
                    ui.label(title).on_hover_text(&requirement.value);
                    if let Some(note) = &requirement.note {
                        ui.add(egui::Label::new(muted(note)).wrap());
                    }
                });
            });
        }
    });
}

/// How long a new run takes to reach live data again, from the start of the current one.
fn replay_time(from_ms: i64, now_ms: i64) -> String {
    let hours = now_ms.saturating_sub(from_ms).max(0) / 3_600_000;
    let minutes = (LOAD_S + hours * REPLAY_S_PER_HOUR + 59) / 60;
    format!("cerca de {minutes} min")
}

/// A pause of `robot`: the stop flag for new coins, its file for the others.
pub fn pause_of(robot: &'static Robot) -> Action {
    if robot.is_new_coins() {
        Action::Pause
    } else {
        Action::PauseRobot(robot)
    }
}

/// Whether `robot` already opens nothing new, or was asked to.
pub fn is_paused(snapshot: Option<&Snapshot>, robot: &Robot) -> bool {
    snapshot.is_some_and(|s| {
        if robot.is_new_coins() {
            return s.buys_paused;
        }
        s.robots
            .data
            .get(robot.index())
            .is_some_and(|d| d.pause_asked)
    })
}

/// The title and what happens, in the words of the person who has to decide.
fn confirmation(action: Action, snapshot: Option<&Snapshot>, now_ms: i64) -> Vec<String> {
    let run = snapshot
        .and_then(|s| s.ledger.as_deref())
        .and_then(|l| l.run.as_ref());
    let replay = match run {
        Some(run) => format!(
            "reconstrói o histórico desde {} antes de acompanhar ao vivo: leva alguns \
             minutos ({})",
            health::when(run.from_ms),
            replay_time(run.from_ms, now_ms)
        ),
        None => "reconstrói o histórico desde o início antes de acompanhar ao vivo: leva \
                 alguns minutos"
            .to_owned(),
    };
    let mut lines = match action {
        Action::Pause | Action::PauseRobot(_) => Vec::new(),
        Action::On(robot) if robot.is_new_coins() => vec![
            format!("Começa uma nova execução, que {replay}."),
            "Ele passa a ligar sozinho com o computador.".to_owned(),
        ],
        Action::On(_) => vec![
            "O robô liga agora, com dinheiro fictício, e volta sozinho quando o computador \
             ligar."
                .to_owned(),
        ],
        Action::Off(robot) => {
            let pause = "Pausar: o robô não abre posições novas; as abertas fecham pelas \
                         regras dele.";
            let off = if robot.is_new_coins() {
                "Desligar: a execução termina e as posições abertas dela ficam sem venda."
            } else {
                "Desligar: o robô para; as posições abertas ficam paradas até ele voltar."
            };
            let boot = "Desligado, ele não liga sozinho com o computador.";
            vec![pause.to_owned(), off.to_owned(), boot.to_owned()]
        }
        Action::ResumeRobot(_) => {
            vec!["O robô volta a abrir posições na próxima decisão.".to_owned()]
        }
        Action::Reset(_, start) => vec![format!(
            "O robô fecha as posições fictícias, arquiva o histórico e recomeça com {} USDT.",
            start.written().replace('.', ",")
        )],
        Action::Resume => vec![
            "O robô volta a poder comprar a partir da próxima decisão. O que foi recusado \
             durante a pausa não é comprado depois nesta execução."
                .to_owned(),
        ],
        Action::Start => vec![format!("Começa uma nova execução, que {replay}.")],
        Action::Stop => {
            let mut lines = vec![
                "A execução atual termina: nada é comprado nem vendido enquanto o robô estiver \
                 parado, e as posições abertas dela ficam sem venda."
                    .to_owned(),
                "Ao iniciar de novo, uma nova execução reconstrói o histórico desde o começo."
                    .to_owned(),
            ];
            let service = snapshot.and_then(|s| s.paper.as_ref());
            if service.is_some_and(|s| s.unit_file_state == "enabled") {
                lines.push(
                    "O serviço continua habilitado: ele volta sozinho na próxima vez que o \
                     computador ligar."
                        .to_owned(),
                );
            }
            lines
        }
        Action::Restart => vec![
            format!("A execução atual termina e começa uma nova, que {replay}."),
            "Até lá, os totais aparecem incompletos.".to_owned(),
        ],
        Action::RestartCollector => vec![
            "A coleta para por alguns segundos e depois busca no histórico os eventos e velas \
             que faltaram."
                .to_owned(),
            "Fotos de token atrasadas mais de 2 min não são refeitas, e o robô em execução não \
             vê o que for gravado com mais de 90 s de atraso: se a parada passar disso, \
             reinicie o robô."
                .to_owned(),
        ],
    };
    // A new run reads the flag as it is now, over all the history it replays.
    if matches!(action, Action::Start | Action::Restart) && snapshot.is_some_and(|s| s.buys_paused)
    {
        lines.push(
            "As compras estão pausadas: a repetição recusa todas as compras do período, e a \
             nova execução fica sem nenhum trade. Para ter o período completo, retome as \
             compras antes."
                .to_owned(),
        );
    }
    lines
}

/// The confirmation asked inside the window.
pub fn confirm(ctx: &egui::Context, snapshot: Option<&Snapshot>, view: &mut View, now_ms: i64) {
    let Some(action) = view.confirm else {
        return;
    };
    let frame = card_frame(EDGE).inner_margin(20);
    let modal = Modal::new(Id::unique("confirm")).frame(frame);
    let response = modal.show(ctx, |ui| {
        ui.set_width(520.0);
        let title = format!("{}?", action.label());
        ui.label(RichText::new(title).color(TEXT).strong().size(18.0));
        for line in confirmation(action, snapshot, now_ms) {
            ui.add(egui::Label::new(RichText::new(line).color(TEXT).size(14.0)).wrap());
        }
        if action.unit().is_some() {
            other_data_line(ui, view);
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            // The window behind takes no click while this is open.
            let paused = snapshot.is_some_and(|s| s.buys_paused);
            let off = matches!(action, Action::Off(_));
            // About the run of new coins, so not offered over another robot's question.
            if !off
                && !paused
                && action.candle().is_none()
                && ui.button("Pausar compras agora").clicked()
            {
                view.run(Action::Pause, now_ms);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let free = action.unit().is_none() || view.busy.is_none();
                let yes = if off {
                    "Desligar o serviço"
                } else {
                    "Confirmar"
                };
                if ui.add_enabled(free, Button::new(yes)).clicked() {
                    view.run(action, now_ms);
                }
                if let Action::Off(robot) = action
                    && !is_paused(snapshot, robot)
                    && ui.button("Pausar (não abre novas posições)").clicked()
                {
                    view.run(pause_of(robot), now_ms);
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
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use super::*;
    use crate::system::READ_LIMIT;

    /// A systemd that records what it is asked and shows the units in `state`.
    struct Fake {
        calls: RefCell<Vec<String>>,
        fails: bool,
        state: &'static str,
        unit_file: &'static str,
        since_s: i64,
    }

    impl Fake {
        fn showing(state: &'static str, since_s: i64) -> Self {
            Self {
                calls: RefCell::default(),
                fails: false,
                state,
                unit_file: "",
                since_s,
            }
        }
    }

    impl System for Fake {
        fn output(
            &self,
            program: &str,
            args: &[&OsStr],
            limit: Duration,
        ) -> Result<String, String> {
            let expected = if args[1] == "show" {
                READ_LIMIT
            } else {
                SERVICE_LIMIT
            };
            assert_eq!(limit, expected, "{args:?}");
            let line: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
            self.calls
                .borrow_mut()
                .push(format!("{program} {}", line.join(" ")));
            if line[1] == "show" {
                return Ok(format!(
                    "Id={}\nLoadState=loaded\nActiveState={}\nActiveEnterTimestamp=@{}\n\
                     UnitFileState={}\n",
                    line[2], self.state, self.since_s, self.unit_file
                ));
            }
            if self.fails {
                return Err("Access denied".into());
            }
            Ok(String::new())
        }
    }

    /// The data folder and the repository's alert settings, both under `dir`.
    fn stop_flag(dir: &Path) -> StopFlag {
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(
            dir.join("config/alerts.toml"),
            "sink = \"file\"\npath = \"alerts.log\"\nstall_after_secs = 600\n",
        )
        .unwrap();
        StopFlag::new(dir, dir)
    }

    #[test]
    fn a_switch_enables_or_disables_the_unit_and_says_what_systemd_shows() {
        let trend = &crate::robots::ROBOTS[1];
        for (action, state, file, verbs, ok) in [
            (Action::On(trend), "active", "enabled", "enable --now", true),
            (
                Action::On(trend),
                "active",
                "disabled",
                "enable --now",
                false,
            ),
            (
                Action::Off(trend),
                "inactive",
                "disabled",
                "disable --now",
                true,
            ),
            (
                Action::Off(trend),
                "active",
                "disabled",
                "disable --now",
                false,
            ),
        ] {
            let mut systemd = Fake::showing(state, 0);
            systemd.unit_file = file;

            let outcome = perform(&systemd, action, 5).unwrap();

            assert_eq!(outcome.ok, ok, "{verbs} {state} {file}: {outcome:?}");
            assert_eq!(
                systemd.calls.borrow()[0],
                format!("{SYSTEMCTL} --user {verbs} {}", trend.unit)
            );
        }
    }

    #[test]
    fn pause_and_resume_write_the_bots_flag_history_and_alert() {
        let dir = tempfile::TempDir::new().unwrap();
        let flag = stop_flag(dir.path());
        let paper = dir.path().join("paper");

        let paused = flag.press(true, 5);
        assert!(
            paused.outcome.ok && KillSwitch::new(&paper).is_set(),
            "{paused:?}"
        );
        let again = flag.press(true, 6);
        assert!(again.outcome.ok && again.outcome.text.starts_with("Nada a mudar."));
        let resumed = flag.press(false, 7);
        assert!(resumed.outcome.ok && !KillSwitch::new(&paper).is_set());

        let history = std::fs::read_to_string(paper.join("control.jsonl")).unwrap();
        assert_eq!(history.lines().count(), 2);
        // What `cryptobot stop` and `resume` write, and nothing for a press that changed
        // nothing.
        let alerts = std::fs::read_to_string(paper.join("alerts.log")).unwrap();
        let alerts: Vec<serde_json::Value> = alerts
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let said: Vec<_> = alerts
            .iter()
            .map(|a| {
                (
                    a["at_ms"].as_i64().unwrap(),
                    a["kind"].as_str(),
                    a["text"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                (
                    5,
                    Some("kill_switch"),
                    Some("kill switch SET (cryptobot-app)")
                ),
                (7, Some("kill_switch"), Some("kill switch CLEARED")),
            ]
        );
    }

    #[test]
    fn a_flag_that_cannot_be_written_is_said_with_its_error() {
        let dir = tempfile::TempDir::new().unwrap();
        // A folder nothing can be created in.
        let paper = dir.path().join("paper");
        std::fs::create_dir_all(&paper).unwrap();
        let mode = |mode| std::fs::set_permissions(&paper, Permissions::from_mode(mode)).unwrap();
        mode(0o500);

        let pressed = stop_flag(dir.path()).press(true, 5);
        mode(0o700);

        let outcome = pressed.outcome;
        assert!(
            !outcome.ok && outcome.text.starts_with("Falhou: "),
            "{outcome:?}"
        );
        assert!(outcome.text.contains("liberadas"), "{outcome:?}");
    }

    #[test]
    fn an_alert_that_cannot_be_written_is_said_and_the_flag_still_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let flag = stop_flag(dir.path());
        std::fs::create_dir_all(dir.path().join("paper/alerts.log")).unwrap();

        let pressed = flag.press(true, 5);

        assert!(pressed.paused && pressed.outcome.ok, "{pressed:?}");
        assert!(pressed.outcome.text.contains("aviso não foi registrado"));
    }

    #[test]
    fn service_actions_run_fixed_commands_and_report_what_systemd_shows() {
        let ran = |action, state, since_s| {
            let system = Fake::showing(state, since_s);
            let outcome = perform(&system, action, 100_000).unwrap();
            (outcome.ok, system.calls.borrow()[0].clone())
        };
        // By its full path, so nothing on PATH can stand in for it.
        let command = |line: &str| format!("/usr/bin/systemctl --user {line}");

        assert_eq!(
            ran(Action::Start, "active", 100),
            (true, command("start cryptobot-paper.service"))
        );
        assert_eq!(
            ran(Action::Stop, "inactive", 0),
            (true, command("stop cryptobot-paper.service"))
        );
        assert_eq!(
            ran(Action::Restart, "active", 100),
            (true, command("restart cryptobot-paper.service"))
        );
        assert_eq!(
            ran(Action::RestartCollector, "active", 100),
            (true, command("restart cryptobot-collect.service"))
        );
        // Still the old process: the restart did not happen, whatever the command said.
        assert!(!ran(Action::Restart, "active", 50).0);
        assert!(!ran(Action::Stop, "active", 100).0);

        let mut system = Fake::showing("failed", 0);
        system.fails = true;
        let outcome = perform(&system, Action::Start, 100_000).unwrap();
        assert!(!outcome.ok);
        assert!(outcome.text.contains("Access denied") && outcome.text.contains("falhou"));
    }

    #[test]
    fn the_restart_time_grows_with_the_replayed_period() {
        assert_eq!(replay_time(0, 0), "cerca de 1 min");
        assert_eq!(replay_time(0, 36 * 3_600_000), "cerca de 7 min");
    }

    #[test]
    fn starting_and_restarting_say_the_history_is_rebuilt_from_its_start() {
        let mut snapshot = crate::health::tests::healthy();
        snapshot.ledger = Some(std::sync::Arc::new(crate::audit::tests::fixture()));
        let from = snapshot
            .ledger
            .as_ref()
            .unwrap()
            .run
            .as_ref()
            .unwrap()
            .from_ms;
        let said = format!("reconstrói o histórico desde {}", health::when(from));
        for action in [Action::Start, Action::Restart] {
            let lines = confirmation(action, Some(&snapshot), from).join(" ");
            assert!(
                lines.contains(&said) && lines.contains("leva alguns minutos"),
                "{lines}"
            );
        }
    }
}

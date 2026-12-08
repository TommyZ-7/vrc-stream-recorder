// SPDX-License-Identifier: GPL-3.0-or-later

//! Application shell: owns the tray, notifications, settings window, single
//! instance IPC, autostart, and the controller worker thread.
//!
//! The controller runs on a worker thread and publishes [`ShellEvent`]s on an
//! unbounded channel. The shell main thread applies side effects, so the tray,
//! window, and notification daemon are never touched from the controller or
//! `ksni` D-Bus callbacks.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::Local;
use crossbeam_channel::{Receiver, Sender, unbounded};
use vrc_core::config::{Config, ConfigError, Language, OscConfig};
use vrc_core::i18n::I18n;
use vrc_core::state::{AppSnapshot, State};
use vrc_diagnostics::Diagnostics;
use vrc_ipc::{IpcListener, IpcMessage};
use vrc_osc::{OscError, OscEvent, OscService};
use vrc_platform::AppPaths;
use vrc_platform::audio::{Notification, Notifier};
use vrc_platform::tray::{TrayBackend, TrayCommand, TrayLabels, TrayModel};
use vrc_ui::{UiAction, UiDeps};

use crate::commands::{Command, StartOrigin, StopOrigin};
use crate::controller::{Controller, SideEffect};

/// File name of the persisted configuration inside the config directory.
const CONFIG_FILE: &str = "config.toml";

/// Spacing between controller ticks that drain recording-engine events.
const TICK_INTERVAL: Duration = Duration::from_millis(250);

/// Maximum time shutdown waits for the controller worker to finish.
const CONTROLLER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Duplicate IPC show requests inside this window are coalesced.
const IPC_SHOW_COALESCE: Duration = Duration::from_millis(500);

/// Startup flags accepted by the application binary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppArgs {
    /// Launched by the desktop autostart entry.
    pub autostart: bool,
    /// Print the GStreamer environment report and exit.
    pub check: bool,
    /// Use the synthetic test video and audio sources.
    pub test_source: bool,
    /// Echo diagnostics to stderr. `GST_DEBUG` is left untouched.
    pub debug: bool,
}

impl AppArgs {
    /// Parse command-line arguments, skipping the program name.
    ///
    /// Unknown arguments are rejected instead of silently ignored so a typo in
    /// a desktop entry is visible. `--help` and `-h` return
    /// [`AppArgsError::Help`].
    pub fn parse_from<I, S>(args: I) -> Result<AppArgs, AppArgsError>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let mut parsed = AppArgs::default();

        for raw in args.into_iter().skip(1) {
            let raw = raw.into();
            let Some(arg) = raw.to_str() else {
                return Err(AppArgsError::UnknownArgument(
                    raw.to_string_lossy().into_owned(),
                ));
            };

            match arg {
                "--autostart" => parsed.autostart = true,
                "--check" => parsed.check = true,
                "--test-source" => parsed.test_source = true,
                "--debug" => parsed.debug = true,
                "--help" | "-h" => return Err(AppArgsError::Help),
                other => return Err(AppArgsError::UnknownArgument(other.to_owned())),
            }
        }

        Ok(parsed)
    }

    /// Usage text shown for `--help` and invalid arguments.
    pub fn usage() -> &'static str {
        "Usage: vrc-stream-recorder [--autostart] [--check] [--test-source] [--debug]\n\
         \n\
         Options:\n\
         \x20 --autostart     Started by the desktop autostart entry (never opens settings)\n\
         \x20 --check         Print the GStreamer environment report and exit\n\
         \x20 --test-source   Use synthetic video and audio sources (test-source builds)\n\
         \x20 --debug         Echo diagnostics to stderr\n\
         \x20 -h, --help      Print this help"
    }
}

/// Why [`AppArgs::parse_from`] rejected the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppArgsError {
    /// An argument outside the documented flag set.
    UnknownArgument(String),
    /// `--help` or `-h` was requested.
    Help,
}

impl fmt::Display for AppArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppArgsError::UnknownArgument(arg) => write!(f, "unknown argument: {arg}"),
            AppArgsError::Help => write!(f, "help requested"),
        }
    }
}

impl std::error::Error for AppArgsError {}

/// Message sent from the controller worker thread to the shell.
// The brief fixes `Snapshot(AppSnapshot)`; boxing it would make every consumer
// unwrap for one allocation per update.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ShellEvent {
    /// Side effects the shell must apply on the main thread.
    Effects(Vec<SideEffect>),
    /// Updated snapshot for the tray and settings window.
    Snapshot(AppSnapshot),
}

/// Run the controller on a worker thread.
///
/// The thread sends the effects and the updated snapshot after every command,
/// updates the shared snapshot before publishing, and stops after a command
/// produced [`SideEffect::Quit`].
pub fn spawn_controller(
    mut controller: Controller,
    commands: Receiver<Command>,
    events: Sender<ShellEvent>,
    snapshot: Arc<RwLock<AppSnapshot>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while let Ok(command) = commands.recv() {
            let effects = controller.handle(command);
            let updated = controller.snapshot();
            *snapshot
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = updated.clone();

            let quit = effects
                .iter()
                .any(|effect| matches!(effect, SideEffect::Quit));
            let _ = events.send(ShellEvent::Effects(effects));
            let _ = events.send(ShellEvent::Snapshot(updated));
            if quit {
                break;
            }
        }
    })
}

/// Map a tray action to the controller command it represents.
pub fn map_tray_command(command: TrayCommand) -> Command {
    match command {
        TrayCommand::Start => Command::Start {
            origin: StartOrigin::Tray,
        },
        TrayCommand::Stop => Command::Stop {
            origin: StopOrigin::Tray,
        },
        TrayCommand::OpenSettings => Command::ShowSettings,
        TrayCommand::OpenFolder => Command::OpenOutputFolder,
        TrayCommand::CheckUpdate => Command::CheckUpdate,
        TrayCommand::Quit => Command::Quit,
    }
}

/// Build the tray model from the controller snapshot and the active locale.
pub fn tray_model(snapshot: &AppSnapshot, i18n: &I18n) -> TrayModel {
    let labels = localized_tray_labels(i18n);
    let mut model = match &snapshot.state {
        State::Recording(session) => {
            let elapsed = Local::now()
                .signed_duration_since(session.started_at)
                .num_seconds()
                .max(0);
            TrayModel::recording(i18n.t("tray.recording"), format_elapsed(elapsed))
        }
        State::Error(_) => TrayModel::error(i18n.t("tray.error")),
        State::Idle | State::Starting(_) | State::Stopping(_) => {
            TrayModel::idle(i18n.t("tray.idle"))
        }
    }
    .with_labels(labels);

    model.can_start = matches!(&snapshot.state, State::Idle | State::Error(_));
    model.can_stop = snapshot.state.is_recording();

    if snapshot.pending_update.is_some() {
        model.update_label = Some(i18n.t("tray.update_available").to_owned());
    }

    model
}

/// Format an elapsed second count as `HH:MM:SS`.
pub fn format_elapsed(total_seconds: i64) -> String {
    let seconds = total_seconds.max(0);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

/// Whether an IPC show request should be forwarded to the controller.
///
/// A second instance's `IpcListener::bind` probe already sends one
/// `ShowSettings`; the explicit fallback and rapid duplicate launches must not
/// enqueue another command within [`IPC_SHOW_COALESCE`]. The first request is
/// always forwarded.
pub fn should_forward_show(last_forwarded: Option<Instant>, now: Instant) -> bool {
    last_forwarded.is_none_or(|last| now.saturating_duration_since(last) >= IPC_SHOW_COALESCE)
}

/// Localized menu labels for the active platform tray.
#[cfg(target_os = "linux")]
fn localized_tray_labels(i18n: &I18n) -> TrayLabels {
    vrc_platform_linux::tray_labels(i18n)
}

#[cfg(not(target_os = "linux"))]
fn localized_tray_labels(i18n: &I18n) -> TrayLabels {
    TrayLabels {
        start: i18n.t("tray.start").to_owned(),
        stop: i18n.t("tray.stop").to_owned(),
        settings: i18n.t("tray.settings").to_owned(),
        open_folder: i18n.t("tray.open_folder").to_owned(),
        check_update: i18n.t("tray.check_update").to_owned(),
        quit: i18n.t("tray.quit").to_owned(),
    }
}

/// Callback that applies the configured autostart state.
type AutostartFn = Box<dyn Fn(bool) -> Result<(), String> + Send + Sync>;

/// Application shell running on the main thread.
pub struct Shell {
    config: Config,
    paths: Box<dyn AppPaths>,
    ipc: Option<IpcListener>,
    commands: Sender<Command>,
    snapshot: Arc<RwLock<AppSnapshot>>,
    tray: Option<Box<dyn TrayBackend>>,
    tray_rx: Option<Receiver<TrayCommand>>,
    effects_rx: Receiver<ShellEvent>,
    notifier: Option<Box<dyn Notifier>>,
    autostart: Option<AutostartFn>,
    i18n: Arc<RwLock<I18n>>,
    focus_requested: Arc<AtomicBool>,
    diagnostics: Arc<Diagnostics>,
    ui_actions: Sender<UiAction>,
    ui_actions_rx: Option<Receiver<UiAction>>,
    tray_bridge: Option<JoinHandle<()>>,
    controller_thread: Option<JoinHandle<()>>,
    osc: Option<OscService>,
    osc_tx: Option<Sender<OscEvent>>,
    osc_config: OscConfig,
    osc_startup_error: Option<OscError>,
    first_run: bool,
    launched_by_autostart: bool,
    quit: bool,
}

impl Shell {
    /// Build a shell around the channels created by the binary.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        paths: Box<dyn AppPaths>,
        ipc: Option<IpcListener>,
        commands: Sender<Command>,
        snapshot: Arc<RwLock<AppSnapshot>>,
        tray_rx: Receiver<TrayCommand>,
        effects_rx: Receiver<ShellEvent>,
    ) -> Shell {
        let first_run = !config_path(paths.as_ref()).exists();
        let language = resolve_language(config.system.language);
        let osc_config = config.osc.clone();
        let (ui_actions, ui_actions_rx) = unbounded();

        Shell {
            config,
            paths,
            ipc,
            commands,
            snapshot,
            tray: None,
            tray_rx: Some(tray_rx),
            effects_rx,
            notifier: None,
            autostart: None,
            i18n: Arc::new(RwLock::new(I18n::new(language))),
            focus_requested: Arc::new(AtomicBool::new(false)),
            diagnostics: Arc::new(Diagnostics::new(0)),
            ui_actions,
            ui_actions_rx: Some(ui_actions_rx),
            tray_bridge: None,
            controller_thread: None,
            osc: None,
            osc_tx: None,
            osc_config,
            osc_startup_error: None,
            first_run,
            launched_by_autostart: false,
            quit: false,
        }
    }

    /// Build a shell rooted at `root` that never constructs platform services.
    ///
    /// This is the test surface: it does not bind the IPC socket, start the
    /// tray, open a window, or build GStreamer elements.
    pub fn for_test(root: &Path, autostart: bool) -> Shell {
        let paths: Box<dyn AppPaths> = Box::new(TestPaths::new(root));
        let file = config_path(paths.as_ref());
        let first_run = !file.exists();
        let (config, _) = Config::load_or_default(&file);
        let osc_config = config.osc.clone();

        let (commands, _commands_rx) = unbounded::<Command>();
        let (_tray_tx, tray_rx) = unbounded::<TrayCommand>();
        let (_events_tx, effects_rx) = unbounded::<ShellEvent>();
        let (ui_actions, ui_actions_rx) = unbounded::<UiAction>();

        Shell {
            config,
            paths,
            ipc: None,
            commands,
            snapshot: Arc::new(RwLock::new(AppSnapshot::default())),
            tray: None,
            tray_rx: Some(tray_rx),
            effects_rx,
            notifier: None,
            autostart: None,
            i18n: Arc::new(RwLock::new(I18n::new(Language::En))),
            focus_requested: Arc::new(AtomicBool::new(false)),
            diagnostics: Arc::new(Diagnostics::new(0)),
            ui_actions,
            ui_actions_rx: Some(ui_actions_rx),
            tray_bridge: None,
            controller_thread: None,
            osc: None,
            osc_tx: None,
            osc_config,
            osc_startup_error: None,
            first_run,
            launched_by_autostart: autostart,
            quit: false,
        }
    }

    /// Whether startup should open the settings window.
    ///
    /// Only a first run (no config file) opens settings, and autostart launches
    /// never show a window.
    pub fn should_open_settings_on_start(&self) -> bool {
        self.first_run && !self.launched_by_autostart
    }

    /// Shared locale handle, also used by the notifier and tray labels.
    pub fn i18n_handle(&self) -> Arc<RwLock<I18n>> {
        self.i18n.clone()
    }

    /// Shared focus flag read by the settings window.
    pub fn focus_requested(&self) -> Arc<AtomicBool> {
        self.focus_requested.clone()
    }

    /// Install the tray backend.
    pub fn with_tray(mut self, tray: Box<dyn TrayBackend>) -> Shell {
        self.tray = Some(tray);
        self
    }

    /// Mark this process as launched by the desktop autostart entry.
    ///
    /// Autostart launches never open the settings window, even on a first run.
    pub fn with_launched_by_autostart(mut self, launched: bool) -> Shell {
        self.launched_by_autostart = launched;
        self
    }

    /// Install the shell-owned notifier used for controller effects.
    pub fn with_notifier(mut self, notifier: Box<dyn Notifier>) -> Shell {
        self.notifier = Some(notifier);
        self
    }

    /// Install the autostart callback invoked at startup and after settings.
    pub fn with_autostart<F>(mut self, set: F) -> Shell
    where
        F: Fn(bool) -> Result<(), String> + Send + Sync + 'static,
    {
        self.autostart = Some(Box::new(set));
        self
    }

    /// Install the controller worker handle so shutdown can join it.
    pub fn with_controller_thread(mut self, handle: JoinHandle<()>) -> Shell {
        self.controller_thread = Some(handle);
        self
    }

    /// Install the OSC service and the sender used to rebuild it after a
    /// settings change.
    ///
    /// `service` is `None` when OSC is disabled or its initial bind failed, but
    /// the sender is kept so enabling OSC in the settings window can start the
    /// service without restarting the application.
    pub fn with_osc(mut self, service: Option<OscService>, tx: Sender<OscEvent>) -> Shell {
        self.osc = service;
        self.osc_tx = Some(tx);
        self
    }

    /// Remember an OSC bind failure from startup so [`Shell::run`] can notify
    /// the user once the notifier is installed.
    pub fn with_osc_startup_error(mut self, error: OscError) -> Shell {
        self.osc_startup_error = Some(error);
        self
    }

    /// Install the diagnostics buffer shared with the settings window.
    pub fn with_diagnostics(mut self, diagnostics: Arc<Diagnostics>) -> Shell {
        self.diagnostics = diagnostics;
        self
    }

    /// Run the shell until a quit effect or command stops the event loop.
    pub fn run(mut self) -> ExitCode {
        self.start_background_threads();
        self.apply_autostart(self.config.system.autostart);
        self.refresh_tray_from_snapshot();
        self.notify_pending_osc_startup_error();

        if self.should_open_settings_on_start() {
            self.open_settings();
        }

        self.event_loop();
        self.shutdown();
        ExitCode::SUCCESS
    }

    fn start_background_threads(&mut self) {
        if let Some(actions) = self.ui_actions_rx.take() {
            let _ = spawn_ui_action_bridge(actions, self.commands.clone());
        }
        if let Some(tray_rx) = self.tray_rx.take() {
            self.tray_bridge = Some(spawn_tray_bridge(
                tray_rx,
                self.commands.clone(),
                self.focus_requested.clone(),
            ));
        }
        let _ = spawn_tick(self.commands.clone());
        if let Some(ipc) = self.ipc.take() {
            let _ = spawn_ipc_listener(ipc, self.commands.clone(), self.focus_requested.clone());
        }
    }

    fn event_loop(&mut self) {
        while !self.quit {
            match self.effects_rx.recv() {
                Ok(event) => self.handle_shell_event(event),
                Err(_) => {
                    log::warn!("controller channel closed; stopping the shell");
                    self.quit = true;
                }
            }
        }
    }

    fn handle_shell_event(&mut self, event: ShellEvent) {
        match event {
            ShellEvent::Effects(effects) => self.apply_effects(effects),
            ShellEvent::Snapshot(snapshot) => self.apply_snapshot(snapshot),
        }
    }

    fn apply_effects(&mut self, effects: Vec<SideEffect>) {
        for effect in effects {
            match effect {
                SideEffect::Notify(notification) => self.notify(&notification),
                SideEffect::OscRecord(on) => {
                    if let Some(osc) = &self.osc {
                        osc.set_record(on);
                    }
                }
                SideEffect::Chatbox(message) => {
                    if let Some(osc) = &self.osc {
                        osc.chatbox(&message);
                    }
                }
                // A snapshot follows every effect list.
                SideEffect::SnapshotChanged => {}
                SideEffect::ShowSettings => self.open_settings(),
                SideEffect::OpenFolder(path) => {
                    if let Err(err) = self.paths.open_folder(&path) {
                        let detail = format!("failed to open {}: {err}", path.display());
                        log::warn!("{detail}");
                        self.notify(&Notification::Other(detail));
                    }
                }
                SideEffect::Quit => {
                    self.quit = true;
                    return;
                }
            }
        }
    }

    fn apply_snapshot(&mut self, snapshot: AppSnapshot) {
        *self
            .snapshot
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot.clone();

        let model = {
            let i18n = self
                .i18n
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tray_model(&snapshot, &i18n)
        };
        self.set_tray_model(model);
    }

    fn refresh_tray_from_snapshot(&self) {
        let model = {
            let snapshot = self
                .snapshot
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let i18n = self
                .i18n
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tray_model(&snapshot, &i18n)
        };
        self.set_tray_model(model);
    }

    fn set_tray_model(&self, model: TrayModel) {
        if let Some(tray) = &self.tray {
            tray.set_model(model);
        }
    }

    fn notify(&self, notification: &Notification) {
        match &self.notifier {
            Some(notifier) => notifier.notify(notification),
            None => log::info!("notification without a notifier: {notification:?}"),
        }
    }

    fn apply_autostart(&self, enabled: bool) {
        let Some(set) = &self.autostart else {
            return;
        };

        if let Err(err) = set(enabled) {
            let detail = format!("autostart could not be updated: {err}");
            log::warn!("{detail}");
            self.notify(&Notification::Other(detail));
        }
    }

    fn open_settings(&mut self) {
        let deps = UiDeps {
            snapshot: self.snapshot.clone(),
            actions: self.ui_actions.clone(),
            i18n: self.i18n.clone(),
            focus_requested: self.focus_requested.clone(),
            context: Arc::new(Mutex::new(None)),
            diagnostics: self.diagnostics.clone(),
        };

        log::info!("opening the settings window");
        if let Err(err) = vrc_ui::run_settings_with_config(deps, self.config.clone()) {
            log::warn!("settings window failed: {err}");
        }

        self.reload_config_after_window();
        self.drain_queued_after_window();
    }

    fn reload_config_after_window(&mut self) {
        match Config::load(&config_path(self.paths.as_ref())) {
            Ok(config) => {
                self.config = config;
                let language = resolve_language(self.config.system.language);
                self.i18n
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .set_language(language);
                self.apply_autostart(self.config.system.autostart);
                self.restart_osc_if_changed();
            }
            Err(ConfigError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => log::warn!("failed to reload config after settings: {err}"),
        }

        self.refresh_tray_from_snapshot();
    }

    /// Start, stop, or restart the OSC service after settings changed.
    ///
    /// When only non-port settings changed, the old listener holds the same
    /// port, so it is stopped before the replacement binds. If the new config
    /// cannot bind, the old config is restarted and the failure is reported;
    /// `osc_config` stays old so a later reload retries.
    fn restart_osc_if_changed(&mut self) {
        if self.config.osc == self.osc_config {
            return;
        }

        let Some(tx) = self.osc_tx.clone() else {
            // Test shells do not run an OSC service.
            self.osc_config = self.config.osc.clone();
            return;
        };

        if !self.config.osc.enabled {
            self.stop_osc_service();
            self.osc_config = self.config.osc.clone();
            return;
        }

        let new_config = self.config.osc.clone();
        let old_config = self.osc_config.clone();
        let same_listen_port = new_config.listen_port == old_config.listen_port;

        if same_listen_port && self.osc.is_some() {
            self.stop_osc_service();
            match OscService::start(new_config.clone(), tx.clone()) {
                Ok(service) => {
                    self.osc = Some(service);
                    self.osc_config = new_config;
                }
                Err(err) => {
                    self.notify_osc_error(&err);
                    match OscService::start(old_config.clone(), tx) {
                        Ok(service) => {
                            log::info!("restored the previous OSC configuration");
                            self.osc = Some(service);
                        }
                        Err(restore_err) => {
                            self.notify_osc_error(&restore_err);
                            self.osc = None;
                        }
                    }
                }
            }
            return;
        }

        match OscService::start(new_config.clone(), tx) {
            Ok(service) => {
                if let Some(old) = self.osc.replace(service) {
                    old.shutdown();
                }
                self.osc_config = new_config;
            }
            Err(err) => self.notify_osc_error(&err),
        }
    }

    fn stop_osc_service(&mut self) {
        if let Some(service) = self.osc.take() {
            service.shutdown();
        }
    }

    fn notify_osc_error(&self, err: &OscError) {
        let detail = err.to_string();
        let message = {
            let i18n = self
                .i18n
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            osc_unavailable_message(&i18n, &detail)
        };
        log::warn!("{message}");
        self.notify(&Notification::Other(message));
    }

    /// Notify once about an OSC bind failure during application startup.
    fn notify_pending_osc_startup_error(&mut self) {
        let Some(err) = self.osc_startup_error.take() else {
            return;
        };
        self.notify_osc_error(&err);
    }

    /// Apply effects that queued while the settings window blocked the shell.
    ///
    /// A queued `ShowSettings` effect only meant "focus the open window"; the
    /// window has already closed, so it must not reopen it.
    fn drain_queued_after_window(&mut self) {
        let events: Vec<ShellEvent> = self.effects_rx.try_iter().collect();

        for event in events {
            match event {
                ShellEvent::Effects(effects) => {
                    let effects = effects
                        .into_iter()
                        .filter(|effect| !matches!(effect, SideEffect::ShowSettings))
                        .collect();
                    self.apply_effects(effects);
                    if self.quit {
                        return;
                    }
                }
                ShellEvent::Snapshot(snapshot) => self.apply_snapshot(snapshot),
            }
        }
    }

    fn shutdown(&mut self) {
        self.stop_osc_service();

        if let Some(handle) = self.controller_thread.take() {
            let deadline = Instant::now() + CONTROLLER_SHUTDOWN_TIMEOUT;
            while !handle.is_finished() {
                if Instant::now() >= deadline {
                    log::warn!(
                        "controller thread did not stop within {} seconds",
                        CONTROLLER_SHUTDOWN_TIMEOUT.as_secs()
                    );
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }

            if handle.is_finished() && handle.join().is_err() {
                log::warn!("controller thread panicked during shutdown");
            }
        }

        // Stop the SNI service first so the tray bridge's receiver disconnects.
        self.tray = None;
        if let Some(handle) = self.tray_bridge.take() {
            if handle.join().is_err() {
                log::warn!("tray bridge thread panicked during shutdown");
            }
        }
    }
}

/// Bridge UI actions to controller commands.
///
/// The settings window blocks the shell main thread, so this thread keeps
/// Start/Stop/Save working while the window is open.
fn spawn_ui_action_bridge(
    actions: Receiver<UiAction>,
    commands: Sender<Command>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        for action in actions {
            let command = match action {
                UiAction::Start => Command::Start {
                    origin: StartOrigin::Ui,
                },
                UiAction::Stop => Command::Stop {
                    origin: StopOrigin::Ui,
                },
                UiAction::SaveConfig(config) => Command::SaveConfig(config),
                UiAction::CheckUpdate => Command::CheckUpdate,
                UiAction::ApplyUpdate => Command::ApplyUpdate,
                UiAction::OpenFolder => Command::OpenOutputFolder,
                // eframe closes the window itself.
                UiAction::Close => continue,
            };

            if commands.send(command).is_err() {
                break;
            }
        }
    })
}

/// Map OSC parameter events to controller commands.
///
/// This thread keeps the OSC listener independent of the controller worker and
/// the shell event loop. It exits when the controller or the OSC sender goes
/// away.
pub fn spawn_osc_bridge(events: Receiver<OscEvent>, commands: Sender<Command>) -> JoinHandle<()> {
    thread::spawn(move || {
        for event in events {
            if commands.send(Command::Osc(event)).is_err() {
                break;
            }
        }
    })
}

/// Bridge tray actions to controller commands.
///
/// This thread owns `tray_rx`, so tray Start/Stop/Quit and focus requests keep
/// working while eframe blocks the shell main thread. Focus is set directly
/// because the UI polls it independently of the blocked shell loop.
fn spawn_tray_bridge(
    tray_rx: Receiver<TrayCommand>,
    commands: Sender<Command>,
    focus_requested: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        for command in tray_rx {
            if command == TrayCommand::OpenSettings {
                focus_requested.store(true, Ordering::SeqCst);
            }

            if commands.send(map_tray_command(command)).is_err() {
                break;
            }
        }
    })
}

/// Send `Command::Tick` to the controller at a fixed interval.
fn spawn_tick(commands: Sender<Command>) -> JoinHandle<()> {
    thread::spawn(move || {
        loop {
            thread::sleep(TICK_INTERVAL);
            if commands.send(Command::Tick).is_err() {
                break;
            }
        }
    })
}

/// Poll the single-instance listener and ask the controller to show settings.
fn spawn_ipc_listener(
    ipc: IpcListener,
    commands: Sender<Command>,
    focus_requested: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut last_forwarded = None;

        loop {
            match ipc.recv_blocking(Duration::from_millis(250)) {
                Ok(Some(IpcMessage::ShowSettings)) => {
                    let now = Instant::now();
                    if !should_forward_show(last_forwarded, now) {
                        continue;
                    }
                    last_forwarded = Some(now);
                    focus_requested.store(true, Ordering::SeqCst);
                    if commands.send(Command::ShowSettings).is_err() {
                        break;
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    log::warn!("single-instance listener failed: {err}");
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    })
}

/// Build the localized notification for an OSC startup or restart failure.
pub fn osc_unavailable_message(i18n: &I18n, detail: &str) -> String {
    i18n.tf("notify.osc_unavailable", &[("detail", detail)])
}

/// Resolve the configured UI language against the OS locale.
fn resolve_language(setting: Language) -> Language {
    Language::resolve(setting, sys_locale::get_locale().as_deref())
}

/// Path of the persisted config file inside the platform config directory.
fn config_path(paths: &dyn AppPaths) -> PathBuf {
    paths.config_dir().join(CONFIG_FILE)
}

/// Minimal [`AppPaths`] used by [`Shell::for_test`].
#[derive(Debug, Clone)]
struct TestPaths {
    root: PathBuf,
}

impl TestPaths {
    fn new(root: &Path) -> TestPaths {
        TestPaths {
            root: root.to_path_buf(),
        }
    }
}

impl AppPaths for TestPaths {
    fn config_dir(&self) -> PathBuf {
        self.root.join(".config").join("vrc-stream-recorder")
    }

    fn cache_dir(&self) -> PathBuf {
        self.root.join(".cache").join("vrc-stream-recorder")
    }

    fn runtime_dir(&self) -> PathBuf {
        self.root.to_path_buf()
    }

    fn default_videos_dir(&self) -> PathBuf {
        self.root.join("Videos").join("VRChat")
    }

    fn open_folder(&self, _path: &Path) -> Result<(), vrc_platform::PlatformError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrc_test_support::fake::FakeNotifier;

    fn unused_local_port() -> u16 {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    }

    #[test]
    fn ui_action_bridge_maps_actions_and_ignores_close() {
        let (actions_tx, actions_rx) = unbounded();
        let (commands_tx, commands_rx) = unbounded();
        let handle = spawn_ui_action_bridge(actions_rx, commands_tx);

        actions_tx.send(UiAction::Start).unwrap();
        actions_tx.send(UiAction::Stop).unwrap();
        actions_tx.send(UiAction::OpenFolder).unwrap();
        actions_tx.send(UiAction::CheckUpdate).unwrap();
        actions_tx.send(UiAction::ApplyUpdate).unwrap();
        actions_tx.send(UiAction::Close).unwrap();
        actions_tx
            .send(UiAction::SaveConfig(Config::default()))
            .unwrap();
        drop(actions_tx);

        handle.join().unwrap();
        assert_eq!(
            commands_rx.try_iter().collect::<Vec<_>>(),
            vec![
                Command::Start {
                    origin: StartOrigin::Ui
                },
                Command::Stop {
                    origin: StopOrigin::Ui
                },
                Command::OpenOutputFolder,
                Command::CheckUpdate,
                Command::ApplyUpdate,
                Command::SaveConfig(Config::default()),
            ]
        );
    }

    #[test]
    fn tray_bridge_focuses_and_forwards_show_settings() {
        let (tray_tx, tray_rx) = unbounded();
        let (commands_tx, commands_rx) = unbounded();
        let focus = Arc::new(AtomicBool::new(false));
        let handle = spawn_tray_bridge(tray_rx, commands_tx, focus.clone());

        tray_tx.send(TrayCommand::OpenSettings).unwrap();
        assert_eq!(
            commands_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Command::ShowSettings
        );
        assert!(
            focus.load(Ordering::SeqCst),
            "the tray bridge must set the focus flag for OpenSettings"
        );

        drop(tray_tx);
        handle.join().unwrap();
    }

    #[test]
    fn tray_bridge_forwards_start_stop_and_quit_with_tray_origin() {
        let (tray_tx, tray_rx) = unbounded();
        let (commands_tx, commands_rx) = unbounded();
        let focus = Arc::new(AtomicBool::new(false));
        let handle = spawn_tray_bridge(tray_rx, commands_tx, focus.clone());

        for (tray, expected) in [
            (
                TrayCommand::Start,
                Command::Start {
                    origin: StartOrigin::Tray,
                },
            ),
            (
                TrayCommand::Stop,
                Command::Stop {
                    origin: StopOrigin::Tray,
                },
            ),
            (TrayCommand::Quit, Command::Quit),
        ] {
            tray_tx.send(tray).unwrap();
            assert_eq!(
                commands_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
                expected
            );
        }

        assert!(
            !focus.load(Ordering::SeqCst),
            "non-settings tray commands must not request focus"
        );
        drop(tray_tx);
        handle.join().unwrap();
    }

    #[test]
    fn osc_bridge_maps_events_to_commands() {
        let (osc_tx, osc_rx) = unbounded();
        let (commands_tx, commands_rx) = unbounded();
        let handle = spawn_osc_bridge(osc_rx, commands_tx);

        osc_tx.send(OscEvent::Record(true)).unwrap();
        osc_tx.send(OscEvent::Mic(false)).unwrap();
        osc_tx.send(OscEvent::VrchatAudio(false)).unwrap();
        drop(osc_tx);

        handle.join().unwrap();
        assert_eq!(
            commands_rx.try_iter().collect::<Vec<_>>(),
            vec![
                Command::Osc(OscEvent::Record(true)),
                Command::Osc(OscEvent::Mic(false)),
                Command::Osc(OscEvent::VrchatAudio(false)),
            ]
        );
    }

    #[test]
    fn osc_service_restarts_and_keeps_the_old_service_on_bind_failure() {
        let dir = tempfile::tempdir().unwrap();
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let (osc_tx, _osc_rx) = unbounded();
        let mut shell = Shell::for_test(dir.path(), false).with_osc(None, osc_tx);
        let listen_port = unused_local_port();

        let disabled = OscConfig {
            enabled: false,
            listen_port,
            vrchat_input_port: receiver.local_addr().unwrap().port(),
            chatbox: false,
            ..OscConfig::default()
        };
        shell.osc_config = disabled.clone();

        let mut enabled = disabled.clone();
        enabled.enabled = true;
        shell.config.osc = enabled.clone();
        shell.restart_osc_if_changed();
        assert!(shell.osc.is_some(), "enabling OSC must start the service");
        assert_eq!(shell.osc.as_ref().unwrap().local_addr().port(), listen_port);

        // A non-port change must restart the listener on the same concrete
        // port, proving the old listener released it first.
        enabled.chatbox = true;
        shell.config.osc = enabled.clone();
        shell.restart_osc_if_changed();
        assert!(shell.osc.is_some());
        assert_eq!(
            shell.osc.as_ref().unwrap().local_addr().port(),
            listen_port,
            "the restarted listener must reuse the configured port"
        );
        shell.osc.as_ref().unwrap().chatbox("restarted");
        let mut buffer = [0_u8; 1024];
        let (len, _) = receiver.recv_from(&mut buffer).unwrap();
        assert!(len > 0, "the restarted service must still send write-back");

        // A conflicting listen port must leave the previous service running.
        let old_port = shell.osc.as_ref().unwrap().local_addr().port();
        let blocker = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut conflicting = shell.config.osc.clone();
        conflicting.listen_port = blocker.local_addr().unwrap().port();
        shell.config.osc = conflicting;
        shell.restart_osc_if_changed();
        assert_eq!(
            shell
                .osc
                .as_ref()
                .map(|service| service.local_addr().port()),
            Some(old_port),
            "a failed restart must keep the old service"
        );
        assert_eq!(shell.osc_config, enabled);

        shell.config.osc.enabled = false;
        shell.restart_osc_if_changed();
        assert!(shell.osc.is_none(), "disabling OSC must stop the service");

        shell.shutdown();
    }

    #[test]
    fn osc_startup_error_notifies_the_user_from_run() {
        let dir = tempfile::tempdir().unwrap();
        let notifier = FakeNotifier::default();
        let error = OscError::Bind {
            port: 9001,
            source: std::io::Error::new(std::io::ErrorKind::AddrInUse, "address in use"),
        };

        // The autostart flag suppresses the first-run settings window; the
        // test shell's effects channel is already closed, so `run` exits the
        // event loop immediately after applying startup notifications.
        let shell = Shell::for_test(dir.path(), true)
            .with_notifier(Box::new(notifier.clone()))
            .with_osc_startup_error(error);
        let _ = shell.run();

        let notifications = notifier.notifications();
        assert_eq!(notifications.len(), 1);
        let Notification::Other(message) = &notifications[0] else {
            panic!("expected an OSC notification, got {:?}", notifications[0]);
        };
        assert!(
            message.starts_with("OSC is unavailable:"),
            "the user-facing message must be localized, got {message:?}"
        );
    }

    #[test]
    fn osc_unavailable_message_is_localized() {
        let detail = "bind failed";
        assert_eq!(
            osc_unavailable_message(&I18n::new(Language::En), detail),
            "OSC is unavailable: bind failed"
        );
        assert_eq!(
            osc_unavailable_message(&I18n::new(Language::Ja), detail),
            "OSC を利用できません（bind failed）"
        );
    }
}

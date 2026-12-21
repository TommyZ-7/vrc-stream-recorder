// SPDX-License-Identifier: GPL-3.0-or-later

//! Headless recording daemon runtime and IPC event bridge.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use vrc_core::config::{Config, ConfigError, Language, OscConfig};
use vrc_core::i18n::I18n;
use vrc_core::state::AppSnapshot;
use vrc_diagnostics::Diagnostics;
use vrc_ipc::{
    ClientId, CommandError, CommandOutcome, DaemonCommand, FrameListener, PROTOCOL_VERSION,
    ServerEvent, StateFrame,
};
use vrc_osc::{OscError, OscEvent, OscInitialState, OscService};
use vrc_platform::AppPaths;
use vrc_platform::audio::{Notification, Notifier};
use vrc_platform::tray::{TrayBackend, TrayCommand};

use crate::commands::{Command, StartOrigin, StopOrigin};
use crate::controller::{
    Controller, ControllerDeps, ControllerInput, SaveConfigOutcome, SideEffect,
};
use crate::daemon::ipc_bridge::IpcBridge;
use crate::daemon::settings_launcher::SettingsLauncher;
use crate::immediate::{SignalWatcher, spawn_signal_watcher};
use crate::update::GuiRegistry;
use crate::shell::{
    ShellEvent, SharedOsc, map_tray_command, osc_unavailable_message,
    partition_effects, spawn_remote_dispatcher_with_stop, spawn_tray_watcher,
};

const CONFIG_FILE: &str = "config.toml";
const TICK_INTERVAL: Duration = Duration::from_millis(250);
const EVENT_LOOP_MAX_WAIT: Duration = Duration::from_millis(250);
const CONTROLLER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
const REMOTE_DISPATCHER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const TRAY_WATCH_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);
const OSC_RETRY_INITIAL: Duration = Duration::from_secs(1);
const OSC_RETRY_MAX: Duration = Duration::from_secs(30);

/// Callback applying the configured autostart state.
pub type AutostartFn = Box<dyn Fn(bool) -> Result<(), String> + Send + Sync>;

/// Everything the headless daemon runtime needs from the platform layer.
pub struct DaemonParts {
    /// Controller dependencies (platform inputs, engine, update backend).
    pub controller_deps: ControllerDeps,
    /// Application paths. May be a separate handle to the same directories as
    /// the one inside `controller_deps`.
    pub paths: Box<dyn AppPaths>,
    /// In-memory diagnostics ring buffer owned by the daemon.
    pub diagnostics: Arc<Diagnostics>,
    /// Shared language/locale handle used by tray labels and notifications.
    pub i18n: Arc<RwLock<I18n>>,
    /// Optional tray backend.
    pub tray: Option<Box<dyn TrayBackend>>,
    /// Tray command receiver paired with the tray backend.
    pub tray_rx: Receiver<TrayCommand>,
    /// Notification sink shared by remote effects and daemon errors.
    pub notifier: Option<Arc<dyn Notifier>>,
    /// Autostart persistence callback.
    pub autostart: Option<AutostartFn>,
    /// Asynchronous settings GUI launcher.
    pub settings_launcher: Arc<dyn SettingsLauncher>,
    /// Bound daemon endpoint; `None` continues headless without GUI IPC.
    pub listener: Option<FrameListener>,
    /// Initial OSC listener, if its bind succeeded.
    pub osc_service: Option<OscService>,
    /// OSC event sender used by the current/restarted listeners.
    pub osc_tx: Sender<OscEvent>,
    /// OSC event receiver bridged to the controller.
    pub osc_rx: Receiver<OscEvent>,
    /// Initial OSC bind failure to report once.
    pub osc_startup_error: Option<OscError>,
    /// Install OS termination/session handlers (disabled by in-process tests).
    pub install_signal_handlers: bool,
    /// Connected settings-GUI PID registry shared with the updater.
    pub gui_registry: GuiRegistry,
}

enum BackgroundEvent {
    Tray(TrayCommand),
    SettingsLaunchFailed(String),
}

enum Wake {
    Controller(Result<ShellEvent, crossbeam_channel::RecvError>),
    Server(Result<ServerEvent, crossbeam_channel::RecvError>),
    Background(Result<BackgroundEvent, crossbeam_channel::RecvError>),
    Tick,
}

/// Run a full daemon lifecycle until Quit.
pub fn run(parts: DaemonParts) -> ExitCode {
    let mut runtime = DaemonRuntime::new(parts);
    runtime.start();
    runtime.event_loop();
    runtime.shutdown();
    ExitCode::SUCCESS
}

struct DaemonRuntime {
    config: Config,
    paths: Box<dyn AppPaths>,
    snapshot: Arc<RwLock<AppSnapshot>>,
    i18n: Arc<RwLock<I18n>>,
    diagnostics: Arc<Diagnostics>,
    bridge: IpcBridge,
    command_tx: Sender<Command>,
    input_tx: Sender<ControllerInput>,
    controller_thread: Option<JoinHandle<()>>,
    controller_events_rx: Receiver<ShellEvent>,
    remote_stop: Arc<AtomicBool>,
    remote_thread: Option<JoinHandle<()>>,
    osc: SharedOsc,
    osc_tx: Sender<OscEvent>,
    osc_config: OscConfig,
    osc_startup_error: Option<OscError>,
    osc_retry_at: Option<Instant>,
    osc_retry_delay: Duration,
    notifier: Option<Arc<dyn Notifier>>,
    autostart: Option<AutostartFn>,
    tray_wake: Option<Sender<()>>,
    tray_watcher: Option<JoinHandle<()>>,
    tray_watch_stop: Arc<AtomicBool>,
    tray_forward_stop: Arc<AtomicBool>,
    osc_bridge_stop: Arc<AtomicBool>,
    launcher_stop: Arc<AtomicBool>,
    launcher_keepalive: Option<Sender<()>>,
    bg_rx: Receiver<BackgroundEvent>,
    _bg_keepalive: Sender<BackgroundEvent>,
    config_revision: u64,
    first_run: bool,
    quit: bool,
    immediate_watcher: Option<SignalWatcher>,
    signal_thread: Option<JoinHandle<()>>,
    gui_registry: GuiRegistry,
}

impl DaemonRuntime {
    fn new(parts: DaemonParts) -> Self {
        let DaemonParts {
            controller_deps,
            paths,
            diagnostics,
            i18n,
            tray,
            tray_rx,
            notifier,
            autostart,
            settings_launcher,
            listener,
            osc_service,
            osc_tx,
            osc_rx,
            osc_startup_error,
            install_signal_handlers,
            gui_registry,
        } = parts;

        let config = controller_deps.config.clone();
        let video = controller_deps.video.clone();
        let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));
        {
            let language = resolve_language(config.system.language);
            i18n.write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .set_language(language);
        }
        let first_run = !config_path(paths.as_ref()).exists();
        let bridge = IpcBridge::new(listener, PROTOCOL_VERSION);

        let (input_tx, input_rx) = unbounded::<ControllerInput>();
        let (command_tx, command_rx) = unbounded::<Command>();
        let bridge_input = input_tx.clone();
        let _command_bridge = thread::Builder::new()
            .name("daemon-command-bridge".to_owned())
            .spawn(move || {
                for command in command_rx {
                    if bridge_input
                        .send(ControllerInput::Command(command))
                        .is_err()
                    {
                        break;
                    }
                }
            });
        let tick_input = input_tx.clone();
        let _tick = thread::Builder::new()
            .name("daemon-tick".to_owned())
            .spawn(move || {
                loop {
                    thread::sleep(TICK_INTERVAL);
                    if tick_input
                        .send(ControllerInput::Command(Command::Tick))
                        .is_err()
                    {
                        break;
                    }
                }
            });

        let (controller_events_tx, controller_events_rx) = unbounded::<ShellEvent>();
        let (remote_tx, remote_rx) = unbounded::<Vec<SideEffect>>();
        let remote_stop = Arc::new(AtomicBool::new(false));
        let osc = crate::shell::shared_osc(osc_service);
        let remote_thread = Some(spawn_remote_dispatcher_with_stop(
            remote_rx,
            notifier.clone(),
            osc.clone(),
            remote_stop.clone(),
        ));

        let controller = Controller::new(controller_deps);
        let controller_thread = Some(spawn_controller_input_worker(
            controller,
            input_rx,
            controller_events_tx,
            snapshot.clone(),
            remote_tx,
        ));

        let osc_bridge_stop = Arc::new(AtomicBool::new(false));
        let osc_bridge_input = input_tx.clone();
        let osc_bridge_stop_thread = osc_bridge_stop.clone();
        let _osc_bridge = thread::Builder::new()
            .name("daemon-osc-bridge".to_owned())
            .spawn(move || {
                loop {
                    match osc_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(event) => {
                            if osc_bridge_input
                                .send(ControllerInput::Command(Command::Osc(event)))
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    if osc_bridge_stop_thread.load(Ordering::SeqCst) {
                        break;
                    }
                }
            });

        let (tray_wake, tray_watcher, tray_watch_stop) = match tray {
            Some(tray) => {
                let tray_backend: Arc<dyn TrayBackend> = Arc::from(tray);
                let stop = Arc::new(AtomicBool::new(false));
                let (wake, handle) = spawn_tray_watcher(
                    tray_backend,
                    snapshot.clone(),
                    i18n.clone(),
                    stop.clone(),
                );
                (Some(wake), Some(handle), stop)
            }
            None => (
                None,
                None,
                Arc::new(AtomicBool::new(true)),
            ),
        };

        let (bg_tx, bg_rx) = bounded::<BackgroundEvent>(64);
        let bg_keepalive = bg_tx.clone();

        let tray_forward_stop = Arc::new(AtomicBool::new(false));
        let tray_forward_stop_thread = tray_forward_stop.clone();
        let tray_bg = bg_tx.clone();
        let _tray_forward = thread::Builder::new()
            .name("daemon-tray-bridge".to_owned())
            .spawn(move || {
                loop {
                    match tray_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(command) => {
                            if tray_bg.send(BackgroundEvent::Tray(command)).is_err() {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    if tray_forward_stop_thread.load(Ordering::SeqCst) {
                        break;
                    }
                }
            });

        let (launcher_tx, launcher_rx) = bounded::<()>(8);
        let launcher_stop = Arc::new(AtomicBool::new(false));
        let launcher_stop_thread = launcher_stop.clone();
        let launcher_bg = bg_tx.clone();
        let _launcher = thread::Builder::new()
            .name("daemon-settings-launcher".to_owned())
            .spawn(move || {
                loop {
                    match launcher_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(()) => {
                            if let Err(err) = settings_launcher.open_settings() {
                                let _ = launcher_bg
                                    .send(BackgroundEvent::SettingsLaunchFailed(err));
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    if launcher_stop_thread.load(Ordering::SeqCst) {
                        break;
                    }
                }
            });
        // Keep `launcher_tx` inside the runtime so the worker exists for the
        // lifetime of the event loop.
        let _launcher_keepalive = launcher_tx;

        let immediate_watcher = Some(spawn_signal_watcher(video, command_tx.clone()));

        let signal_thread = if install_signal_handlers {
            spawn_signal_thread(command_tx.clone())
        } else {
            None
        };

        let mut runtime = Self {
            osc_config: config.osc.clone(),
            osc_startup_error,
            config,
            paths,
            snapshot,
            i18n,
            diagnostics,
            bridge,
            command_tx,
            input_tx,
            controller_thread,
            controller_events_rx,
            remote_stop,
            remote_thread,
            osc,
            osc_tx,
            osc_retry_at: None,
            osc_retry_delay: OSC_RETRY_INITIAL,
            notifier,
            autostart,
            tray_wake,
            tray_watcher,
            tray_watch_stop,
            tray_forward_stop,
            osc_bridge_stop,
            launcher_stop,
            launcher_keepalive: None,
            bg_rx,
            _bg_keepalive: bg_keepalive,
            config_revision: 0,
            first_run,
            quit: false,
            immediate_watcher,
            signal_thread,
            gui_registry,
        };
        // Keep launcher sender alive without adding a warning-prone field.
        runtime.launcher_keepalive = Some(_launcher_keepalive);
        runtime
    }

    fn start(&mut self) {
        let autostart = self.config.system.autostart;
        self.apply_autostart(autostart);
        self.refresh_tray();
        self.notify_pending_osc_startup_error();
        self.schedule_osc_retry_if_unavailable(Instant::now());
    }

    fn event_loop(&mut self) {
        let controller_rx = self.controller_events_rx.clone();
        let server_rx = self.bridge.events().clone();
        let bg_rx = self.bg_rx.clone();

        while !self.quit {
            let timeout = self
                .osc_retry_at
                .map(|at| at.saturating_duration_since(Instant::now()))
                .unwrap_or(EVENT_LOOP_MAX_WAIT)
                .min(EVENT_LOOP_MAX_WAIT)
                .max(Duration::from_millis(1));
            let wake = crossbeam_channel::select! {
                recv(controller_rx) -> event => Wake::Controller(event),
                recv(server_rx) -> event => Wake::Server(event),
                recv(bg_rx) -> event => Wake::Background(event),
                recv(crossbeam_channel::after(timeout)) -> _ => Wake::Tick,
            };

            match wake {
                Wake::Controller(Ok(event)) => self.handle_controller_event(event),
                Wake::Controller(Err(_)) => {
                    if !self.quit {
                        log::warn!("controller event channel closed; stopping the daemon");
                        self.quit = true;
                    }
                }
                Wake::Server(Ok(event)) => self.handle_server_event(event),
                Wake::Server(Err(_)) => {}
                Wake::Background(Ok(event)) => self.handle_background_event(event),
                Wake::Background(Err(_)) => {}
                Wake::Tick => {}
            }
            if !self.quit {
                self.retry_osc_if_needed(Instant::now());
            }
        }
    }

    fn handle_controller_event(&mut self, event: ShellEvent) {
        match event {
            ShellEvent::Effects(effects) => self.apply_effects(effects),
            ShellEvent::Snapshot(_) => {
                self.refresh_tray();
                self.broadcast_state();
            }
        }
    }

    fn apply_effects(&mut self, effects: Vec<SideEffect>) {
        for effect in effects {
            match effect {
                SideEffect::Notify(_) | SideEffect::OscRecord(_) => {
                    log::debug!("daemon ignored a remote effect on the main loop: {effect:?}");
                }
                SideEffect::ConfigSaved => {
                    self.reload_config();
                    self.broadcast_state();
                }
                SideEffect::SnapshotChanged => self.refresh_tray(),
                SideEffect::ShowSettings => self.request_settings_launch(),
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
                SideEffect::ConfigSaveFinished { request_id, outcome } => {
                    self.finish_save(request_id, outcome);
                }
            }
        }
    }

    fn handle_server_event(&mut self, event: ServerEvent) {
        match event {
            ServerEvent::Connected { client, pid } => {
                self.bridge.on_connected(client, pid);
                self.gui_registry.register(pid);
                self.on_client_connected(client);
            }
            ServerEvent::Disconnected(client) => {
                if let Some(pid) = self.bridge.on_disconnected(client) {
                    self.gui_registry.unregister(pid);
                }
            }
            ServerEvent::Diagnostics { client, request_id } => {
                let text = self.diagnostics.snapshot();
                self.bridge.send_diagnostics(client, request_id, &text);
            }
            ServerEvent::Command {
                client,
                request_id,
                command,
            } => self.handle_daemon_command(client, request_id, command),
        }
    }

    fn on_client_connected(&mut self, client: ClientId) {
        let path = config_path(self.paths.as_ref());
        if self.first_run {
            if path.exists() {
                self.first_run = false;
            } else {
                match self.config.save_atomic(&path) {
                    Ok(()) => {
                        self.first_run = false;
                        self.config_revision = self.config_revision.wrapping_add(1);
                        log::info!(
                            "first settings GUI connection wrote the initial config: {}",
                            path.display()
                        );
                        self.broadcast_state();
                        return;
                    }
                    Err(err) => {
                        let detail = format!("failed to write the initial config: {err}");
                        log::warn!("{detail}");
                        self.notify(&Notification::Other(detail));
                    }
                }
            }
        }
        self.bridge.send_state(client, self.state_frame());
    }

    fn handle_daemon_command(
        &mut self,
        client: ClientId,
        request_id: u64,
        command: DaemonCommand,
    ) {
        let immediate = match command {
            DaemonCommand::Start => {
                self.submit_command(Command::Start {
                    origin: StartOrigin::Ui,
                });
                true
            }
            DaemonCommand::Stop => {
                self.submit_command(Command::Stop {
                    origin: StopOrigin::Ui,
                });
                true
            }
            DaemonCommand::SaveConfig { config } => {
                let internal_id = self.bridge.remember_save(client, request_id);
                if self
                    .input_tx
                    .send(ControllerInput::SaveConfig {
                        request_id: internal_id,
                        config,
                    })
                    .is_err()
                {
                    let _ = self.bridge.complete_save(internal_id);
                    self.bridge.respond(
                        client,
                        request_id,
                        Err(CommandError::Rejected(
                            "controller is unavailable".to_owned(),
                        )),
                    );
                }
                false
            }
            DaemonCommand::OpenFolder => {
                self.submit_command(Command::OpenOutputFolder);
                true
            }
            DaemonCommand::CheckUpdate => {
                self.submit_command(Command::CheckUpdate);
                true
            }
            DaemonCommand::ApplyUpdate => {
                self.submit_command(Command::ApplyUpdate);
                true
            }
            DaemonCommand::Quit => {
                self.submit_command(Command::Quit);
                true
            }
        };
        if immediate {
            self.bridge.respond(client, request_id, Ok(CommandOutcome::Completed));
        }
    }

    fn submit_command(&self, command: Command) {
        if self.input_tx.send(ControllerInput::Command(command)).is_err() {
            log::warn!("controller input channel is unavailable");
        }
    }

    fn finish_save(&mut self, internal_id: u64, outcome: SaveConfigOutcome) {
        let Some((client, request_id)) = self.bridge.complete_save(internal_id) else {
            log::debug!("config save completion had no waiting client");
            return;
        };
        let result = match outcome {
            SaveConfigOutcome::Saved(_config) => Ok(CommandOutcome::ConfigSaved {
                revision: self.config_revision,
            }),
            SaveConfigOutcome::Rejected(errors) => Err(CommandError::InvalidConfig(errors)),
            SaveConfigOutcome::WriteFailed(message) => Err(CommandError::SaveFailed(message)),
        };
        self.bridge.respond(client, request_id, result);
    }

    fn handle_background_event(&mut self, event: BackgroundEvent) {
        match event {
            BackgroundEvent::Tray(TrayCommand::OpenSettings) => self.request_settings_launch(),
            BackgroundEvent::Tray(command) => {
                let mapped = map_tray_command(command);
                if self
                    .command_tx
                    .send(mapped)
                    .is_err()
                {
                    log::warn!("failed to forward a tray command to the controller");
                }
            }
            BackgroundEvent::SettingsLaunchFailed(err) => {
                log::warn!("settings window launch failed: {err}");
                self.notify(&Notification::Other(format!(
                    "settings window launch failed: {err}"
                )));
            }
        }
    }

    fn request_settings_launch(&self) {
        if let Err(err) = self.bridge_launch_sender().try_send(()) {
            log::debug!("settings launch request coalesced or unavailable: {err}");
        }
    }

    fn bridge_launch_sender(&self) -> &Sender<()> {
        // Launcher sender is kept alive via `launcher_keepalive`; see below.
        self.launcher_keepalive
            .as_ref()
            .expect("daemon runtime always owns the launcher sender")
    }

    fn state_frame(&self) -> StateFrame {
        let snapshot = self
            .snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        StateFrame {
            snapshot,
            config: self.config.clone(),
            config_revision: self.config_revision,
        }
    }

    fn broadcast_state(&self) {
        self.bridge.broadcast_state(self.state_frame());
    }

    fn refresh_tray(&self) {
        if let Some(wake) = &self.tray_wake {
            let _ = wake.try_send(());
        }
    }

    fn notify(&self, notification: &Notification) {
        if let Some(notifier) = &self.notifier {
            notifier.notify(notification);
        } else {
            log::info!("notification without a notifier: {notification:?}");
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

    /// Reload the daemon's config copy and derived services after an accepted
    /// config change. Increments the published revision on success.
    fn reload_config(&mut self) -> bool {
        let path = config_path(self.paths.as_ref());
        match Config::load(&path) {
            Ok(config) => {
                let autostart_changed = self.config.system.autostart != config.system.autostart;
                self.config = config;
                let language = resolve_language(self.config.system.language);
                self.i18n
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .set_language(language);
                if autostart_changed {
                    self.apply_autostart(self.config.system.autostart);
                }
                self.restart_osc_if_changed();
                self.config_revision = self.config_revision.wrapping_add(1);
                self.refresh_tray();
                true
            }
            Err(ConfigError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => {
                log::warn!("failed to reload config: {err}");
                false
            }
        }
    }

    fn current_osc(&self) -> Option<Arc<OscService>> {
        self.osc
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn replace_osc(&self, service: Option<OscService>) -> Option<Arc<OscService>> {
        let mut slot = self
            .osc
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::replace(&mut *slot, service.map(Arc::new))
    }

    fn osc_initial_state(&self) -> OscInitialState {
        let snapshot = self
            .snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        OscInitialState::current(
            snapshot.state.is_recording(),
            snapshot.audio_mic_enabled,
            snapshot.audio_vrchat_enabled,
            snapshot.audio_vrchat_system_audio,
            snapshot.immediate_mode,
        )
    }

    fn start_osc(&self, config: OscConfig) -> Result<OscService, OscError> {
        OscService::start_for_restart(config, self.osc_tx.clone(), self.osc_initial_state())
    }

    fn stop_osc_service(&mut self) {
        if let Some(service) = self.replace_osc(None) {
            service.shutdown();
        }
    }

    fn restart_osc_if_changed(&mut self) {
        if self.config.osc == self.osc_config {
            return;
        }
        if !self.config.osc.enabled {
            if self.snapshot_recording() {
                if let Some(service) = self.current_osc() {
                    service.set_record(false);
                }
            }
            self.stop_osc_service();
            self.osc_config = self.config.osc.clone();
            self.osc_retry_at = None;
            return;
        }

        let new_config = self.config.osc.clone();
        let old_config = self.osc_config.clone();
        let same_listen_port = new_config.listen_port == old_config.listen_port;
        if same_listen_port && self.current_osc().is_some() {
            self.stop_osc_service();
            match self.start_osc(new_config.clone()) {
                Ok(service) => {
                    self.replace_osc(Some(service));
                    self.osc_config = new_config;
                    self.clear_osc_retry();
                }
                Err(err) => {
                    self.notify_osc_error(&err);
                    match self.start_osc(old_config) {
                        Ok(service) => {
                            self.replace_osc(Some(service));
                        }
                        Err(restore_err) => {
                            self.notify_osc_error(&restore_err);
                            self.replace_osc(None);
                        }
                    }
                    self.schedule_osc_retry(Instant::now());
                }
            }
            return;
        }

        match self.start_osc(new_config.clone()) {
            Ok(service) => {
                if let Some(old) = self.replace_osc(Some(service)) {
                    old.shutdown();
                }
                self.osc_config = new_config;
                self.clear_osc_retry();
            }
            Err(err) => {
                self.notify_osc_error(&err);
                self.schedule_osc_retry(Instant::now());
            }
        }
    }

    fn snapshot_recording(&self) -> bool {
        self.snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .state
            .is_recording()
    }

    fn schedule_osc_retry_if_unavailable(&mut self, now: Instant) {
        if !self.config.osc.enabled {
            return;
        }
        let pending_config = self.config.osc != self.osc_config;
        if (self.current_osc().is_none() || pending_config) && self.osc_retry_at.is_none() {
            self.osc_retry_at = Some(now + self.osc_retry_delay);
        }
    }

    fn schedule_osc_retry(&mut self, now: Instant) {
        if !self.config.osc.enabled {
            self.osc_retry_at = None;
            return;
        }
        self.osc_retry_at = Some(now + self.osc_retry_delay);
        self.osc_retry_delay = (self.osc_retry_delay * 2).min(OSC_RETRY_MAX);
    }

    fn clear_osc_retry(&mut self) {
        self.osc_retry_at = None;
        self.osc_retry_delay = OSC_RETRY_INITIAL;
    }

    fn retry_osc_if_needed(&mut self, now: Instant) {
        if !self.config.osc.enabled {
            self.osc_retry_at = None;
            return;
        }
        if self.current_osc().is_some() && self.config.osc == self.osc_config {
            self.clear_osc_retry();
            return;
        }
        if !self.osc_retry_at.is_some_and(|at| now >= at) {
            return;
        }
        let config = self.config.osc.clone();
        match self.start_osc(config.clone()) {
            Ok(service) => {
                if let Some(old) = self.replace_osc(Some(service)) {
                    old.shutdown();
                }
                self.osc_config = config;
                self.clear_osc_retry();
            }
            Err(err) => {
                log::debug!("OSC retry failed: {err}");
                self.schedule_osc_retry(now);
            }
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

    fn notify_pending_osc_startup_error(&mut self) {
        let Some(err) = self.osc_startup_error.take() else {
            return;
        };
        self.notify_osc_error(&err);
    }

    fn shutdown(&mut self) {
        self.bridge.broadcast_shutdown();

        if let Some(handle) = self.controller_thread.take() {
            wait_for_thread(handle, CONTROLLER_SHUTDOWN_TIMEOUT, "controller");
        }
        self.remote_stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.remote_thread.take() {
            wait_for_thread(handle, REMOTE_DISPATCHER_SHUTDOWN_TIMEOUT, "remote dispatcher");
        }
        self.stop_osc_service();
        self.tray_watch_stop.store(true, Ordering::SeqCst);
        self.tray_wake = None;
        if let Some(handle) = self.tray_watcher.take() {
            wait_for_thread(handle, TRAY_WATCH_SHUTDOWN_TIMEOUT, "tray watcher");
        }
        self.tray_forward_stop.store(true, Ordering::SeqCst);
        self.osc_bridge_stop.store(true, Ordering::SeqCst);
        self.launcher_stop.store(true, Ordering::SeqCst);
        self.immediate_watcher = None;
        if let Some(handle) = self.signal_thread.take() {
            // Signal threads block in the OS signal iterator; detach rather
            // than wait indefinitely. The process is exiting.
            drop(handle);
        }
    }
}

/// Wait for a thread to finish within `timeout`, then join or detach.
fn wait_for_thread(handle: JoinHandle<()>, timeout: Duration, name: &str) {
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if handle.is_finished() {
        if handle.join().is_err() {
            log::warn!("{name} thread panicked during shutdown");
        }
    } else {
        log::warn!("{name} thread did not stop within {timeout:?}; detaching it");
    }
}

fn spawn_controller_input_worker(
    mut controller: Controller,
    inputs: Receiver<ControllerInput>,
    events: Sender<ShellEvent>,
    snapshot: Arc<RwLock<AppSnapshot>>,
    remote_tx: Sender<Vec<SideEffect>>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("daemon-controller".to_owned())
        .spawn(move || {
            while let Ok(input) = inputs.recv() {
                if let ControllerInput::Command(command) = &input {
                    if let Some(provisional) = controller.provisional_snapshot(command) {
                        publish_snapshot(&snapshot, &events, provisional);
                    }
                }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    controller.handle_input(input)
                }));
                let effects = match result {
                    Ok(effects) => effects,
                    Err(payload) => {
                        let detail = if let Some(message) = payload.downcast_ref::<&str>() {
                            (*message).to_owned()
                        } else if let Some(message) = payload.downcast_ref::<String>() {
                            message.clone()
                        } else {
                            "non-string panic payload".to_owned()
                        };
                        log::error!("controller worker panicked: {detail}");
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            controller.handle(Command::Quit)
                        }));
                        let _ = remote_tx.send(vec![
                            SideEffect::Notify(Notification::Other(
                                "controller worker panicked".to_owned(),
                            )),
                            SideEffect::OscRecord(false),
                        ]);
                        let updated = controller.snapshot();
                        store_snapshot(&snapshot, &updated);
                        let _ = events.send(ShellEvent::Effects(vec![SideEffect::Quit]));
                        let _ = events.send(ShellEvent::Snapshot(updated));
                        break;
                    }
                };

                let quit = effects
                    .iter()
                    .any(|effect| matches!(effect, SideEffect::Quit));
                let had_effects = !effects.is_empty();
                let (local, remote) = partition_effects(effects);
                if !remote.is_empty() && remote_tx.send(remote).is_err() {
                    log::warn!("remote effects channel closed; dropping effects");
                }
                let updated = controller.snapshot();
                let changed = store_snapshot(&snapshot, &updated);
                if !local.is_empty() {
                    let _ = events.send(ShellEvent::Effects(local));
                }
                if changed || had_effects {
                    let _ = events.send(ShellEvent::Snapshot(updated));
                }
                if quit {
                    break;
                }
            }
        })
        .expect("failed to spawn the controller worker")
}

fn store_snapshot(snapshot: &Arc<RwLock<AppSnapshot>>, updated: &AppSnapshot) -> bool {
    let mut shared = snapshot
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *shared == *updated {
        return false;
    }
    *shared = updated.clone();
    true
}

fn publish_snapshot(
    snapshot: &Arc<RwLock<AppSnapshot>>,
    events: &Sender<ShellEvent>,
    updated: AppSnapshot,
) {
    store_snapshot(snapshot, &updated);
    let _ = events.send(ShellEvent::Snapshot(updated));
}

fn resolve_language(setting: Language) -> Language {
    Language::resolve(setting, sys_locale::get_locale().as_deref())
}

fn config_path(paths: &dyn AppPaths) -> PathBuf {
    paths.config_dir().join(CONFIG_FILE)
}

#[cfg(target_os = "linux")]
fn spawn_signal_thread(commands: Sender<Command>) -> Option<JoinHandle<()>> {
    Some(crate::platform_linux::spawn_daemon_signal_bridge(commands))
}

#[cfg(target_os = "windows")]
fn spawn_signal_thread(commands: Sender<Command>) -> Option<JoinHandle<()>> {
    crate::platform_windows::spawn_daemon_signal_bridge(commands)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn spawn_signal_thread(_commands: Sender<Command>) -> Option<JoinHandle<()>> {
    None
}

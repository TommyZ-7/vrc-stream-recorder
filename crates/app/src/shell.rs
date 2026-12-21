// SPDX-License-Identifier: GPL-3.0-or-later

//! Application shell: owns the tray, notifications, settings window, single
//! instance IPC, autostart, and the controller worker thread.
//!
//! The controller runs on a worker thread and publishes [`ShellEvent`]s on an
//! unbounded channel. The shell main thread applies side effects, so the tray,
//! window, and notification daemon are never touched from the controller or
//! `ksni` D-Bus callbacks.

use std::any::Any;
use std::ffi::OsString;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::Local;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use vrc_core::config::{Config, ConfigError, Language, OscConfig};
use vrc_core::i18n::I18n;
use vrc_core::state::{AppSnapshot, State};
use vrc_diagnostics::Diagnostics;
use vrc_ipc::{IpcListener, IpcMessage};
use vrc_osc::{OscError, OscEvent, OscInitialState, OscService};
use vrc_platform::AppPaths;
use vrc_platform::audio::{Notification, Notifier};
use vrc_platform::tray::{TrayBackend, TrayCommand, TrayLabels, TrayModel};
use vrc_ui::{SharedUiContext, UiAction, UiDeps};

use crate::commands::{Command, StartOrigin, StopOrigin};
use crate::controller::{Controller, SideEffect};

/// File name of the persisted configuration inside the config directory.
const CONFIG_FILE: &str = "config.toml";

/// Spacing between controller ticks that drain recording-engine events.
const TICK_INTERVAL: Duration = Duration::from_millis(250);

/// Maximum time shutdown waits for the controller worker to finish.
const CONTROLLER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum time the shell waits for a save acknowledgement after the settings
/// window closes.
const CONFIG_SAVE_TIMEOUT: Duration = Duration::from_secs(2);

/// Quiet interval after a save acknowledgement used to coalesce rapid saves.
const CONFIG_SAVE_QUIET: Duration = Duration::from_millis(100);

/// Duplicate IPC show requests inside this window are coalesced.
const IPC_SHOW_COALESCE: Duration = Duration::from_millis(500);

/// Maximum time shutdown waits for the remote effects dispatcher.
const REMOTE_DISPATCHER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval for the shell event loop when no OSC retry is pending.
const EVENT_LOOP_POLL: Duration = Duration::from_millis(250);

/// Cadence of the tray watcher's elapsed-time refresh.
const TRAY_WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// Maximum time shutdown waits for the tray watcher thread.
const TRAY_WATCH_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum time shutdown waits for the tray command bridge.
const TRAY_BRIDGE_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// First retry delay after an OSC bind failure.
const OSC_RETRY_INITIAL: Duration = Duration::from_secs(1);

/// Maximum retry delay for a persistent OSC bind failure.
const OSC_RETRY_MAX: Duration = Duration::from_secs(30);

/// Startup flags accepted by the application binary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppArgs {
    /// Launched by the desktop autostart entry.
    pub autostart: bool,
    /// Print the GStreamer environment report and exit.
    pub check: bool,
    /// Open the settings window even when a config file already exists.
    pub show_settings: bool,
    /// Use the synthetic test video and audio sources.
    pub test_source: bool,
    /// Echo diagnostics to stderr. `GST_DEBUG` is left untouched.
    pub debug: bool,
    /// Portable-update helper mode, started by the previous application.
    pub apply_update: Option<ApplyUpdateArgs>,
}

/// Arguments for the detached portable-update helper.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyUpdateArgs {
    /// Downloaded tar.gz archive.
    pub archive: PathBuf,
    /// Portable installation root to replace.
    pub target: PathBuf,
    /// Process ID the helper must wait for before touching the files.
    pub wait_pid: u32,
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
        let mut args = args.into_iter().skip(1);

        while let Some(raw) = args.next() {
            let raw = raw.into();
            let Some(arg) = raw.to_str() else {
                return Err(AppArgsError::UnknownArgument(
                    raw.to_string_lossy().into_owned(),
                ));
            };

            match arg {
                "--autostart" => parsed.autostart = true,
                "--check" => parsed.check = true,
                "--show-settings" => parsed.show_settings = true,
                "--test-source" => parsed.test_source = true,
                "--debug" => parsed.debug = true,
                "--apply-update" => {
                    parsed.apply_update = Some(ApplyUpdateArgs {
                        archive: PathBuf::from(next_value(&mut args, arg)?),
                        ..ApplyUpdateArgs::default()
                    });
                }
                "--target" => {
                    let update = parsed
                        .apply_update
                        .as_mut()
                        .ok_or_else(|| AppArgsError::MissingOption("--apply-update".to_owned()))?;
                    update.target = PathBuf::from(next_value(&mut args, arg)?);
                }
                "--wait-pid" => {
                    let update = parsed
                        .apply_update
                        .as_mut()
                        .ok_or_else(|| AppArgsError::MissingOption("--apply-update".to_owned()))?;
                    let value = next_value(&mut args, arg)?;
                    update.wait_pid = value
                        .parse()
                        .map_err(|_| AppArgsError::InvalidValue(arg.to_owned(), value))?;
                }
                "--help" | "-h" => return Err(AppArgsError::Help),
                other => return Err(AppArgsError::UnknownArgument(other.to_owned())),
            }
        }

        if let Some(update) = &parsed.apply_update {
            if update.archive.as_os_str().is_empty() {
                return Err(AppArgsError::MissingOption("--apply-update".to_owned()));
            }
            if update.target.as_os_str().is_empty() {
                return Err(AppArgsError::MissingOption("--target".to_owned()));
            }
            if update.wait_pid == 0 {
                return Err(AppArgsError::MissingOption("--wait-pid".to_owned()));
            }
        }

        Ok(parsed)
    }

    /// Usage text shown for `--help` and invalid arguments.
    pub fn usage() -> &'static str {
        "Usage: vrc-stream-recorder [--autostart] [--check] [--show-settings] [--test-source] [--debug]\n\
         \n\
         Options:\n\
         \x20 --autostart     Started by the desktop autostart entry (never opens settings)\n\
         \x20 --check         Print the GStreamer environment report and exit\n\
         \x20 --show-settings Open the settings window at startup\n\
         \x20 --test-source   Use synthetic video and audio sources (test-source builds)\n\
         \x20 --debug         Echo diagnostics to stderr\n\
         \x20 -h, --help      Print this help"
    }
}

/// Read the value following an option.
fn next_value<I, S>(args: &mut I, option: &str) -> Result<String, AppArgsError>
where
    I: Iterator<Item = S>,
    S: Into<OsString>,
{
    args.next()
        .map(Into::into)
        .and_then(|value| value.to_str().map(str::to_owned))
        .ok_or_else(|| AppArgsError::MissingOption(option.to_owned()))
}

/// Why [`AppArgs::parse_from`] rejected the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppArgsError {
    /// An argument outside the documented flag set.
    UnknownArgument(String),
    /// An option was missing its value.
    MissingOption(String),
    /// An option had a value of the wrong type.
    InvalidValue(String, String),
    /// `--help` or `-h` was requested.
    Help,
}

impl fmt::Display for AppArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppArgsError::UnknownArgument(arg) => write!(f, "unknown argument: {arg}"),
            AppArgsError::MissingOption(option) => write!(f, "missing value for {option}"),
            AppArgsError::InvalidValue(option, value) => {
                write!(f, "invalid value for {option}: {value}")
            }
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

/// Shared OSC service slot used by the shell and the remote-effects
/// dispatcher.
///
/// The concrete service stays behind a lock because the shell replaces it
/// after a settings change while the dispatcher must keep applying OSC effects
/// immediately.
pub type SharedOsc = Arc<RwLock<Option<Arc<OscService>>>>;

/// Create a shared OSC slot around an optional service.
pub fn shared_osc(service: Option<OscService>) -> SharedOsc {
    Arc::new(RwLock::new(service.map(Arc::new)))
}

/// Split effects into the ones applied away from the shell main thread and the
/// ones that need the tray, settings window, or event loop.
///
/// Notifications and OSC writes must not wait for eframe to return, so the
/// controller worker routes them through the remote dispatcher. Everything
/// else, including [`SideEffect::ConfigSaved`], stays on the shell channel.
pub fn partition_effects(effects: Vec<SideEffect>) -> (Vec<SideEffect>, Vec<SideEffect>) {
    let mut local = Vec::new();
    let mut remote = Vec::new();

    for effect in effects {
        match effect {
            SideEffect::Notify(_) | SideEffect::OscRecord(_) => {
                remote.push(effect);
            }
            _ => local.push(effect),
        }
    }

    (local, remote)
}

/// Run the controller on a worker thread.
///
/// Every command publishes a provisional state before a slow start or stop,
/// catches controller panics, and sends remote effects through `remote_tx` so
/// notifications and OSC writes do not wait for the settings window.
pub fn spawn_controller_with_remote(
    mut controller: Controller,
    commands: Receiver<Command>,
    events: Sender<ShellEvent>,
    snapshot: Arc<RwLock<AppSnapshot>>,
    remote_tx: Sender<Vec<SideEffect>>,
    ui_context: SharedUiContext,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while let Ok(command) = commands.recv() {
            if let Some(provisional) = controller.provisional_snapshot(&command) {
                publish_snapshot(&snapshot, &events, provisional);
            }

            let result = catch_unwind(AssertUnwindSafe(|| controller.handle(command)));
            let effects = match result {
                Ok(effects) => effects,
                Err(payload) => {
                    let detail = panic_message(payload);
                    log::error!("controller worker panicked: {detail}");

                    // Try to finalize an active recording before reporting the
                    // failure. A second panic must not keep the shell alive.
                    let _ = catch_unwind(AssertUnwindSafe(|| controller.handle(Command::Quit)));
                    // The shell main thread is blocked inside eframe while the
                    // settings window is open, so close it from this worker
                    // before the queued Quit can be processed.
                    vrc_ui::request_close(&ui_context);
                    let _ = remote_tx.send(vec![
                        SideEffect::Notify(Notification::Other(
                            "controller worker panicked".to_owned(),
                        )),
                        SideEffect::OscRecord(false),
                    ]);

                    let updated = controller.snapshot();
                    *snapshot
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = updated.clone();
                    let _ = events.send(ShellEvent::Effects(vec![SideEffect::Quit]));
                    let _ = events.send(ShellEvent::Snapshot(updated));
                    break;
                }
            };

            let quit = effects
                .iter()
                .any(|effect| matches!(effect, SideEffect::Quit));
            let had_effects = !effects.is_empty();
            // A tray Quit can arrive while eframe blocks the shell main thread
            // inside the settings window. Close that window from the worker so
            // the queued Quit effect is actually processed.
            if quit {
                vrc_ui::request_close(&ui_context);
            }
            let (local, remote) = partition_effects(effects);
            if !remote.is_empty() && remote_tx.send(remote).is_err() {
                log::warn!("remote effects channel closed; dropping effects");
            }

            let updated = controller.snapshot();
            let changed = store_snapshot(&snapshot, &updated);
            if !local.is_empty() {
                let _ = events.send(ShellEvent::Effects(local));
            }
            // The settings window reads the shared snapshot directly. Only
            // publish an event when a command produced effects or the state
            // actually changed, so idle ticks cannot grow the shell queue.
            if changed || had_effects {
                let _ = events.send(ShellEvent::Snapshot(updated));
            }
            if quit {
                break;
            }
        }
    })
}

/// Store `updated` in the shared slot and report whether it changed.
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

/// Publish one snapshot to the shared slot and the shell channel.
fn publish_snapshot(
    snapshot: &Arc<RwLock<AppSnapshot>>,
    events: &Sender<ShellEvent>,
    updated: AppSnapshot,
) {
    store_snapshot(snapshot, &updated);
    let _ = events.send(ShellEvent::Snapshot(updated));
}

/// Format a panic payload for diagnostics.
fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Apply remote effects on a dedicated thread.
///
/// The dispatcher owns shared notifier/OSC handles, so notifications and OSC
/// record writes still happen while eframe blocks the main thread.
pub fn spawn_remote_dispatcher(
    effects: Receiver<Vec<SideEffect>>,
    notifier: Option<Arc<dyn Notifier>>,
    osc: SharedOsc,
) -> JoinHandle<()> {
    spawn_remote_dispatcher_with_stop(effects, notifier, osc, Arc::new(AtomicBool::new(false)))
}

/// Apply remote effects on a dedicated thread with a shutdown flag.
///
/// The receiver is polled with a short timeout so shutdown can stop the thread
/// even when a controller worker still holds a sender clone.
pub fn spawn_remote_dispatcher_with_stop(
    effects: Receiver<Vec<SideEffect>>,
    notifier: Option<Arc<dyn Notifier>>,
    osc: SharedOsc,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        loop {
            match effects.recv_timeout(Duration::from_millis(50)) {
                Ok(effects) => {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        apply_remote_effects(effects, notifier.as_deref(), &osc);
                    }));
                    if result.is_err() {
                        log::error!(
                            "remote effects dispatcher caught a panic; continuing with later effects"
                        );
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }

            if stop.load(Ordering::SeqCst) {
                break;
            }
        }
    })
}

/// Apply one batch of remote effects to the shared sinks.
pub fn apply_remote_effects(
    effects: Vec<SideEffect>,
    notifier: Option<&dyn Notifier>,
    osc: &SharedOsc,
) {
    let service = osc
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    for effect in effects {
        match effect {
            SideEffect::Notify(notification) => match notifier {
                Some(notifier) => notifier.notify(&notification),
                None => log::info!("notification without a notifier: {notification:?}"),
            },
            SideEffect::OscRecord(on) => {
                if let Some(service) = &service {
                    service.set_record(on);
                }
            }
            other => log::debug!("remote dispatcher ignored a local effect: {other:?}"),
        }
    }
}

/// Run the controller on a worker thread without a remote dispatcher.
///
/// This keeps the original test-facing helper: every effect, including
/// notifications and OSC writes, is published on the shell channel. The app
/// binary uses [`spawn_controller_with_remote`].
pub fn spawn_controller(
    mut controller: Controller,
    commands: Receiver<Command>,
    events: Sender<ShellEvent>,
    snapshot: Arc<RwLock<AppSnapshot>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while let Ok(command) = commands.recv() {
            if let Some(provisional) = controller.provisional_snapshot(&command) {
                publish_snapshot(&snapshot, &events, provisional);
            }
            let effects = controller.handle(command);
            let updated = controller.snapshot();
            let quit = effects
                .iter()
                .any(|effect| matches!(effect, SideEffect::Quit));
            let had_effects = !effects.is_empty();
            let changed = store_snapshot(&snapshot, &updated);
            if had_effects {
                let _ = events.send(ShellEvent::Effects(effects));
            }
            if changed || had_effects {
                let _ = events.send(ShellEvent::Snapshot(updated));
            }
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

/// Spawn the tray watcher thread.
///
/// The shell main thread can be blocked inside eframe while the settings
/// window is open. The watcher reads the shared snapshot and locale directly
/// and applies coalesced model updates to a `Send + Sync` tray backend, so the
/// tray never goes stale and a burst of snapshots cannot grow a queue.
fn spawn_tray_watcher(
    tray: Arc<dyn TrayBackend>,
    snapshot: Arc<RwLock<AppSnapshot>>,
    i18n: Arc<RwLock<I18n>>,
    stop: Arc<AtomicBool>,
) -> (Sender<()>, JoinHandle<()>) {
    // Capacity one is intentional: extra wakeups are redundant because the
    // watcher always reads the latest shared snapshot.
    let (wake, wake_rx) = bounded::<()>(1);
    let handle = thread::Builder::new()
        .name("vrc-tray-watcher".to_owned())
        .spawn(move || {
            let mut last_model: Option<TrayModel> = None;
            let mut last_refresh = Instant::now();

            while !stop.load(Ordering::SeqCst) {
                let timeout = if last_model.is_none() {
                    Duration::ZERO
                } else {
                    TRAY_WATCH_INTERVAL.saturating_sub(last_refresh.elapsed())
                };
                match wake_rx.recv_timeout(timeout) {
                    Ok(()) => {
                        // Collapse a burst before reading the shared state.
                        while wake_rx.try_recv().is_ok() {}
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if stop.load(Ordering::SeqCst) {
                    break;
                }

                let model = {
                    let snapshot = snapshot
                        .read()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let i18n = i18n.read().unwrap_or_else(|poisoned| poisoned.into_inner());
                    tray_model(&snapshot, &i18n)
                };

                if last_model.as_ref() != Some(&model) {
                    tray.set_model(model.clone());
                    last_model = Some(model);
                }
                // Refresh once per second even when nothing changed so an
                // active recording's elapsed time keeps ticking.
                last_refresh = Instant::now();
            }
        })
        .expect("failed to spawn the tray watcher");

    (wake, handle)
}

/// Join `handle` for at most `timeout`; a stuck thread is detached.
fn join_bounded(handle: &mut Option<JoinHandle<()>>, timeout: Duration, name: &str) {
    let Some(thread) = handle.take() else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while !thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if thread.is_finished() {
        if thread.join().is_err() {
            log::warn!("{name} thread panicked during shutdown");
        }
    } else {
        log::warn!("{name} thread did not stop within {timeout:?}; detaching it");
    }
}

/// Build the tray model from the controller snapshot and the active locale.
pub fn tray_model(snapshot: &AppSnapshot, i18n: &I18n) -> TrayModel {
    let labels = localized_tray_labels(i18n);
    let immediate = snapshot.immediate_mode;
    let mut model = match &snapshot.state {
        State::Recording(session) => {
            let elapsed = Local::now()
                .signed_duration_since(session.started_at)
                .num_seconds()
                .max(0);
            let label = if immediate {
                i18n.t("tray.immediate_recording")
            } else {
                i18n.t("tray.recording")
            };
            TrayModel::recording(label, format_elapsed(elapsed))
        }
        State::Error(_) => {
            let label = if immediate {
                i18n.t("tray.immediate_failed")
            } else {
                i18n.t("tray.error")
            };
            TrayModel::error(label)
        }
        State::Idle | State::Starting(_) | State::Stopping(_) => {
            let label = if immediate {
                i18n.t("tray.immediate_waiting")
            } else {
                i18n.t("tray.idle")
            };
            TrayModel::idle(label)
        }
    }
    .with_labels(labels);

    if immediate {
        // Immediate mode owns the recorder; manual Start/Stop are ignored by
        // the controller regardless of the current signal.
        model.can_start = false;
        model.can_stop = false;
    } else {
        model.can_start = matches!(&snapshot.state, State::Idle | State::Error(_));
        model.can_stop = snapshot.state.is_recording();
    }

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

#[cfg(target_os = "windows")]
fn localized_tray_labels(i18n: &I18n) -> TrayLabels {
    vrc_platform_windows::tray_labels(i18n)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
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
    tray: Option<Arc<dyn TrayBackend>>,
    tray_rx: Option<Receiver<TrayCommand>>,
    tray_wake: Option<Sender<()>>,
    tray_watcher: Option<JoinHandle<()>>,
    tray_watch_stop: Arc<AtomicBool>,
    tray_bridge_stop: Arc<AtomicBool>,
    effects_rx: Receiver<ShellEvent>,
    remote_tx: Option<Sender<Vec<SideEffect>>>,
    remote_rx: Option<Receiver<Vec<SideEffect>>>,
    remote_thread: Option<JoinHandle<()>>,
    remote_stop: Arc<AtomicBool>,
    notifier: Option<Arc<dyn Notifier>>,
    autostart: Option<AutostartFn>,
    i18n: Arc<RwLock<I18n>>,
    focus_requested: Arc<AtomicBool>,
    save_requested: Arc<AtomicBool>,
    ui_context: SharedUiContext,
    diagnostics: Arc<Diagnostics>,
    ui_actions: Sender<UiAction>,
    ui_actions_rx: Option<Receiver<UiAction>>,
    tray_bridge: Option<JoinHandle<()>>,
    controller_thread: Option<JoinHandle<()>>,
    osc: SharedOsc,
    osc_tx: Option<Sender<OscEvent>>,
    osc_config: OscConfig,
    osc_startup_error: Option<OscError>,
    osc_retry_at: Option<Instant>,
    osc_retry_delay: Duration,
    first_run: bool,
    show_settings: bool,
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
        let (remote_tx, remote_rx) = unbounded();

        Shell {
            config,
            paths,
            ipc,
            commands,
            snapshot,
            tray: None,
            tray_rx: Some(tray_rx),
            tray_wake: None,
            tray_watcher: None,
            tray_watch_stop: Arc::new(AtomicBool::new(false)),
            tray_bridge_stop: Arc::new(AtomicBool::new(false)),
            effects_rx,
            remote_tx: Some(remote_tx),
            remote_rx: Some(remote_rx),
            remote_thread: None,
            remote_stop: Arc::new(AtomicBool::new(false)),
            notifier: None,
            autostart: None,
            i18n: Arc::new(RwLock::new(I18n::new(language))),
            focus_requested: Arc::new(AtomicBool::new(false)),
            save_requested: Arc::new(AtomicBool::new(false)),
            ui_context: vrc_ui::new_context_handle(),
            diagnostics: Arc::new(Diagnostics::new(0)),
            ui_actions,
            ui_actions_rx: Some(ui_actions_rx),
            tray_bridge: None,
            controller_thread: None,
            osc: shared_osc(None),
            osc_tx: None,
            osc_config,
            osc_startup_error: None,
            osc_retry_at: None,
            osc_retry_delay: OSC_RETRY_INITIAL,
            first_run,
            show_settings: false,
            launched_by_autostart: false,
            quit: false,
        }
    }

    /// Build a shell rooted at `root` that never constructs platform services.
    ///
    /// This is the test surface: it does not bind the IPC socket, start the
    /// tray, open a window, or build GStreamer elements.
    pub fn for_test(root: &Path, autostart: bool) -> Shell {
        Self::for_test_with_events(root, autostart).0
    }

    /// Build a test shell plus the shell-event sender, for Save+Close and
    /// queued-effect tests.
    pub fn for_test_with_events(root: &Path, autostart: bool) -> (Shell, Sender<ShellEvent>) {
        let paths: Box<dyn AppPaths> = Box::new(TestPaths::new(root));
        let file = config_path(paths.as_ref());
        let first_run = !file.exists();
        let (config, _) = Config::load_or_default(&file);
        let osc_config = config.osc.clone();

        let (commands, _commands_rx) = unbounded::<Command>();
        let (_tray_tx, tray_rx) = unbounded::<TrayCommand>();
        let (events_tx, effects_rx) = unbounded::<ShellEvent>();
        let (ui_actions, ui_actions_rx) = unbounded::<UiAction>();
        let (remote_tx, remote_rx) = unbounded();

        let shell = Shell {
            config,
            paths,
            ipc: None,
            commands,
            snapshot: Arc::new(RwLock::new(AppSnapshot::default())),
            tray: None,
            tray_rx: Some(tray_rx),
            tray_wake: None,
            tray_watcher: None,
            tray_watch_stop: Arc::new(AtomicBool::new(false)),
            tray_bridge_stop: Arc::new(AtomicBool::new(false)),
            effects_rx,
            remote_tx: Some(remote_tx),
            remote_rx: Some(remote_rx),
            remote_thread: None,
            remote_stop: Arc::new(AtomicBool::new(false)),
            notifier: None,
            autostart: None,
            i18n: Arc::new(RwLock::new(I18n::new(Language::En))),
            focus_requested: Arc::new(AtomicBool::new(false)),
            save_requested: Arc::new(AtomicBool::new(false)),
            ui_context: vrc_ui::new_context_handle(),
            diagnostics: Arc::new(Diagnostics::new(0)),
            ui_actions,
            ui_actions_rx: Some(ui_actions_rx),
            tray_bridge: None,
            controller_thread: None,
            osc: shared_osc(None),
            osc_tx: None,
            osc_config,
            osc_startup_error: None,
            osc_retry_at: None,
            osc_retry_delay: OSC_RETRY_INITIAL,
            first_run,
            show_settings: false,
            launched_by_autostart: autostart,
            quit: false,
        };

        (shell, events_tx)
    }

    /// Whether startup should open the settings window.
    ///
    /// An explicit `--show-settings` request always opens settings. Otherwise
    /// only a first run (no config file) opens settings, and autostart launches
    /// never show a window.
    pub fn should_open_settings_on_start(&self) -> bool {
        self.show_settings || (self.first_run && !self.launched_by_autostart)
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
        self.tray = Some(Arc::from(tray));
        self
    }

    /// Mark this process as launched by the desktop autostart entry.
    ///
    /// Autostart launches never open the settings window, even on a first run.
    pub fn with_launched_by_autostart(mut self, launched: bool) -> Shell {
        self.launched_by_autostart = launched;
        self
    }

    /// Open the settings window at startup on an explicit user request.
    ///
    /// Unlike a first run, this overrides the autostart suppression so the
    /// Start menu / desktop "Settings" shortcut always shows the window.
    pub fn with_show_settings(mut self, show: bool) -> Shell {
        self.show_settings = show;
        self
    }

    /// Install the shell-owned notifier used for controller effects.
    pub fn with_notifier(mut self, notifier: Box<dyn Notifier>) -> Shell {
        self.notifier = Some(Arc::from(notifier));
        self
    }

    /// Install an already-shared notifier.
    pub fn with_shared_notifier(mut self, notifier: Arc<dyn Notifier>) -> Shell {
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
        self.osc = shared_osc(service);
        self.osc_tx = Some(tx);
        self
    }

    /// Sender for effects the remote dispatcher applies off the main thread.
    ///
    /// The binary passes a clone to [`spawn_controller_with_remote`] before
    /// calling [`Shell::run`].
    pub fn remote_effects_sender(&self) -> Option<Sender<Vec<SideEffect>>> {
        self.remote_tx.clone()
    }

    /// Shared slot holding the live egui context while settings is open.
    ///
    /// The signal bridge uses it to close a window that is blocking the main
    /// thread.
    pub fn ui_context_handle(&self) -> SharedUiContext {
        self.ui_context.clone()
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
        self.schedule_osc_retry_if_unavailable(Instant::now());

        if self.should_open_settings_on_start() {
            self.open_settings();
        }

        self.event_loop();
        self.shutdown();
        ExitCode::SUCCESS
    }

    fn start_background_threads(&mut self) {
        if let Some(effects) = self.remote_rx.take() {
            self.remote_thread = Some(spawn_remote_dispatcher_with_stop(
                effects,
                self.notifier.clone(),
                self.osc.clone(),
                self.remote_stop.clone(),
            ));
        }
        if let Some(actions) = self.ui_actions_rx.take() {
            let _ =
                spawn_ui_action_bridge(actions, self.commands.clone(), self.save_requested.clone());
        }
        if let Some(tray) = self.tray.clone() {
            let (wake, watcher) = spawn_tray_watcher(
                tray,
                self.snapshot.clone(),
                self.i18n.clone(),
                self.tray_watch_stop.clone(),
            );
            self.tray_wake = Some(wake);
            self.tray_watcher = Some(watcher);
        }
        if let Some(tray_rx) = self.tray_rx.take() {
            self.tray_bridge = Some(spawn_tray_bridge_with_stop(
                tray_rx,
                self.commands.clone(),
                self.focus_requested.clone(),
                self.tray_bridge_stop.clone(),
            ));
        }
        let _ = spawn_tick(self.commands.clone());
        if let Some(ipc) = self.ipc.take() {
            let _ = spawn_ipc_listener(ipc, self.commands.clone(), self.focus_requested.clone());
        }
    }

    fn event_loop(&mut self) {
        while !self.quit {
            let timeout = self
                .osc_retry_at
                .map(|at| at.saturating_duration_since(Instant::now()))
                .unwrap_or(EVENT_LOOP_POLL)
                .min(EVENT_LOOP_POLL);
            match self.effects_rx.recv_timeout(timeout) {
                Ok(event) => self.handle_shell_event(event),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    log::warn!("controller channel closed; stopping the shell");
                    self.quit = true;
                }
            }
            if !self.quit {
                self.retry_osc_if_needed(Instant::now());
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
                // Remote effects are applied by the dispatcher thread and must
                // never be replayed on the main thread.
                SideEffect::Notify(_) | SideEffect::OscRecord(_) => {
                    log::debug!("shell main thread ignored a remote effect: {effect:?}");
                }
                SideEffect::ConfigSaved => self.reload_config(),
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
                    vrc_ui::request_close(&self.ui_context);
                    self.quit = true;
                    return;
                }
            }
        }
    }

    fn apply_snapshot(&mut self, _snapshot: AppSnapshot) {
        // The controller already stores the latest snapshot in the shared
        // slot. Writing a possibly older queued event here would regress it.
        // The tray watcher reads the shared snapshot directly; the event is
        // only a wake-up.
        self.wake_tray_watcher();
    }

    fn refresh_tray_from_snapshot(&self) {
        self.wake_tray_watcher();
    }

    /// Wake the tray watcher; the bounded channel coalesces bursts.
    fn wake_tray_watcher(&self) {
        if let Some(wake) = &self.tray_wake {
            let _ = wake.try_send(());
        }
    }

    fn notify(&self, notification: &Notification) {
        match &self.notifier {
            Some(notifier) => notifier.notify(notification),
            None => log::info!("notification without a notifier: {notification:?}"),
        }
    }

    /// Translate `key` with the shell's active locale.
    fn localized(&self, key: &str) -> String {
        self.i18n
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .t(key)
            .to_owned()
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
            context: self.ui_context.clone(),
            diagnostics: self.diagnostics.clone(),
        };

        log::info!("opening the settings window");
        if let Err(err) = vrc_ui::run_settings_with_config(deps, self.config.clone()) {
            log::warn!("settings window failed: {err}");
        }
        log::info!("settings window closed; finishing close handling");

        self.finish_settings_window();
        log::info!("settings window close handling finished");
    }

    /// Apply the post-window save wait, config reload, and queued effects.
    ///
    /// Kept separate from [`Shell::open_settings`] so tests can exercise the
    /// Save+Close path without creating an eframe window.
    fn finish_settings_window(&mut self) {
        if self.save_requested.swap(false, Ordering::SeqCst) {
            self.await_config_save_ack();
        }
        if self.quit {
            return;
        }
        // A first-run window that is closed without pressing Save must still
        // mark the installation as initialized; otherwise every launch keeps
        // opening the settings window and looks like a tray-only app starting
        // a GUI. Defaults are safe and can be changed later from the tray.
        if self.first_run && !config_path(self.paths.as_ref()).exists() {
            if let Err(err) = self.config.save_atomic(&config_path(self.paths.as_ref())) {
                log::warn!("failed to write the initial config: {err}");
            } else {
                self.first_run = false;
            }
        }
        self.reload_config();
        if self.drain_queued_after_window() {
            // A ConfigSaved effect queued just as the window closed may have
            // arrived after the acknowledgement wait. Reload once more so the
            // shell never keeps the old language/OSC/autostart settings.
            self.reload_config();
        }
        // The UI bridge may have forwarded a late save just after the drain.
        // Wait once more (bounded) and reload so rapid Save+Close sequences
        // cannot leave the old file in use.
        if self.save_requested.swap(false, Ordering::SeqCst) {
            self.await_config_save_ack();
            if !self.quit {
                self.reload_config();
            }
        }
    }

    /// Wait for the controller to acknowledge a queued config save.
    ///
    /// The save runs on the controller worker while eframe blocks the main
    /// thread. Reloading before the acknowledgement would read the old file,
    /// so queued snapshots and effects are applied while waiting.
    fn await_config_save_ack(&mut self) {
        log::info!("settings window close: waiting for config save acknowledgement");
        match await_config_saved(&self.effects_rx, CONFIG_SAVE_TIMEOUT) {
            ConfigSaveWait::Acknowledged(events) => {
                self.apply_shell_events(events);
            }
            ConfigSaveWait::TimedOut(events) => {
                self.apply_shell_events(events);
                let detail = self.localized("notify.save_timeout");
                log::warn!("{detail}");
                self.notify(&Notification::Other(detail));
            }
            ConfigSaveWait::Disconnected(events) => {
                self.apply_shell_events(events);
                let detail = self.localized("notify.save_timeout");
                log::warn!("controller channel closed while waiting for a config save: {detail}");
                self.notify(&Notification::Other(detail));
            }
        }
    }

    /// Apply already-received shell events in order.
    ///
    /// Returns whether a [`SideEffect::ConfigSaved`] marker was seen.
    fn apply_shell_events(&mut self, events: Vec<ShellEvent>) -> bool {
        let mut config_saved = false;
        let mut last_snapshot = None;
        for event in events {
            match event {
                ShellEvent::Effects(effects) => {
                    config_saved |= effects.contains(&SideEffect::ConfigSaved);
                    let effects = effects
                        .into_iter()
                        .filter(|effect| !matches!(effect, SideEffect::ShowSettings))
                        .collect();
                    self.apply_effects(effects);
                    if self.quit {
                        return config_saved;
                    }
                }
                // Snapshots queued while eframe blocked the shell can number
                // in the thousands. Only the newest state matters; applying
                // each one would perform one synchronous tray update per tick
                // after the window closes.
                ShellEvent::Snapshot(snapshot) => last_snapshot = Some(snapshot),
            }
        }
        if let Some(snapshot) = last_snapshot {
            self.apply_snapshot(snapshot);
        }
        config_saved
    }

    /// Reload the persisted configuration without opening the settings window.
    ///
    /// Autostart is only reapplied when the persisted value changed, so
    /// repeated reloads from save acknowledgements or an OSC update do not
    /// touch the desktop entry again.
    fn reload_config(&mut self) {
        match Config::load(&config_path(self.paths.as_ref())) {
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
            }
            Err(ConfigError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => log::warn!("failed to reload config: {err}"),
        }

        self.refresh_tray_from_snapshot();
    }

    /// Current OSC service, if one is running.
    fn current_osc(&self) -> Option<Arc<OscService>> {
        self.osc
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Replace the shared OSC service and return the previous one.
    fn replace_osc(&self, service: Option<OscService>) -> Option<Arc<OscService>> {
        let mut slot = self
            .osc
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::replace(&mut *slot, service.map(Arc::new))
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
            self.disable_osc_while_recording();
            self.stop_osc_service();
            self.osc_config = self.config.osc.clone();
            self.osc_retry_at = None;
            return;
        }

        let new_config = self.config.osc.clone();
        let old_config = self.osc_config.clone();
        let same_listen_port = new_config.listen_port == old_config.listen_port;
        let old_service = self.current_osc();

        if same_listen_port && old_service.is_some() {
            self.stop_osc_service();
            match self.start_osc(new_config.clone(), tx.clone()) {
                Ok(service) => {
                    self.replace_osc(Some(service));
                    self.osc_config = new_config;
                    self.clear_osc_retry();
                }
                Err(err) => {
                    self.notify_osc_error(&err);
                    match self.start_osc(old_config.clone(), tx) {
                        Ok(service) => {
                            log::info!("restored the previous OSC configuration");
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

        match self.start_osc(new_config.clone(), tx) {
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

    /// Send `set_record(false)` before disabling OSC during a recording.
    ///
    /// The service still has its enabled configuration at this point, so the
    /// write-back reaches VRChat. A stop effect that was already queued becomes
    /// idempotent instead of being silently dropped with the old service.
    fn disable_osc_while_recording(&self) {
        if !self.snapshot_state_recording() {
            return;
        }
        if let Some(service) = self.current_osc() {
            log::info!("disabling OSC during a recording; clearing VRChat's record toggle");
            service.set_record(false);
        }
    }

    /// Build the tracker state from what the controller is actually doing.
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

    /// Start a replacement listener with restart semantics (no grace window).
    fn start_osc(&self, config: OscConfig, tx: Sender<OscEvent>) -> Result<OscService, OscError> {
        OscService::start_for_restart(config, tx, self.osc_initial_state())
    }

    fn snapshot_state_recording(&self) -> bool {
        self.snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .state
            .is_recording()
    }

    /// Schedule the first periodic retry after startup or a failed restart.
    fn schedule_osc_retry_if_unavailable(&mut self, now: Instant) {
        if !self.config.osc.enabled || self.osc_tx.is_none() {
            return;
        }
        let pending_config = self.config.osc != self.osc_config;
        if (self.current_osc().is_none() || pending_config) && self.osc_retry_at.is_none() {
            self.osc_retry_at = Some(now + self.osc_retry_delay);
        }
    }

    /// Arm the next bounded retry with exponential backoff.
    fn schedule_osc_retry(&mut self, now: Instant) {
        if !self.config.osc.enabled || self.osc_tx.is_none() {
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

    /// Try to bind OSC again when a previous attempt failed and the backoff
    /// deadline passed. Failures only schedule another attempt; they never
    /// notify repeatedly or spin the event loop.
    fn retry_osc_if_needed(&mut self, now: Instant) {
        if !self.config.osc.enabled {
            self.osc_retry_at = None;
            return;
        }
        let Some(tx) = self.osc_tx.clone() else {
            return;
        };
        if self.current_osc().is_some() && self.config.osc == self.osc_config {
            self.clear_osc_retry();
            return;
        }
        let due = self.osc_retry_at.is_some_and(|at| now >= at);
        if !due {
            return;
        }

        let config = self.config.osc.clone();
        match self.start_osc(config.clone(), tx) {
            Ok(service) => {
                if let Some(old) = self.replace_osc(Some(service)) {
                    old.shutdown();
                }
                self.osc_config = config;
                self.clear_osc_retry();
                log::info!("OSC listener recovered after a bind failure");
            }
            Err(err) => {
                log::debug!("OSC retry failed: {err}");
                self.schedule_osc_retry(now);
            }
        }
    }

    fn stop_osc_service(&mut self) {
        if let Some(service) = self.replace_osc(None) {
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
    fn drain_queued_after_window(&mut self) -> bool {
        let events: Vec<ShellEvent> = self.effects_rx.try_iter().collect();
        self.apply_shell_events(events)
    }

    fn shutdown(&mut self) {
        vrc_ui::request_close(&self.ui_context);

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

        // Drain remote effects (notifications and OSC writes) after the
        // controller finished its final stop, then stop the OSC listener. The
        // dispatcher is bounded: a controller that ignored shutdown may still
        // hold a sender clone, so a stop flag releases the thread.
        self.remote_tx = None;
        if let Some(handle) = self.remote_thread.take() {
            let deadline = Instant::now() + REMOTE_DISPATCHER_SHUTDOWN_TIMEOUT;
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if !handle.is_finished() {
                self.remote_stop.store(true, Ordering::SeqCst);
                let stop_deadline = Instant::now() + Duration::from_millis(500);
                while !handle.is_finished() && Instant::now() < stop_deadline {
                    thread::sleep(Duration::from_millis(10));
                }
            }
            if handle.is_finished() {
                if handle.join().is_err() {
                    log::warn!("remote effects dispatcher panicked during shutdown");
                }
            } else {
                log::warn!("remote effects dispatcher did not stop; detaching it");
            }
        }
        self.stop_osc_service();

        // Stop command forwarding before the tray backend is dropped. The
        // bridge polls with a timeout, so a backend that keeps its sender
        // alive cannot hang shutdown.
        self.tray_bridge_stop.store(true, Ordering::SeqCst);
        join_bounded(
            &mut self.tray_bridge,
            TRAY_BRIDGE_SHUTDOWN_TIMEOUT,
            "tray bridge",
        );

        self.tray_watch_stop.store(true, Ordering::SeqCst);
        self.tray_wake = None;
        join_bounded(
            &mut self.tray_watcher,
            TRAY_WATCH_SHUTDOWN_TIMEOUT,
            "tray watcher",
        );

        // Dropping the backend removes the tray icon; its Drop is bounded.
        self.tray = None;
    }
}

/// Result of waiting for the controller's config-save acknowledgement.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigSaveWait {
    /// The controller saved the file; every received event is included.
    Acknowledged(Vec<ShellEvent>),
    /// No acknowledgement arrived before the deadline.
    TimedOut(Vec<ShellEvent>),
    /// The controller channel closed first.
    Disconnected(Vec<ShellEvent>),
}

/// Wait for [`SideEffect::ConfigSaved`] on the shell event channel.
///
/// This is a pure helper so the timeout and ordering behavior can be tested
/// without a window or controller. The caller applies the returned events in
/// order; the `ConfigSaved` marker itself is a no-op for the shell.
pub fn await_config_saved(events: &Receiver<ShellEvent>, timeout: Duration) -> ConfigSaveWait {
    let deadline = Instant::now() + timeout;
    let mut collected = Vec::new();
    let mut acknowledged = false;
    let mut quiet_deadline: Option<Instant> = None;

    loop {
        let now = Instant::now();
        let wait_deadline = quiet_deadline.map_or(deadline, |quiet| quiet.min(deadline));
        let remaining = wait_deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return if acknowledged {
                ConfigSaveWait::Acknowledged(collected)
            } else {
                ConfigSaveWait::TimedOut(collected)
            };
        }

        match events.recv_timeout(remaining) {
            Ok(event) => {
                let is_ack = matches!(
                    &event,
                    ShellEvent::Effects(effects) if effects.contains(&SideEffect::ConfigSaved)
                );
                collected.push(event);
                if is_ack {
                    acknowledged = true;
                    quiet_deadline = Some(Instant::now() + CONFIG_SAVE_QUIET);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if acknowledged {
                    return ConfigSaveWait::Acknowledged(collected);
                }
                if Instant::now() >= deadline {
                    return ConfigSaveWait::TimedOut(collected);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return if acknowledged {
                    ConfigSaveWait::Acknowledged(collected)
                } else {
                    ConfigSaveWait::Disconnected(collected)
                };
            }
        }
    }
}

/// Forward one terminating signal to the controller and close the settings
/// window.
///
/// Returning `false` means the controller channel is closed. The function is
/// called from a normal thread fed by `signal-hook`'s self-pipe iterator, so
/// only the signal-hook registration runs in the signal handler itself.
#[cfg(target_os = "linux")]
pub fn handle_signal(
    signal: i32,
    commands: &Sender<Command>,
    ui_context: &SharedUiContext,
) -> bool {
    log::info!("received signal {signal}; finalizing and quitting");
    vrc_ui::request_close(ui_context);
    commands.send(Command::Quit).is_ok()
}

/// Install SIGTERM/SIGINT handling and forward both to [`Command::Quit`].
///
/// The controller finalizes an active recording before the shell exits. If the
/// settings window is open, it is closed through the shared egui context and
/// the queued Quit is processed after eframe returns.
#[cfg(target_os = "linux")]
pub fn spawn_signal_bridge(
    commands: Sender<Command>,
    ui_context: SharedUiContext,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut signals = match signal_hook::iterator::Signals::new([
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
        ]) {
            Ok(signals) => signals,
            Err(err) => {
                log::warn!("failed to install termination signal handlers: {err}");
                return;
            }
        };

        for signal in signals.forever() {
            if !handle_signal(signal, &commands, &ui_context) {
                break;
            }
        }
    })
}

/// Bridge UI actions to controller commands.
///
/// The settings window blocks the shell main thread, so this thread keeps
/// Start/Stop/Save working while the window is open. It also marks a save as
/// requested so the shell waits for the controller's acknowledgement before
/// reloading the file.
fn spawn_ui_action_bridge(
    actions: Receiver<UiAction>,
    commands: Sender<Command>,
    save_requested: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        for action in actions {
            let is_save = matches!(action, UiAction::SaveConfig(_));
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

            if is_save {
                // Set the flag before forwarding so a Save+Close that returns
                // before the bridge is scheduled still triggers the ack wait.
                save_requested.store(true, Ordering::SeqCst);
            }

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
#[cfg(test)]
fn spawn_tray_bridge(
    tray_rx: Receiver<TrayCommand>,
    commands: Sender<Command>,
    focus_requested: Arc<AtomicBool>,
) -> JoinHandle<()> {
    spawn_tray_bridge_with_stop(
        tray_rx,
        commands,
        focus_requested,
        Arc::new(AtomicBool::new(false)),
    )
}

/// Tray bridge variant with a shutdown flag.
///
/// The receiver is polled with a short timeout so shutdown can release the
/// thread even when the tray backend or a D-Bus callback still holds a sender.
fn spawn_tray_bridge_with_stop(
    tray_rx: Receiver<TrayCommand>,
    commands: Sender<Command>,
    focus_requested: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        loop {
            match tray_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(command) => {
                    if command == TrayCommand::OpenSettings {
                        focus_requested.store(true, Ordering::SeqCst);
                    }

                    if commands.send(map_tray_command(command)).is_err() {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }

            if stop.load(Ordering::SeqCst) {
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
    use std::sync::Mutex;
    use vrc_test_support::fake::FakeNotifier;

    fn unused_local_port() -> u16 {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    }

    #[test]
    fn ui_action_bridge_maps_actions_and_ignores_close() {
        let (actions_tx, actions_rx) = unbounded();
        let (commands_tx, commands_rx) = unbounded();
        let save_requested = Arc::new(AtomicBool::new(false));
        let handle = spawn_ui_action_bridge(actions_rx, commands_tx, save_requested.clone());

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
        assert!(
            save_requested.load(Ordering::SeqCst),
            "forwarding SaveConfig must mark a save as requested"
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
        osc_tx.send(OscEvent::VrchatAudioSource(true)).unwrap();
        drop(osc_tx);

        handle.join().unwrap();
        assert_eq!(
            commands_rx.try_iter().collect::<Vec<_>>(),
            vec![
                Command::Osc(OscEvent::Record(true)),
                Command::Osc(OscEvent::Mic(false)),
                Command::Osc(OscEvent::VrchatAudio(false)),
                Command::Osc(OscEvent::VrchatAudioSource(true)),
            ]
        );
    }

    #[test]
    fn save_close_waits_for_the_ack_and_reloads_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let (mut shell, events_tx) = Shell::for_test_with_events(dir.path(), false);
        let mut saved = Config::default();
        saved.system.language = Language::Ja;
        saved
            .save_atomic(&config_path(shell.paths.as_ref()))
            .unwrap();

        shell.save_requested.store(true, Ordering::SeqCst);
        events_tx
            .send(ShellEvent::Effects(vec![
                SideEffect::ConfigSaved,
                SideEffect::SnapshotChanged,
            ]))
            .unwrap();

        shell.finish_settings_window();

        assert_eq!(shell.config.system.language, Language::Ja);
        assert_eq!(
            shell.i18n.read().unwrap().t("tray.idle"),
            "待機中",
            "the shell must reload the just-saved language"
        );
    }

    #[test]
    fn config_saved_effect_reloads_source_and_language() {
        let dir = tempfile::tempdir().unwrap();
        let (mut shell, _events_tx) = Shell::for_test_with_events(dir.path(), false);
        assert!(!shell.config.audio.vrchat_system_audio);

        let mut saved = Config::default();
        saved.audio.vrchat_system_audio = true;
        saved.system.language = Language::Ja;
        saved
            .save_atomic(&config_path(shell.paths.as_ref()))
            .unwrap();

        let saw_saved = shell.apply_shell_events(vec![ShellEvent::Effects(vec![
            SideEffect::ConfigSaved,
            SideEffect::SnapshotChanged,
        ])]);

        assert!(saw_saved);
        assert!(shell.config.audio.vrchat_system_audio);
        assert_eq!(shell.config.system.language, Language::Ja);
        assert_eq!(shell.i18n.read().unwrap().language(), Language::Ja);
    }

    #[test]
    fn save_flag_is_set_before_forwarding_the_command() {
        let (actions_tx, actions_rx) = unbounded();
        let (commands_tx, commands_rx) = unbounded();
        drop(commands_rx);
        let save_requested = Arc::new(AtomicBool::new(false));
        let handle = spawn_ui_action_bridge(actions_rx, commands_tx, save_requested.clone());

        actions_tx
            .send(UiAction::SaveConfig(Config::default()))
            .unwrap();
        drop(actions_tx);
        handle.join().unwrap();

        assert!(
            save_requested.load(Ordering::SeqCst),
            "the flag must be set before a failed forward, so Save+Close cannot be missed"
        );
    }

    #[test]
    fn remote_effects_are_partitioned_away_from_the_shell_channel() {
        let effects = vec![
            SideEffect::Notify(Notification::InputLost),
            SideEffect::OscRecord(false),
            SideEffect::ConfigSaved,
            SideEffect::SnapshotChanged,
            SideEffect::Quit,
        ];

        let (local, remote) = partition_effects(effects);
        assert_eq!(
            remote,
            vec![
                SideEffect::Notify(Notification::InputLost),
                SideEffect::OscRecord(false),
            ]
        );
        assert_eq!(
            local,
            vec![
                SideEffect::ConfigSaved,
                SideEffect::SnapshotChanged,
                SideEffect::Quit,
            ]
        );
    }

    #[test]
    fn config_save_wait_acknowledges_a_delayed_save() {
        let (events_tx, events_rx) = unbounded();
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            events_tx
                .send(ShellEvent::Snapshot(AppSnapshot::default()))
                .unwrap();
            events_tx
                .send(ShellEvent::Effects(vec![
                    SideEffect::ConfigSaved,
                    SideEffect::SnapshotChanged,
                ]))
                .unwrap();
        });

        let wait = await_config_saved(&events_rx, Duration::from_secs(1));
        match wait {
            ConfigSaveWait::Acknowledged(events) => {
                assert_eq!(events.len(), 2, "both queued events must be returned");
                assert!(matches!(events[0], ShellEvent::Snapshot(_)));
                assert!(matches!(
                    &events[1],
                    ShellEvent::Effects(effects) if effects.contains(&SideEffect::ConfigSaved)
                ));
            }
            other => panic!("expected an acknowledgement, got {other:?}"),
        }
        sender.join().unwrap();
    }

    #[test]
    fn config_save_wait_coalesces_rapid_acknowledgements() {
        let (events_tx, events_rx) = unbounded();
        let sender = thread::spawn(move || {
            events_tx
                .send(ShellEvent::Effects(vec![SideEffect::ConfigSaved]))
                .unwrap();
            thread::sleep(Duration::from_millis(20));
            events_tx
                .send(ShellEvent::Effects(vec![SideEffect::ConfigSaved]))
                .unwrap();
        });

        let wait = await_config_saved(&events_rx, Duration::from_secs(1));
        match wait {
            ConfigSaveWait::Acknowledged(events) => assert_eq!(
                events.len(),
                2,
                "both rapid save acknowledgements must be captured"
            ),
            other => panic!("expected both acknowledgements, got {other:?}"),
        }
        sender.join().unwrap();
    }

    #[test]
    fn config_save_wait_times_out_without_an_acknowledgement() {
        let (_events_tx, events_rx) = unbounded();
        assert_eq!(
            await_config_saved(&events_rx, Duration::from_millis(20)),
            ConfigSaveWait::TimedOut(Vec::new())
        );
    }

    #[test]
    fn remote_dispatcher_applies_notifications_and_osc_immediately() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let (osc_events, _osc_rx) = unbounded();
        let config = OscConfig {
            enabled: true,
            listen_port: 0,
            vrchat_input_port: receiver.local_addr().unwrap().port(),
            ..OscConfig::default()
        };
        let service = OscService::start(config, osc_events).unwrap();
        let osc = shared_osc(Some(service));
        let notifier = FakeNotifier::default();
        let (remote_tx, remote_rx) = unbounded();
        let handle =
            spawn_remote_dispatcher(remote_rx, Some(Arc::new(notifier.clone())), osc.clone());

        remote_tx
            .send(vec![
                SideEffect::Notify(Notification::InputLost),
                SideEffect::OscRecord(false),
            ])
            .unwrap();
        drop(remote_tx);
        handle.join().unwrap();

        assert_eq!(notifier.notifications(), vec![Notification::InputLost]);
        let mut buffer = [0_u8; 2048];
        let (len, _) = receiver
            .recv_from(&mut buffer)
            .expect("the OSC write must reach the VRChat port");
        let packet = &buffer[..len];
        assert!(
            packet
                .windows(b"/avatar/parameters/VRCStreamCam_Record".len())
                .any(|window| window == b"/avatar/parameters/VRCStreamCam_Record"),
            "unexpected OSC packet: {packet:?}"
        );
        assert!(
            packet.ends_with(b",F\0\0"),
            "record=false expected: {packet:?}"
        );
        if let Some(service) = osc.read().unwrap().clone() {
            service.shutdown();
        }
    }

    #[test]
    fn remote_dispatcher_survives_a_notifier_panic() {
        #[derive(Clone)]
        struct PanicOnceNotifier {
            calls: Arc<std::sync::atomic::AtomicUsize>,
            notifications: Arc<Mutex<Vec<Notification>>>,
        }

        impl Notifier for PanicOnceNotifier {
            fn notify(&self, notification: &Notification) {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    panic!("notifier panic from test");
                }
                self.notifications
                    .lock()
                    .unwrap()
                    .push(notification.clone());
            }
        }

        let notifier = PanicOnceNotifier {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            notifications: Arc::new(Mutex::new(Vec::new())),
        };
        let (remote_tx, remote_rx) = unbounded();
        let handle = spawn_remote_dispatcher(
            remote_rx,
            Some(Arc::new(notifier.clone())),
            shared_osc(None),
        );

        remote_tx
            .send(vec![SideEffect::Notify(Notification::InputLost)])
            .unwrap();
        remote_tx
            .send(vec![SideEffect::Notify(Notification::Other(
                "after panic".into(),
            ))])
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(1);
        while notifier.notifications.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the dispatcher stopped after a notifier panic"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            notifier.notifications.lock().unwrap().as_slice(),
            &[Notification::Other("after panic".into())]
        );

        drop(remote_tx);
        handle.join().unwrap();
    }

    #[test]
    fn remote_dispatcher_stop_flag_releases_a_live_sender() {
        let (remote_tx, remote_rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let handle =
            spawn_remote_dispatcher_with_stop(remote_rx, None, shared_osc(None), stop.clone());

        stop.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !handle.is_finished() {
            assert!(
                Instant::now() < deadline,
                "the dispatcher ignored its stop flag"
            );
            thread::sleep(Duration::from_millis(10));
        }
        handle.join().unwrap();
        drop(remote_tx);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sigterm_requests_quit_and_closes_the_settings_window() {
        let (commands_tx, commands_rx) = unbounded();
        let ui_context = vrc_ui::new_context_handle();
        assert!(handle_signal(
            signal_hook::consts::SIGTERM,
            &commands_tx,
            &ui_context
        ));
        assert_eq!(
            commands_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Command::Quit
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
            ..OscConfig::default()
        };
        shell.osc_config = disabled.clone();

        let mut enabled = disabled.clone();
        enabled.enabled = true;
        shell.config.osc = enabled.clone();
        shell.restart_osc_if_changed();
        assert!(
            shell.current_osc().is_some(),
            "enabling OSC must start the service"
        );
        assert_eq!(
            shell.current_osc().unwrap().local_addr().port(),
            listen_port
        );

        // A non-port change must restart the listener on the same concrete
        // port, proving the old listener released it first.
        enabled.record_param = "RestartedRecord".into();
        shell.config.osc = enabled.clone();
        shell.restart_osc_if_changed();
        assert!(shell.current_osc().is_some());
        assert_eq!(
            shell.current_osc().unwrap().local_addr().port(),
            listen_port,
            "the restarted listener must reuse the configured port"
        );
        shell.current_osc().unwrap().set_record(true);
        let mut buffer = [0_u8; 1024];
        let (len, _) = receiver.recv_from(&mut buffer).unwrap();
        let packet = &buffer[..len];
        assert!(
            packet
                .windows(b"/avatar/parameters/RestartedRecord".len())
                .any(|window| window == b"/avatar/parameters/RestartedRecord"),
            "the restarted service must write the changed record parameter: {packet:?}"
        );
        assert!(
            packet.ends_with(b",T\0\0"),
            "record=true expected: {packet:?}"
        );

        // A conflicting listen port must leave the previous service running.
        let old_port = shell.current_osc().unwrap().local_addr().port();
        let blocker = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut conflicting = shell.config.osc.clone();
        conflicting.listen_port = blocker.local_addr().unwrap().port();
        shell.config.osc = conflicting;
        shell.restart_osc_if_changed();
        assert_eq!(
            shell
                .current_osc()
                .map(|service| service.local_addr().port()),
            Some(old_port),
            "a failed restart must keep the old service"
        );
        assert_eq!(shell.osc_config, enabled);

        shell.config.osc.enabled = false;
        shell.restart_osc_if_changed();
        assert!(
            shell.current_osc().is_none(),
            "disabling OSC must stop the service"
        );

        shell.shutdown();
    }

    fn recording_snapshot() -> AppSnapshot {
        let plan = vrc_core::plan::RecordingPlan::from_config(
            &Config::default(),
            Local::now(),
            Path::new("/tmp/vrc-shell-osc-test"),
        );
        AppSnapshot {
            state: State::Recording(vrc_core::state::RecordingSession {
                path: Path::new("/tmp/vrc-shell-osc-test/out.mp4").to_path_buf(),
                started_at: Local::now(),
                plan,
                resolved: vrc_core::state::ResolvedPath {
                    video: "pipewiresrc".into(),
                    convert: "vapostproc".into(),
                    encoder: "vah264enc".into(),
                    zero_copy: true,
                    cpu_fallback: false,
                },
                split_index: 0,
            }),
            ..AppSnapshot::default()
        }
    }

    #[test]
    fn osc_initial_state_follows_the_snapshot_including_immediate_mode() {
        let (osc_tx, _osc_rx) = unbounded();
        let dir = tempfile::tempdir().unwrap();
        let shell = Shell::for_test(dir.path(), false).with_osc(None, osc_tx);

        let mut snapshot = recording_snapshot();
        snapshot.audio_mic_enabled = false;
        snapshot.audio_vrchat_enabled = false;
        snapshot.audio_vrchat_system_audio = true;
        snapshot.immediate_mode = true;
        *shell.snapshot.write().unwrap() = snapshot;

        let state = shell.osc_initial_state();
        assert!(state.record);
        assert!(!state.mic);
        assert!(!state.vrchat_audio);
        assert!(state.vrchat_system_audio);
        assert!(state.immediate_mode);
    }

    #[test]
    fn disabling_osc_while_recording_clears_the_record_toggle_first() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let (osc_tx, _osc_rx) = unbounded();
        let mut enabled = OscConfig {
            enabled: true,
            listen_port: 0,
            vrchat_input_port: receiver.local_addr().unwrap().port(),
            ..OscConfig::default()
        };
        let service =
            OscService::start_with_source(enabled.clone(), osc_tx.clone(), false).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let mut shell = Shell::for_test(dir.path(), false).with_osc(Some(service), osc_tx);
        shell.osc_config = enabled.clone();
        *shell.snapshot.write().unwrap() = recording_snapshot();

        enabled.enabled = false;
        shell.config.osc = enabled;
        shell.restart_osc_if_changed();

        let mut buffer = [0_u8; 2048];
        let (len, _) = receiver
            .recv_from(&mut buffer)
            .expect("disabling OSC during a recording must write record=false");
        let packet = &buffer[..len];
        assert!(
            packet
                .windows(b"/avatar/parameters/VRCStreamCam_Record".len())
                .any(|window| window == b"/avatar/parameters/VRCStreamCam_Record"),
            "unexpected OSC packet: {packet:?}"
        );
        assert!(
            packet.ends_with(b",F\0\0"),
            "the record toggle must be cleared before the service shuts down: {packet:?}"
        );
        assert!(
            shell.current_osc().is_none(),
            "the disabled service must still be shut down"
        );
    }

    #[test]
    fn osc_bind_failure_is_retried_without_spinning() {
        let blocker = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let listen_port = blocker.local_addr().unwrap().port();
        let (osc_tx, _osc_rx) = unbounded();
        let dir = tempfile::tempdir().unwrap();
        let mut shell = Shell::for_test(dir.path(), false).with_osc(None, osc_tx);
        shell.config.osc = OscConfig {
            enabled: true,
            listen_port,
            vrchat_input_port: 9001,
            ..OscConfig::default()
        };
        shell.osc_config = shell.config.osc.clone();

        let now = Instant::now();
        shell.schedule_osc_retry_if_unavailable(now);
        let first_retry = shell.osc_retry_at.expect("a retry must be scheduled");
        assert!(first_retry > now, "startup must not retry immediately");

        shell.retry_osc_if_needed(first_retry);
        assert!(
            shell.current_osc().is_none(),
            "the port is still blocked by the test socket"
        );
        let second_retry = shell
            .osc_retry_at
            .expect("a failed retry must schedule another attempt");
        assert!(
            second_retry > first_retry,
            "retries must back off instead of spinning"
        );

        drop(blocker);
        shell.retry_osc_if_needed(second_retry);
        assert!(
            shell.current_osc().is_some(),
            "the listener must recover once the port is free"
        );
        assert!(
            shell.osc_retry_at.is_none(),
            "a successful retry must clear the schedule"
        );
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
    #[test]
    fn closing_first_run_writes_an_initial_config() {
        let dir = tempfile::tempdir().unwrap();
        let mut shell = Shell::for_test(dir.path(), false);
        assert!(shell.first_run);
        assert!(!config_path(shell.paths.as_ref()).exists());

        shell.finish_settings_window();

        assert!(!shell.first_run);
        assert!(
            config_path(shell.paths.as_ref()).exists(),
            "closing the first-run window must mark initialization"
        );
    }

    #[test]
    fn tray_bridge_stop_releases_a_live_sender() {
        let (tray_tx, tray_rx) = unbounded();
        let (commands_tx, _commands_rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_tray_bridge_with_stop(
            tray_rx,
            commands_tx,
            Arc::new(AtomicBool::new(false)),
            stop.clone(),
        );

        // Keep the tray sender alive: shutdown must not wait for disconnect.
        stop.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !handle.is_finished() {
            assert!(
                Instant::now() < deadline,
                "the tray bridge ignored its stop flag"
            );
            thread::sleep(Duration::from_millis(10));
        }
        handle.join().unwrap();
        drop(tray_tx);
    }

    #[test]
    fn tray_watcher_updates_while_the_shell_main_thread_is_blocked() {
        use std::sync::Mutex;

        #[derive(Default)]
        struct RecordingTray {
            models: Mutex<Vec<TrayModel>>,
        }
        impl TrayBackend for RecordingTray {
            fn set_model(&self, model: TrayModel) {
                self.models.lock().unwrap().push(model);
            }
        }

        let tray = Arc::new(RecordingTray::default());
        let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));
        let i18n = Arc::new(RwLock::new(I18n::new(Language::En)));
        let stop = Arc::new(AtomicBool::new(false));
        let (wake, watcher) =
            spawn_tray_watcher(tray.clone(), snapshot.clone(), i18n, stop.clone());

        // The shell main thread is "inside eframe" and never drains events.
        *snapshot.write().unwrap() = AppSnapshot {
            state: State::Error(vrc_core::state::ErrorState {
                kind: vrc_core::state::ErrorKind::Start,
                message_key: "error.other".to_string(),
                detail: "boom".to_owned(),
            }),
            ..AppSnapshot::default()
        };
        wake.try_send(()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if tray
                .models
                .lock()
                .unwrap()
                .iter()
                .any(|model| model.state == vrc_platform::tray::TrayState::Error)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the tray stayed stale while the shell was blocked"
            );
            thread::sleep(Duration::from_millis(10));
        }

        stop.store(true, Ordering::SeqCst);
        let mut handle = Some(watcher);
        join_bounded(&mut handle, Duration::from_secs(1), "test tray watcher");
    }

    #[test]
    fn queued_snapshots_coalesce_to_one_tray_update() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Clone)]
        struct CountingTray(Arc<AtomicUsize>);
        impl TrayBackend for CountingTray {
            fn set_model(&self, _model: TrayModel) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let mut shell =
            Shell::for_test(dir.path(), false).with_tray(Box::new(CountingTray(count.clone())));
        let stop = Arc::new(AtomicBool::new(false));
        let (wake, watcher) = spawn_tray_watcher(
            shell.tray.clone().unwrap(),
            shell.snapshot.clone(),
            shell.i18n.clone(),
            stop.clone(),
        );
        shell.tray_wake = Some(wake);
        shell.tray_watcher = Some(watcher);
        shell.tray_watch_stop = stop.clone();

        let events = (0..250)
            .map(|_| ShellEvent::Snapshot(AppSnapshot::default()))
            .collect();
        shell.apply_shell_events(events);

        let deadline = Instant::now() + Duration::from_secs(2);
        while count.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "the tray watcher never applied the snapshot"
            );
            thread::sleep(Duration::from_millis(10));
        }
        // Give the watcher time to drain any duplicate wakeups.
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "250 queued snapshots must coalesce into one tray model update"
        );

        stop.store(true, Ordering::SeqCst);
        shell.tray_wake = None;
        join_bounded(
            &mut shell.tray_watcher,
            Duration::from_secs(1),
            "test tray watcher",
        );
    }
}

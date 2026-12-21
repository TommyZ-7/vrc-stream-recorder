// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows platform construction for the application shell.
//!
//! The shell, controller, tray bridge, OSC service, and settings window are
//! shared with Linux. Only the recording inputs, notification transport,
//! tray implementation, and autostart registry entry differ here.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;

use crossbeam_channel::Sender;
use vrc_core::config::Config;
use vrc_core::encoder::Platform;
use vrc_core::error::StartError;
use vrc_gstpipe::engine::GstEngine;
use vrc_platform::AppPaths;
use vrc_platform::audio::{
    AudioInput, Notification, Notifier, OscSink, RealDiskSpace, SystemClock,
};
use vrc_platform::video::VideoInput;
use vrc_platform_windows::spout::VRC_SENDER_NAME;
use vrc_platform_windows::{
    WindowsAutostart, WindowsMicInput, WindowsNotifier, WindowsPaths, WindowsTray,
    WindowsVideoInput, WindowsVrchatAudio, bundled_plugin_dir, configure_plugin_path,
    ensure_windows_11, expected_plugin_dir, find_vrchat_processes, has_active_render_stream,
    has_spout2_plugin, install_quit_handler, plugin_search_paths, probe_spout_sender,
    show_error_dialog, validate_sender,
};
use vrc_ui::SharedUiContext;

use crate::commands::Command;
use crate::controller::ControllerDeps;

/// Build the controller's real Windows dependencies.
///
/// The shell owns notifications and OSC, so the controller receives no-op
/// sinks that never touch the tray or the network.
pub fn build_platform(
    paths: WindowsPaths,
    config: Config,
    test_source: bool,
) -> Result<ControllerDeps, StartError> {
    build_platform_with_registry(
        paths,
        config,
        test_source,
        crate::update::GuiRegistry::default(),
    )
}

/// Build controller dependencies bound to the daemon's GUI PID registry.
pub fn build_platform_with_registry(
    paths: WindowsPaths,
    config: Config,
    test_source: bool,
    gui_registry: crate::update::GuiRegistry,
) -> Result<ControllerDeps, StartError> {
    if test_source && !cfg!(feature = "test-source") {
        return Err(StartError::Other(
            "--test-source requires a build with the `test-source` feature".to_owned(),
        ));
    }

    let update = crate::update::platform_backend_with_registry(paths.cache_dir(), gui_registry);

    Ok(ControllerDeps {
        config,
        paths: Box::new(paths),
        video: select_video(test_source),
        vrchat_audio: select_vrchat_audio(test_source),
        mic_audio: select_mic_audio(test_source),
        engine: Box::new(GstEngine::new()?),
        notifier: Box::new(NoopNotifier),
        osc: Box::new(NoopOsc),
        clock: Box::new(SystemClock),
        disk: Box::new(RealDiskSpace),
        update,
    })
}

/// Run the headless recording daemon on Windows.
pub fn run_daemon(args: crate::daemon::DaemonArgs) -> ExitCode {
    if args.test_source && !cfg!(feature = "test-source") {
        eprintln!("--test-source requires a build with the `test-source` feature");
        return ExitCode::from(2);
    }

    if let Err(err) = ensure_windows_11() {
        let detail =
            format!("VRC Stream Recorder requires Windows 11 (build 22000 or later).\n\n{err}");
        eprintln!("{detail}");
        show_error_dialog("VRC Stream Recorder", &detail);
        return ExitCode::from(3);
    }

    let _bundled_plugins = configure_bundled_plugins();
    if let Err(err) = vrc_gstpipe::init() {
        eprintln!("GStreamer initialization failed: {err}");
        return ExitCode::FAILURE;
    }
    let diagnostics = Arc::new(vrc_diagnostics::Diagnostics::new(2000));
    if let Err(err) = vrc_diagnostics::init_logging(diagnostics.clone(), args.debug) {
        eprintln!("failed to install the diagnostics logger: {err}");
    }
    log::info!(
        "GStreamer {} initialized (build API 1.24)",
        vrc_gstpipe::runtime_version()
    );

    let paths = WindowsPaths::from_env();
    let first_run = !paths.config_file().exists();
    let (mut config, config_error) = Config::load_or_default(&paths.config_file());
    if let Some(err) = config_error {
        log::warn!("failed to load config, using defaults: {err}");
    }
    if first_run && autostart(paths.clone()).is_enabled() {
        config.system.autostart = true;
    }

    if let Err(err) = crate::process::ensure_runtime_dir(&paths.runtime_dir()) {
        log::warn!("failed to prepare the runtime directory: {err}");
    }
    let endpoint = vrc_ipc::daemon_endpoint(&paths.runtime_dir());
    let listener = match vrc_ipc::FrameListener::bind(&endpoint) {
        Ok(listener) => Some(listener),
        Err(vrc_ipc::IpcError::AlreadyRunning) => return ExitCode::SUCCESS,
        Err(err) => {
            log::warn!("daemon IPC listener unavailable: {err}");
            None
        }
    };

    let gui_registry = crate::update::GuiRegistry::new();
    let deps = match build_platform_with_registry(
        paths.clone(),
        config.clone(),
        args.test_source,
        gui_registry.clone(),
    ) {
        Ok(deps) => deps,
        Err(err) => {
            eprintln!("failed to initialize the recording platform: {err}");
            return ExitCode::FAILURE;
        }
    };

    let language = vrc_core::config::Language::resolve(
        config.system.language,
        sys_locale::get_locale().as_deref(),
    );
    let i18n = Arc::new(RwLock::new(vrc_core::i18n::I18n::new(language)));

    let (osc_tx, osc_rx) = crossbeam_channel::unbounded();
    let osc_state = vrc_osc::OscInitialState::current(
        false,
        config.audio.mic_enabled,
        config.audio.vrchat_enabled,
        config.audio.vrchat_system_audio,
        config.system.immediate_mode,
    );
    let (osc_service, osc_startup_error) = if config.osc.enabled {
        match vrc_osc::OscService::start_with_state(config.osc.clone(), osc_tx.clone(), osc_state) {
            Ok(service) => (Some(service), None),
            Err(err) => {
                log::warn!("OSC is unavailable: {err}");
                (None, Some(err))
            }
        }
    } else {
        (None, None)
    };

    let (tray_tx, tray_rx) = crossbeam_channel::unbounded();
    let initial_model = {
        let snapshot = vrc_core::state::AppSnapshot::default();
        let i18n = i18n.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::shell::tray_model(&snapshot, &i18n)
    };
    let (tray, balloons): (Option<Box<dyn vrc_platform::tray::TrayBackend>>, _) =
        match WindowsTray::new(Arc::new(Mutex::new(initial_model)), tray_tx) {
            Ok(tray) => {
                let balloons = tray.balloon_sender();
                (Some(Box::new(tray)), Some(balloons))
            }
            Err(err) => {
                log::warn!("system tray unavailable: {err}");
                (None, None)
            }
        };

    let notifier: Arc<dyn Notifier> =
        Arc::new(WindowsNotifier::new(i18n.clone(), balloons));
    let autostart_manager = autostart(paths.clone());
    let autostart_callback: crate::daemon::runtime::AutostartFn =
        Box::new(move |enabled| autostart_manager.set(enabled).map_err(|err| err.to_string()));

    let exe = std::env::current_exe()
        .unwrap_or_else(|_| PathBuf::from("vrc-stream-recorder.exe"));
    let settings_launcher: Arc<dyn crate::daemon::SettingsLauncher> = Arc::new(
        crate::daemon::settings_launcher::ProcessSettingsLauncher::new(
            exe,
            paths.runtime_dir(),
        ),
    );
    let parts = crate::daemon::DaemonParts {
        controller_deps: deps,
        paths: Box::new(paths),
        diagnostics,
        i18n,
        tray,
        tray_rx,
        notifier: Some(notifier),
        autostart: Some(autostart_callback),
        settings_launcher,
        listener,
        osc_service,
        osc_tx,
        osc_rx,
        osc_startup_error,
        install_signal_handlers: true,
        gui_registry,
    };
    crate::daemon::run(parts)
}

/// Run the settings GUI process on Windows.
pub fn run_gui(args: crate::args::GuiArgs) -> ExitCode {
    if args.test_source && !cfg!(feature = "test-source") {
        eprintln!("--test-source requires a build with the `test-source` feature");
        return ExitCode::from(2);
    }
    if let Err(err) = ensure_windows_11() {
        let detail =
            format!("VRC Stream Recorder requires Windows 11 (build 22000 or later).\n\n{err}");
        eprintln!("{detail}");
        show_error_dialog("VRC Stream Recorder", &detail);
        return ExitCode::from(3);
    }
    let paths = WindowsPaths::from_env();
    crate::gui::launcher::run_settings_process(&args, Arc::new(paths))
}

/// Run the no-role launch logic on Windows.
pub fn run_launcher(args: crate::args::LauncherArgs) -> ExitCode {
    if args.test_source && !cfg!(feature = "test-source") {
        eprintln!("--test-source requires a build with the `test-source` feature");
        return ExitCode::from(2);
    }
    if let Err(err) = ensure_windows_11() {
        let detail =
            format!("VRC Stream Recorder requires Windows 11 (build 22000 or later).\n\n{err}");
        eprintln!("{detail}");
        show_error_dialog("VRC Stream Recorder", &detail);
        return ExitCode::from(3);
    }
    let paths = WindowsPaths::from_env();
    crate::gui::launcher::run_launcher(&args, Arc::new(paths))
}

/// Forward Windows session-end/quit control events to the controller.
pub fn spawn_daemon_signal_bridge(
    commands: Sender<crate::commands::Command>,
) -> Option<JoinHandle<()>> {
    let events = match install_quit_handler() {
        Ok(events) => events,
        Err(err) => {
            log::warn!("console shutdown handling is unavailable: {err}");
            return None;
        }
    };
    Some(std::thread::spawn(move || {
        while events.recv().is_ok() {
            log::info!("received a session-end/quit event; finalizing and quitting");
            if commands.send(crate::commands::Command::Quit).is_err() {
                break;
            }
        }
    }))
}

/// Autostart manager for the current executable.
pub fn autostart(_paths: WindowsPaths) -> WindowsAutostart {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("vrc-stream-recorder.exe"));
    WindowsAutostart::new(exe)
}

/// Apply the bundled GStreamer plugin directories before `gst::init`.
pub fn configure_bundled_plugins() -> Option<PathBuf> {
    configure_plugin_path()
}

/// Print the `--check` environment report for Windows.
///
/// Required elements come from [`vrc_gstpipe::check`]. A missing Spout2 sender
/// or VRChat process is reported but does not fail the check because the user
/// may run it before starting VRChat. Only the exact no-sender error is treated
/// as "unavailable"; every other probe failure (HDR, unsupported format or
/// size, device error, timeout) is a validation failure and exits 1.
pub fn check_command() -> ExitCode {
    let report = vrc_gstpipe::check(Platform::Windows);

    println!("Platform: Windows");
    println!("GStreamer: {}", report.gstreamer_version);
    println!("Missing: {:?}", report.missing_required);
    println!("Optional: {:?}", report.missing_optional);
    println!("Encoders: {:?}", report.encoders);
    println!("AAC: {}", report.aac.as_deref().unwrap_or("none"));
    print_plugin_paths();

    let sender_state = print_spout_sender();
    print_vrchat_processes();

    if report.missing_required.is_empty()
        && report.aac.is_some()
        && sender_state != SenderState::Invalid
    {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Print bundled and configured plugin directories.
fn print_plugin_paths() {
    match bundled_plugin_dir() {
        Some(dir) => println!(
            "Bundled plugins: {} ({}: {})",
            dir.display(),
            vrc_platform_windows::SPOUT2_PLUGIN_FILE,
            if has_spout2_plugin(&dir) { "yes" } else { "no" }
        ),
        None => {
            let expected = expected_plugin_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|| {
                    format!("<exe>\\{}\\", vrc_platform_windows::BUNDLED_PLUGIN_SUBDIR)
                });
            println!("Bundled plugins: not found (expected {expected})");
        }
    }

    let paths = plugin_search_paths();
    if paths.is_empty() {
        println!("Plugin search paths: none");
    } else {
        println!("Plugin search paths:");
        for path in paths {
            println!(
                "  {} (exists: {}, gstspout2.dll: {})",
                path.display(),
                path.is_dir(),
                has_spout2_plugin(&path)
            );
        }
    }
}

/// Result of probing the configured Spout2 sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SenderState {
    /// No sender is currently publishing `VRCSender1`.
    Unavailable,
    /// The sender exists but fails the recording preflight policy.
    Invalid,
    /// The sender exists and passes validation.
    Valid,
}

/// Whether `error` is the known "sender was not found" probe result.
///
/// `spout::map_probe_error` maps that one GStreamer message to
/// `VideoUnavailable` with the bare sender name. Every other probe error is
/// either a different variant (HDR, resolution, timeout, GStreamer error) or a
/// `VideoUnavailable` with a detail suffix and must fail `--check`.
fn is_missing_sender(error: &StartError) -> bool {
    matches!(
        error,
        StartError::VideoUnavailable(detail) if detail == VRC_SENDER_NAME
    )
}

/// Probe and print the VRChat Spout2 sender.
fn print_spout_sender() -> SenderState {
    match probe_spout_sender(VRC_SENDER_NAME) {
        Ok(info) => {
            println!(
                "Spout sender: {} {}x{} {:?} adapter LUID 0x{:x}",
                info.name, info.width, info.height, info.format, info.adapter_luid
            );

            match validate_sender(&info) {
                Ok(()) => {
                    println!("Spout sender validation: ok");
                    SenderState::Valid
                }
                Err(err) => {
                    println!("Spout sender validation: failed ({})", err.detail());
                    SenderState::Invalid
                }
            }
        }
        Err(err) if is_missing_sender(&err) => {
            println!("Spout sender: unavailable ({VRC_SENDER_NAME} was not found)");
            SenderState::Unavailable
        }
        Err(err) => {
            println!("Spout sender validation: failed ({})", err.detail());
            SenderState::Invalid
        }
    }
}

/// Print VRChat processes and whether each has an active render session.
fn print_vrchat_processes() {
    let processes = find_vrchat_processes();
    if processes.is_empty() {
        println!("VRChat: not running");
        return;
    }

    for process in processes {
        match has_active_render_stream(process.pid) {
            Ok(true) => println!(
                "VRChat: {} (PID {}) audio session active",
                process.name, process.pid
            ),
            Ok(false) => println!(
                "VRChat: {} (PID {}) audio session inactive",
                process.name, process.pid
            ),
            Err(err) => println!(
                "VRChat: {} (PID {}) audio session unavailable ({err})",
                process.name, process.pid
            ),
        }
    }
}

/// Bridge Windows console control events to a graceful controller quit.
///
/// The returned thread is detached by [`std::mem::drop`] at process exit; the
/// controller still gets the quit command and finalizes an active recording.
pub fn spawn_signal_bridge(
    commands: Sender<Command>,
    ui_context: SharedUiContext,
) -> Option<JoinHandle<()>> {
    let events = match install_quit_handler() {
        Ok(events) => events,
        Err(err) => {
            log::warn!("console shutdown handling is unavailable: {err}");
            return None;
        }
    };

    Some(std::thread::spawn(move || {
        while events.recv().is_ok() {
            log::info!("received a console control event; finalizing and quitting");
            vrc_ui::request_close(&ui_context);
            if commands.send(Command::Quit).is_err() {
                break;
            }
        }
    }))
}

#[cfg(feature = "test-source")]
fn select_video(test_source: bool) -> Arc<dyn VideoInput> {
    if test_source {
        Arc::new(vrc_platform_windows::WindowsTestVideoInput::new())
    } else {
        Arc::new(WindowsVideoInput::new())
    }
}

#[cfg(not(feature = "test-source"))]
fn select_video(_test_source: bool) -> Arc<dyn VideoInput> {
    Arc::new(WindowsVideoInput::new())
}

#[cfg(feature = "test-source")]
fn select_vrchat_audio(test_source: bool) -> Box<dyn AudioInput> {
    if test_source {
        Box::new(vrc_platform_windows::WindowsTestAudioInput::new("vrchat"))
    } else {
        Box::new(WindowsVrchatAudio::new())
    }
}

#[cfg(not(feature = "test-source"))]
fn select_vrchat_audio(_test_source: bool) -> Box<dyn AudioInput> {
    Box::new(WindowsVrchatAudio::new())
}

#[cfg(feature = "test-source")]
fn select_mic_audio(test_source: bool) -> Box<dyn AudioInput> {
    if test_source {
        Box::new(vrc_platform_windows::WindowsTestAudioInput::new("mic"))
    } else {
        Box::new(WindowsMicInput)
    }
}

#[cfg(not(feature = "test-source"))]
fn select_mic_audio(_test_source: bool) -> Box<dyn AudioInput> {
    Box::new(WindowsMicInput)
}

/// Controller notifier placeholder: the shell applies `Notify` effects.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopNotifier;

impl Notifier for NoopNotifier {
    fn notify(&self, _notification: &Notification) {}
}

/// OSC placeholder: the shell owns the real service.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopOsc;

impl OscSink for NoopOsc {
    fn set_record(&self, _on: bool) {}
}

/// Attach a Windows GUI build to the launching terminal for CLI output.
pub fn attach_parent_console() {
    vrc_platform_windows::attach_parent_console();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_no_sender_error_is_unavailable() {
        assert!(is_missing_sender(&StartError::VideoUnavailable(
            VRC_SENDER_NAME.to_owned()
        )));
    }

    #[test]
    fn probe_and_validation_failures_are_not_missing() {
        for error in [
            StartError::VideoHdrUnsupported,
            StartError::VideoResolutionUnsupported {
                width: 640,
                height: 360,
            },
            StartError::Timeout("Spout sender probe"),
            StartError::GstInitFailed("registry unavailable".to_owned()),
            StartError::VideoUnavailable(format!(
                "{VRC_SENDER_NAME}: unsupported sender format BGRx"
            )),
            StartError::VideoUnavailable(format!("{VRC_SENDER_NAME} was not found")),
        ] {
            assert!(
                !is_missing_sender(&error),
                "{error:?} must fail the check, not be treated as a missing sender"
            );
        }
    }
}

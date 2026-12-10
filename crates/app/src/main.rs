// SPDX-License-Identifier: GPL-3.0-or-later

//! Application entry point.

#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use std::process::ExitCode;

use vrc_app::shell::{AppArgs, AppArgsError, ApplyUpdateArgs};

fn main() -> ExitCode {
    // A Windows GUI build has no console by default. Attach to the launching
    // terminal before argument errors or `--check`/`--debug` need to print.
    #[cfg(target_os = "windows")]
    vrc_app::platform_windows::attach_parent_console();

    let args = match AppArgs::parse_from(std::env::args_os()) {
        Ok(args) => args,
        Err(AppArgsError::Help) => {
            println!("{}", AppArgs::usage());
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("error: {error}");
            eprintln!("{}", AppArgs::usage());
            return ExitCode::from(2);
        }
    };

    if let Some(update) = &args.apply_update {
        return run_update_helper(update);
    }

    run_app(args)
}

#[cfg(target_os = "linux")]
fn run_update_helper(args: &ApplyUpdateArgs) -> ExitCode {
    match vrc_app::update_helper::run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("update helper failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn run_update_helper(_args: &ApplyUpdateArgs) -> ExitCode {
    eprintln!("portable updates are supported only on Linux");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn run_app(args: AppArgs) -> ExitCode {
    use std::sync::{Arc, Mutex, RwLock};

    use crossbeam_channel::unbounded;
    use vrc_app::commands::Command;
    use vrc_app::controller::Controller;
    use vrc_app::immediate::spawn_signal_watcher;
    use vrc_app::platform_linux;
    use vrc_app::shell::{
        Shell, ShellEvent, spawn_controller_with_remote, spawn_osc_bridge, spawn_signal_bridge,
        tray_model,
    };
    use vrc_core::config::Config;
    use vrc_core::state::AppSnapshot;
    use vrc_diagnostics::{Diagnostics, init_logging};
    use vrc_ipc::IpcListener;
    use vrc_osc::{OscInitialState, OscService};
    use vrc_platform::AppPaths;
    use vrc_platform::tray::TrayCommand;
    use vrc_platform_linux::{LinuxNotifier, LinuxPaths, LinuxTray};

    if let Err(err) = vrc_gstpipe::init() {
        eprintln!("GStreamer initialization failed: {err}");
        return ExitCode::FAILURE;
    }

    let diagnostics = Arc::new(Diagnostics::new(2000));
    if let Err(err) = init_logging(diagnostics.clone(), args.debug) {
        eprintln!("failed to install the diagnostics logger: {err}");
    }
    log::info!(
        "GStreamer {} initialized (build API 1.24)",
        vrc_gstpipe::runtime_version()
    );

    if args.check {
        return platform_linux::check_command();
    }

    if args.test_source && !cfg!(feature = "test-source") {
        eprintln!("--test-source requires a build with the `test-source` feature");
        return ExitCode::from(2);
    }

    let paths = LinuxPaths::from_env();
    let (config, config_error) = Config::load_or_default(&paths.config_file());
    if let Some(err) = config_error {
        log::warn!("failed to load config, using defaults: {err}");
    }

    let socket_path = paths.runtime_dir().join("vrc-stream-recorder.sock");
    let ipc = match IpcListener::bind(&socket_path) {
        Ok(listener) => Some(listener),
        Err(vrc_ipc::IpcError::AlreadyRunning) => {
            // `IpcListener::bind` already sent `ShowSettings` to the running
            // instance while probing the socket; do not send a second one.
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            log::warn!("single-instance listener unavailable: {err}");
            None
        }
    };

    let deps = match platform_linux::build_platform(paths.clone(), config.clone(), args.test_source)
    {
        Ok(deps) => deps,
        Err(err) => {
            eprintln!("failed to initialize the recording platform: {err}");
            return ExitCode::FAILURE;
        }
    };

    let (commands_tx, commands_rx) = unbounded::<Command>();
    let (events_tx, events_rx) = unbounded::<ShellEvent>();
    let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));

    let (osc_tx, osc_rx) = unbounded();
    let _osc_bridge = spawn_osc_bridge(osc_rx, commands_tx.clone());
    let osc_state = OscInitialState::current(
        false,
        config.audio.mic_enabled,
        config.audio.vrchat_enabled,
        config.audio.vrchat_system_audio,
        config.system.immediate_mode,
    );
    let (osc_service, osc_startup_error) = if config.osc.enabled {
        match OscService::start_with_state(config.osc.clone(), osc_tx.clone(), osc_state) {
            Ok(service) => (Some(service), None),
            Err(err) => {
                log::warn!("OSC is unavailable: {err}");
                (None, Some(err))
            }
        }
    } else {
        (None, None)
    };

    let (tray_tx, tray_rx) = unbounded::<TrayCommand>();

    let mut shell = Shell::new(
        config,
        Box::new(paths.clone()),
        ipc,
        commands_tx.clone(),
        snapshot.clone(),
        tray_rx,
        events_rx,
    );
    let remote_tx = shell
        .remote_effects_sender()
        .expect("a freshly built shell always owns the remote effects sender");
    let video = deps.video.clone();
    let controller = Controller::new(deps);
    let ui_context = shell.ui_context_handle();
    let controller_thread = spawn_controller_with_remote(
        controller,
        commands_rx,
        events_tx,
        snapshot.clone(),
        remote_tx,
        ui_context,
    );

    shell = shell
        .with_controller_thread(controller_thread)
        .with_osc(osc_service, osc_tx)
        .with_diagnostics(diagnostics)
        .with_launched_by_autostart(args.autostart)
        .with_show_settings(args.show_settings);

    // Watch from startup regardless of immediate mode so enabling it can act
    // on an already-present Spout sender. The handle lives until `run` returns.
    let _immediate_watcher = spawn_signal_watcher(video, commands_tx.clone());
    let _signal_thread = spawn_signal_bridge(commands_tx, shell.ui_context_handle());

    if let Some(err) = osc_startup_error {
        shell = shell.with_osc_startup_error(err);
    }

    let i18n = shell.i18n_handle();
    shell = shell.with_notifier(Box::new(LinuxNotifier::new(i18n.clone())));

    let initial_model = {
        let snapshot = snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let i18n = i18n.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        tray_model(&snapshot, &i18n)
    };

    match LinuxTray::new(Arc::new(Mutex::new(initial_model)), tray_tx) {
        Ok(tray) => shell = shell.with_tray(Box::new(tray)),
        Err(err) => log::warn!("system tray unavailable: {err}"),
    }

    let autostart = platform_linux::autostart(paths);
    shell =
        shell.with_autostart(move |enabled| autostart.set(enabled).map_err(|err| err.to_string()));

    shell.run()
}

#[cfg(target_os = "windows")]
fn run_app(args: AppArgs) -> ExitCode {
    use std::sync::{Arc, Mutex, RwLock};

    use crossbeam_channel::unbounded;
    use vrc_app::commands::Command;
    use vrc_app::controller::Controller;
    use vrc_app::immediate::spawn_signal_watcher;
    use vrc_app::platform_windows;
    use vrc_app::shell::{
        Shell, ShellEvent, spawn_controller_with_remote, spawn_osc_bridge, tray_model,
    };
    use vrc_core::config::Config;
    use vrc_core::state::AppSnapshot;
    use vrc_diagnostics::{Diagnostics, init_logging};
    use vrc_ipc::IpcListener;
    use vrc_osc::{OscInitialState, OscService};
    use vrc_platform::tray::TrayCommand;
    use vrc_platform_windows::{
        WindowsNotifier, WindowsPaths, WindowsTray, ensure_windows_11, show_error_dialog,
    };

    // `--check` is a CLI command: run it before the GUI-only Windows 11 gate
    // and error dialog so a terminal invocation always prints its report.
    if is_check_command(&args) {
        let _ = platform_windows::configure_bundled_plugins();
        if let Err(err) = vrc_gstpipe::init() {
            eprintln!("GStreamer initialization failed: {err}");
            return ExitCode::FAILURE;
        }
        let diagnostics = Arc::new(Diagnostics::new(2000));
        if let Err(err) = init_logging(diagnostics, args.debug) {
            eprintln!("failed to install the diagnostics logger: {err}");
        }
        return platform_windows::check_command();
    }

    // The Windows 11 gate runs before GStreamer or any window is created.
    if let Err(err) = ensure_windows_11() {
        let detail =
            format!("VRC Stream Recorder requires Windows 11 (build 22000 or later).\n\n{err}");
        eprintln!("{detail}");
        show_error_dialog("VRC Stream Recorder", &detail);
        return ExitCode::from(3);
    }

    // Set the bundled plugin directories before GStreamer scans them.
    let bundled_plugins = platform_windows::configure_bundled_plugins();
    if let Some(dir) = &bundled_plugins {
        log::debug!("using bundled GStreamer plugins from {}", dir.display());
    }

    if let Err(err) = vrc_gstpipe::init() {
        eprintln!("GStreamer initialization failed: {err}");
        return ExitCode::FAILURE;
    }

    let diagnostics = Arc::new(Diagnostics::new(2000));
    if let Err(err) = init_logging(diagnostics.clone(), args.debug) {
        eprintln!("failed to install the diagnostics logger: {err}");
    }
    log::info!(
        "GStreamer {} initialized (build API 1.24)",
        vrc_gstpipe::runtime_version()
    );

    if args.test_source && !cfg!(feature = "test-source") {
        eprintln!("--test-source requires a build with the `test-source` feature");
        return ExitCode::from(2);
    }

    let paths = WindowsPaths::from_env();
    let first_run = !paths.config_file().exists();
    let (mut config, config_error) = Config::load_or_default(&paths.config_file());
    if let Some(err) = config_error {
        log::warn!("failed to load config, using defaults: {err}");
    }
    // The Windows installer may have created the per-user Run entry before the
    // first launch. Adopt it into the in-memory config so the first-run window
    // does not delete the user's installer choice. The config is persisted when
    // the user saves (or when the first-run window is closed).
    if first_run && platform_windows::autostart(paths.clone()).is_enabled() {
        config.system.autostart = true;
    }

    let ipc = match IpcListener::bind(&vrc_platform_windows::pipe_path()) {
        Ok(listener) => Some(listener),
        Err(vrc_ipc::IpcError::AlreadyRunning) => {
            // `IpcListener::bind` already sent `ShowSettings` to the running
            // instance while probing the pipe; do not send a second one.
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            log::warn!("single-instance listener unavailable: {err}");
            None
        }
    };

    let deps =
        match platform_windows::build_platform(paths.clone(), config.clone(), args.test_source) {
            Ok(deps) => deps,
            Err(err) => {
                eprintln!("failed to initialize the recording platform: {err}");
                return ExitCode::FAILURE;
            }
        };

    let (commands_tx, commands_rx) = unbounded::<Command>();
    let (events_tx, events_rx) = unbounded::<ShellEvent>();
    let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));

    let (osc_tx, osc_rx) = unbounded();
    let _osc_bridge = spawn_osc_bridge(osc_rx, commands_tx.clone());
    let osc_state = OscInitialState::current(
        false,
        config.audio.mic_enabled,
        config.audio.vrchat_enabled,
        config.audio.vrchat_system_audio,
        config.system.immediate_mode,
    );
    let (osc_service, osc_startup_error) = if config.osc.enabled {
        match OscService::start_with_state(config.osc.clone(), osc_tx.clone(), osc_state) {
            Ok(service) => (Some(service), None),
            Err(err) => {
                log::warn!("OSC is unavailable: {err}");
                (None, Some(err))
            }
        }
    } else {
        (None, None)
    };

    let (tray_tx, tray_rx) = unbounded::<TrayCommand>();

    let mut shell = Shell::new(
        config,
        Box::new(paths.clone()),
        ipc,
        commands_tx.clone(),
        snapshot.clone(),
        tray_rx,
        events_rx,
    );
    let remote_tx = shell
        .remote_effects_sender()
        .expect("a freshly built shell always owns the remote effects sender");
    let video = deps.video.clone();
    let controller = Controller::new(deps);
    let ui_context = shell.ui_context_handle();
    let controller_thread = spawn_controller_with_remote(
        controller,
        commands_rx,
        events_tx,
        snapshot.clone(),
        remote_tx,
        ui_context,
    );

    shell = shell
        .with_controller_thread(controller_thread)
        .with_osc(osc_service, osc_tx)
        .with_diagnostics(diagnostics)
        .with_launched_by_autostart(args.autostart)
        .with_show_settings(args.show_settings);

    // Watch from startup regardless of immediate mode so enabling it can act
    // on an already-present Spout sender. The handle lives until `run` returns.
    let _immediate_watcher = spawn_signal_watcher(video, commands_tx.clone());
    let _signal_thread =
        platform_windows::spawn_signal_bridge(commands_tx, shell.ui_context_handle());

    if let Some(err) = osc_startup_error {
        shell = shell.with_osc_startup_error(err);
    }

    let i18n = shell.i18n_handle();
    let initial_model = {
        let snapshot = snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let i18n = i18n.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        tray_model(&snapshot, &i18n)
    };

    let balloons = match WindowsTray::new(Arc::new(Mutex::new(initial_model)), tray_tx) {
        Ok(tray) => {
            let balloons = tray.balloon_sender();
            shell = shell.with_tray(Box::new(tray));
            Some(balloons)
        }
        Err(err) => {
            log::warn!("system tray unavailable: {err}");
            None
        }
    };

    shell = shell.with_notifier(Box::new(WindowsNotifier::new(i18n, balloons)));

    let autostart = platform_windows::autostart(paths);
    shell =
        shell.with_autostart(move |enabled| autostart.set(enabled).map_err(|err| err.to_string()));

    shell.run()
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn run_app(_args: AppArgs) -> ExitCode {
    eprintln!("VRC Stream Recorder is not supported on this platform yet");
    ExitCode::FAILURE
}

/// `--check` is handled before the Windows GUI gate.
#[cfg(any(target_os = "windows", test))]
fn is_check_command(args: &AppArgs) -> bool {
    args.check
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_is_handled_before_the_gui_gate() {
        let check = AppArgs::parse_from(["vrc-stream-recorder", "--check"]).unwrap();
        assert!(is_check_command(&check));

        let gui = AppArgs::parse_from(["vrc-stream-recorder"]).unwrap();
        assert!(!is_check_command(&gui));
    }
}

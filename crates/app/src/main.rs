// SPDX-License-Identifier: GPL-3.0-or-later

//! Application entry point.

#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use std::process::ExitCode;

use vrc_app::args::{AppArgs, AppArgsError, AppMode, GuiArgs, LauncherArgs};
use vrc_app::daemon::DaemonArgs;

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

    let debug = args.debug;
    let mode = match args.resolve_mode() {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("error: {error}");
            eprintln!("{}", AppArgs::usage());
            return ExitCode::from(2);
        }
    };

    match mode {
        AppMode::Check => run_check(debug),
        AppMode::UpdateHelper(update) => run_update_helper(&update),
        AppMode::Daemon(args) => run_daemon(args),
        AppMode::SettingsGui(args) => run_gui(args),
        AppMode::Launcher(args) => run_launcher(args),
    }
}

#[cfg(target_os = "linux")]
fn run_update_helper(args: &vrc_app::shell::ApplyUpdateArgs) -> ExitCode {
    match vrc_app::update_helper::run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("update helper failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn run_update_helper(_args: &vrc_app::shell::ApplyUpdateArgs) -> ExitCode {
    eprintln!("portable updates are supported only on Linux");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn run_check(debug: bool) -> ExitCode {
    use std::sync::Arc;

    use vrc_diagnostics::{Diagnostics, init_logging};
    let diagnostics = Arc::new(Diagnostics::new(2000));
    if let Err(err) = init_logging(diagnostics, debug) {
        eprintln!("failed to install the diagnostics logger: {err}");
    }
    if let Err(err) = vrc_gstpipe::init() {
        eprintln!("GStreamer initialization failed: {err}");
        return ExitCode::FAILURE;
    }
    vrc_app::platform_linux::check_command()
}

#[cfg(target_os = "windows")]
fn run_check(debug: bool) -> ExitCode {
    use std::sync::Arc;

    use vrc_diagnostics::{Diagnostics, init_logging};

    let _ = vrc_app::platform_windows::configure_bundled_plugins();
    if let Err(err) = vrc_gstpipe::init() {
        eprintln!("GStreamer initialization failed: {err}");
        return ExitCode::FAILURE;
    }
    let diagnostics = Arc::new(Diagnostics::new(2000));
    if let Err(err) = init_logging(diagnostics, debug) {
        eprintln!("failed to install the diagnostics logger: {err}");
    }
    vrc_app::platform_windows::check_command()
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn run_check(_debug: bool) -> ExitCode {
    eprintln!("VRC Stream Recorder is not supported on this platform yet");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn run_daemon(args: DaemonArgs) -> ExitCode {
    vrc_app::platform_linux::run_daemon(args)
}

#[cfg(target_os = "windows")]
fn run_daemon(args: DaemonArgs) -> ExitCode {
    vrc_app::platform_windows::run_daemon(args)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn run_daemon(_args: DaemonArgs) -> ExitCode {
    eprintln!("VRC Stream Recorder is not supported on this platform yet");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn run_gui(args: GuiArgs) -> ExitCode {
    vrc_app::platform_linux::run_gui(args)
}

#[cfg(target_os = "windows")]
fn run_gui(args: GuiArgs) -> ExitCode {
    vrc_app::platform_windows::run_gui(args)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn run_gui(_args: GuiArgs) -> ExitCode {
    eprintln!("VRC Stream Recorder is not supported on this platform yet");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn run_launcher(args: LauncherArgs) -> ExitCode {
    vrc_app::platform_linux::run_launcher(args)
}

#[cfg(target_os = "windows")]
fn run_launcher(args: LauncherArgs) -> ExitCode {
    vrc_app::platform_windows::run_launcher(args)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn run_launcher(_args: LauncherArgs) -> ExitCode {
    eprintln!("VRC Stream Recorder is not supported on this platform yet");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_is_separate_from_daemon_launch() {
        let check = AppArgs::parse_from(["vrc-stream-recorder", "--check"]).unwrap();
        assert!(matches!(check.resolve_mode(), Ok(AppMode::Check)));

        let launcher = AppArgs::parse_from(["vrc-stream-recorder"]).unwrap();
        assert!(matches!(launcher.resolve_mode(), Ok(AppMode::Launcher(_))));
        let _ = DaemonArgs::default();
    }
}

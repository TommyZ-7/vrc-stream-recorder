// SPDX-License-Identifier: GPL-3.0-or-later

//! Process-level GUI entry and no-role launcher behavior.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use vrc_core::config::Config;
use vrc_platform::AppPaths;
use vrc_ui::new_context_handle;

use crate::args::{GuiArgs, LauncherArgs};
use crate::gui::client::spawn_gui_session;
use crate::gui::focus::FocusListener;
use crate::process::{daemon_running, ensure_daemon, ensure_runtime_dir, launch_or_focus_settings};
use vrc_ipc::{IpcError, daemon_endpoint, gui_endpoint, send_focus_request};

const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(10);
const EXISTING_GUI_FOCUS_TIMEOUT: Duration = Duration::from_secs(2);

/// Run the settings GUI role in this process.
///
/// Ensures single GUI instance through the focus endpoint, opens the window
/// immediately in the Connecting state, and lets the session worker start the
/// daemon if needed. No GStreamer or controller setup happens here.
pub fn run_settings_process(args: &GuiArgs, paths: Arc<dyn AppPaths>) -> ExitCode {
    let diagnostics = Arc::new(vrc_diagnostics::Diagnostics::new(0));
    let _ = vrc_diagnostics::init_logging(diagnostics, args.debug);

    let runtime_dir = paths.runtime_dir();
    if let Err(err) = ensure_runtime_dir(&runtime_dir) {
        eprintln!("failed to prepare the runtime directory: {err}");
        return ExitCode::FAILURE;
    }

    let endpoint = gui_endpoint(&runtime_dir);
    let focus_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let context = new_context_handle();
    let listener =
        match FocusListener::spawn(endpoint.clone(), focus_requested.clone(), context.clone()) {
            Ok(listener) => listener,
            Err(IpcError::AlreadyRunning) => {
                return focus_existing_gui(&endpoint);
            }
            Err(err) => {
                eprintln!("failed to bind the settings GUI focus endpoint: {err}");
                return ExitCode::FAILURE;
            }
        };

    let mut session = spawn_gui_session(
        daemon_endpoint(&runtime_dir),
        args.test_source,
        paths,
        Config::default(),
    );
    session.focus_requested = focus_requested;
    session.context = context;
    let _ = args.show_settings;

    let result = vrc_ui::run_settings_window(session.deps());
    drop(session);
    drop(listener);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("failed to open the settings window: {err}");
            ExitCode::FAILURE
        }
    }
}

fn focus_existing_gui(endpoint: &Path) -> ExitCode {
    match send_focus_request(endpoint, EXISTING_GUI_FOCUS_TIMEOUT) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("existing settings GUI disappeared before it could be focused");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("existing settings GUI is unresponsive: {err}");
            ExitCode::FAILURE
        }
    }
}

/// High-level launch decision used by the no-role launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchPlan {
    OpenExistingSettings,
    StartDaemonThenSettings,
    StartDaemonOnly,
}

pub fn launch_plan(daemon_running: bool, config_missing: bool, autostart: bool) -> LaunchPlan {
    if autostart {
        return LaunchPlan::StartDaemonOnly;
    }
    if daemon_running {
        LaunchPlan::OpenExistingSettings
    } else if config_missing {
        LaunchPlan::StartDaemonThenSettings
    } else {
        LaunchPlan::StartDaemonOnly
    }
}

fn run_launcher_with(
    args: &LauncherArgs,
    daemon_running: bool,
    config_missing: bool,
    mut start_daemon: impl FnMut() -> Result<(), String>,
    mut open_settings: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    match launch_plan(daemon_running, config_missing, args.autostart) {
        LaunchPlan::OpenExistingSettings => open_settings(),
        LaunchPlan::StartDaemonThenSettings => {
            start_daemon()?;
            open_settings()
        }
        LaunchPlan::StartDaemonOnly => {
            if !daemon_running {
                start_daemon()?;
            }
            Ok(())
        }
    }
}

/// Run the no-role launcher process.
pub fn run_launcher(args: &LauncherArgs, paths: Arc<dyn AppPaths>) -> ExitCode {
    let diagnostics = Arc::new(vrc_diagnostics::Diagnostics::new(0));
    let _ = vrc_diagnostics::init_logging(diagnostics, args.debug);

    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(err) => {
            eprintln!("failed to resolve the application executable: {err}");
            return ExitCode::FAILURE;
        }
    };
    let runtime_dir = paths.runtime_dir();
    if let Err(err) = ensure_runtime_dir(&runtime_dir) {
        eprintln!("failed to prepare the runtime directory: {err}");
        return ExitCode::FAILURE;
    }
    let config_missing = !paths.config_dir().join("config.toml").exists();
    let running = daemon_running(&runtime_dir);

    let result = run_launcher_with(
        args,
        running,
        config_missing,
        || {
            ensure_daemon(&exe, &runtime_dir, args.test_source, DAEMON_START_TIMEOUT)
                .map_err(|err| err.to_string())
        },
        || launch_or_focus_settings(&exe, &runtime_dir).map_err(|err| err.to_string()),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("launch failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_starts_daemon_and_only_opens_settings_on_first_run_or_existing_daemon() {
        let args = LauncherArgs::default();

        // Existing daemon: only open/focus settings.
        let mut started = 0;
        let mut opened = 0;
        run_launcher_with(
            &args,
            true,
            false,
            || {
                started += 1;
                Ok(())
            },
            || {
                opened += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!((started, opened), (0, 1));

        // Missing daemon + missing config: start daemon then open settings.
        let mut started = 0;
        let mut opened = 0;
        run_launcher_with(
            &args,
            false,
            true,
            || {
                started += 1;
                Ok(())
            },
            || {
                opened += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!((started, opened), (1, 1));

        // Missing daemon + existing config: start daemon only.
        let mut started = 0;
        let mut opened = 0;
        run_launcher_with(
            &args,
            false,
            false,
            || {
                started += 1;
                Ok(())
            },
            || {
                opened += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!((started, opened), (1, 0));

        // Spawn failure reports an error and does not open settings.
        let mut opened = 0;
        let result = run_launcher_with(
            &args,
            false,
            true,
            || Err("cannot spawn".to_owned()),
            || {
                opened += 1;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(opened, 0);

        // Autostart semantics never open a window even if config is missing.
        let autostart = LauncherArgs {
            autostart: true,
            ..LauncherArgs::default()
        };
        let mut started = 0;
        let mut opened = 0;
        run_launcher_with(
            &autostart,
            false,
            true,
            || {
                started += 1;
                Ok(())
            },
            || {
                opened += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!((started, opened), (1, 0));
    }
}

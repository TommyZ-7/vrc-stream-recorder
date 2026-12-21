// SPDX-License-Identifier: GPL-3.0-or-later

//! Command-line arguments and launch-mode resolution.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use crate::daemon::DaemonArgs;

/// Startup flags accepted by the application binary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppArgs {
    /// Launched by the desktop autostart entry (daemon only).
    pub autostart: bool,
    /// Print the GStreamer environment report and exit.
    pub check: bool,
    /// Open the settings window explicitly.
    pub show_settings: bool,
    /// Use the synthetic test video and audio sources.
    pub test_source: bool,
    /// Echo diagnostics to stderr. `GST_DEBUG` is left untouched.
    pub debug: bool,
    /// Internal daemon role flag.
    pub daemon: bool,
    /// Internal settings-GUI role flag.
    pub settings: bool,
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
    /// Process IDs the helper must wait for before touching the files.
    pub wait_pids: Vec<u32>,
}

/// Arguments for the settings GUI process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuiArgs {
    pub test_source: bool,
    pub debug: bool,
    pub show_settings: bool,
}

/// Arguments for the no-role launcher process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LauncherArgs {
    pub test_source: bool,
    pub debug: bool,
    pub autostart: bool,
}

/// Resolved process role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppMode {
    Check,
    UpdateHelper(ApplyUpdateArgs),
    Daemon(DaemonArgs),
    SettingsGui(GuiArgs),
    Launcher(LauncherArgs),
}

impl AppArgs {
    /// Parse command-line arguments, skipping the program name.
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
                "--daemon" => parsed.daemon = true,
                "--settings" => parsed.settings = true,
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
                    let pid = value
                        .parse::<u32>()
                        .map_err(|_| AppArgsError::InvalidValue(arg.to_owned(), value))?;
                    update.wait_pids.push(pid);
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
            if update.wait_pids.is_empty() || update.wait_pids.contains(&0) {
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
         \x20 --autostart     Started by the desktop autostart entry (daemon only, never opens settings)\n\
         \x20 --check         Print the GStreamer environment report and exit\n\
         \x20 --show-settings Open the settings window at startup\n\
         \x20 --test-source   Use synthetic video and audio sources (test-source builds)\n\
         \x20 --debug         Echo diagnostics to stderr\n\
         \x20 --daemon        Internal: run the recording daemon in this process\n\
         \x20 --settings      Internal: run the settings GUI process\n\
         \x20 -h, --help      Print this help"
    }

    /// Resolve the process role, rejecting conflicting role flags.
    pub fn resolve_mode(&self) -> Result<AppMode, AppArgsError> {
        let daemon = self.daemon || self.autostart;
        let gui = self.settings || self.show_settings;
        let update = self.apply_update.is_some();

        let mut roles = Vec::new();
        if self.check {
            roles.push("--check");
        }
        if update {
            roles.push("--apply-update");
        }
        if daemon {
            roles.push(if self.daemon {
                "--daemon"
            } else {
                "--autostart"
            });
        }
        if gui {
            roles.push(if self.settings {
                "--settings"
            } else {
                "--show-settings"
            });
        }
        if roles.len() > 1 {
            return Err(AppArgsError::ConflictingRoles(roles.join(" + ")));
        }

        if self.check {
            Ok(AppMode::Check)
        } else if let Some(update) = self.apply_update.clone() {
            Ok(AppMode::UpdateHelper(update))
        } else if daemon {
            Ok(AppMode::Daemon(DaemonArgs {
                autostart: self.autostart,
                test_source: self.test_source,
                debug: self.debug,
            }))
        } else if gui {
            Ok(AppMode::SettingsGui(GuiArgs {
                test_source: self.test_source,
                debug: self.debug,
                show_settings: self.show_settings || self.settings,
            }))
        } else {
            Ok(AppMode::Launcher(LauncherArgs {
                test_source: self.test_source,
                debug: self.debug,
                autostart: self.autostart,
            }))
        }
    }
}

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

/// Why [`AppArgs::parse_from`] or mode resolution rejected the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppArgsError {
    /// An argument outside the documented flag set.
    UnknownArgument(String),
    /// An option was missing its value.
    MissingOption(String),
    /// An option had a value of the wrong type.
    InvalidValue(String, String),
    /// More than one launch role was requested.
    ConflictingRoles(String),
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
            AppArgsError::ConflictingRoles(roles) => {
                write!(f, "conflicting launch modes: {roles}")
            }
            AppArgsError::Help => write!(f, "help requested"),
        }
    }
}

impl std::error::Error for AppArgsError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_resolution_covers_all_flags_and_rejects_conflicts() {
        assert_eq!(
            AppArgs::parse_from(["app"])
                .unwrap()
                .resolve_mode()
                .unwrap(),
            AppMode::Launcher(LauncherArgs::default())
        );
        assert_eq!(
            AppArgs::parse_from(["app", "--check"])
                .unwrap()
                .resolve_mode()
                .unwrap(),
            AppMode::Check
        );
        let update = AppArgs::parse_from([
            "app",
            "--apply-update",
            "/tmp/a.tar.gz",
            "--target",
            "/tmp/root",
            "--wait-pid",
            "42",
        ])
        .unwrap()
        .resolve_mode()
        .unwrap();
        match update {
            AppMode::UpdateHelper(args) => assert_eq!(args.wait_pids, vec![42]),
            other => panic!("expected update helper, got {other:?}"),
        }
        let repeated = AppArgs::parse_from([
            "app",
            "--apply-update",
            "/tmp/a.tar.gz",
            "--target",
            "/tmp/root",
            "--wait-pid",
            "42",
            "--wait-pid",
            "43",
        ])
        .unwrap()
        .resolve_mode()
        .unwrap();
        match repeated {
            AppMode::UpdateHelper(args) => assert_eq!(args.wait_pids, vec![42, 43]),
            other => panic!("expected update helper, got {other:?}"),
        }

        assert_eq!(
            AppArgs::parse_from(["app", "--daemon", "--test-source"])
                .unwrap()
                .resolve_mode()
                .unwrap(),
            AppMode::Daemon(DaemonArgs {
                autostart: false,
                test_source: true,
                debug: false
            })
        );
        assert_eq!(
            AppArgs::parse_from(["app", "--autostart"])
                .unwrap()
                .resolve_mode()
                .unwrap(),
            AppMode::Daemon(DaemonArgs {
                autostart: true,
                ..DaemonArgs::default()
            })
        );
        assert_eq!(
            AppArgs::parse_from(["app", "--settings"])
                .unwrap()
                .resolve_mode()
                .unwrap(),
            AppMode::SettingsGui(GuiArgs {
                test_source: false,
                debug: false,
                show_settings: true
            })
        );
        assert_eq!(
            AppArgs::parse_from(["app", "--show-settings", "--debug"])
                .unwrap()
                .resolve_mode()
                .unwrap(),
            AppMode::SettingsGui(GuiArgs {
                test_source: false,
                debug: true,
                show_settings: true
            })
        );
        for conflict in [
            ["--check", "--daemon"],
            ["--check", "--show-settings"],
            ["--daemon", "--settings"],
            ["--autostart", "--show-settings"],
        ] {
            let args = AppArgs::parse_from(std::iter::once("app").chain(conflict)).unwrap();
            assert!(
                matches!(args.resolve_mode(), Err(AppArgsError::ConflictingRoles(_))),
                "expected conflict for {conflict:?}"
            );
        }
        let update_conflict = AppArgs::parse_from([
            "app",
            "--apply-update",
            "/tmp/a",
            "--target",
            "/tmp/r",
            "--wait-pid",
            "1",
            "--daemon",
        ])
        .unwrap();
        assert!(matches!(
            update_conflict.resolve_mode(),
            Err(AppArgsError::ConflictingRoles(_))
        ));
    }

    #[test]
    fn autostart_mode_never_opens_settings() {
        let mode = AppArgs::parse_from(["app", "--autostart"])
            .unwrap()
            .resolve_mode()
            .unwrap();
        match mode {
            AppMode::Daemon(args) => {
                assert!(args.autostart);
            }
            other => panic!("autostart must resolve to daemon-only, got {other:?}"),
        }
    }
}

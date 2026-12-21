// SPDX-License-Identifier: GPL-3.0-or-later

//! Application controller and command surface.
//!
//! The controller is synchronous so it can be driven from a worker thread by
//! the app shell and exercised directly by tests.

pub mod args;
pub mod commands;
pub mod controller;
pub mod daemon;
pub mod gui;
pub mod immediate;
#[cfg(target_os = "linux")]
pub mod platform_linux;
#[cfg(target_os = "windows")]
pub mod platform_windows;
pub mod process;
pub mod shell;
pub mod snapshot;
pub mod update;
#[cfg(target_os = "linux")]
pub mod update_helper;

pub use commands::{Command, StartOrigin, StopOrigin};
pub use controller::{
    Controller, ControllerDeps, ControllerInput, SaveConfigOutcome, SideEffect,
};
pub use args::{AppArgs, AppArgsError, AppMode, GuiArgs, LauncherArgs};
pub use shell::{Shell, ShellEvent, spawn_controller};
pub use process::{DetachedChild, LaunchError, ensure_daemon, launch_or_focus_settings, spawn_detached};
pub use snapshot::AppSnapshot;
pub use update::{ClientUpdateBackend, UpdateBackend};

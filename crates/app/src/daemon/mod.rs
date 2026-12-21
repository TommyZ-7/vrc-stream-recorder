// SPDX-License-Identifier: GPL-3.0-or-later

//! Headless recording daemon: owns recording, configuration, tray, OSC,
//! notifications, diagnostics, updates, and local IPC.

pub mod ipc_bridge;
pub mod runtime;
pub mod settings_launcher;

/// Startup arguments for the daemon process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonArgs {
    /// Launched by the desktop autostart entry.
    pub autostart: bool,
    /// Use synthetic test video and audio sources.
    pub test_source: bool,
    /// Echo diagnostics to stderr.
    pub debug: bool,
}

pub use runtime::{DaemonParts, run};
pub use settings_launcher::{SettingsLauncher, placeholder_settings_launcher};

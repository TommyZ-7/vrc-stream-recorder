// SPDX-License-Identifier: GPL-3.0-or-later

//! Asynchronous launching/focusing of the settings GUI process.

use std::sync::Arc;

/// Opens or focuses the separate settings GUI process.
///
/// Implementations must not block the daemon event loop; the daemon calls this
/// from its launcher worker thread and reports failures asynchronously.
pub trait SettingsLauncher: Send + Sync {
    /// Launch the settings GUI, or focus the existing one.
    fn open_settings(&self) -> Result<(), String>;
}

struct UnavailableLauncher;

impl SettingsLauncher for UnavailableLauncher {
    fn open_settings(&self) -> Result<(), String> {
        Err("settings launcher is not configured yet".to_owned())
    }
}

/// Placeholder used until the process launcher is wired in the launch task.
///
/// It never blocks; failures are reported asynchronously like real launch
/// failures so recording and tray commands keep working.
pub fn placeholder_settings_launcher() -> Arc<dyn SettingsLauncher> {
    Arc::new(UnavailableLauncher)
}

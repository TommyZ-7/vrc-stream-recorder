// SPDX-License-Identifier: GPL-3.0-or-later

//! egui settings window for VRC Stream Recorder.
//!
//! The crate is deliberately independent of `vrc-app`: the application
//! depends on this crate, and all shared state comes from `vrc_core`.

use std::sync::{Arc, Mutex};

pub mod app;
pub mod model;
pub mod state;
pub mod theme;

pub use app::{SettingsApp, UiDeps, run_settings_window};
pub use model::{Field, SettingsModel, UiAction};
pub use state::{
    ConnectionState, GuiState, SaveStatus, SharedGuiState, shared_gui_state,
};

/// Shared slot that holds the live egui context while the settings window is
/// open.
///
/// The shell owns one handle for the lifetime of the process. The window
/// stores its context on creation, which lets the shell or the signal handler
/// close a window that is blocking the main thread.
pub type SharedUiContext = Arc<Mutex<Option<eframe::egui::Context>>>;

/// Create an empty shared UI context slot.
pub fn new_context_handle() -> SharedUiContext {
    Arc::new(Mutex::new(None))
}

/// Ask the open settings window to close.
///
/// Returns `false` when no window is currently open. Safe to call from a
/// non-main thread: `egui::Context` is `Send + Sync` and queues the viewport
/// command for the next frame.
pub fn request_close(context: &SharedUiContext) -> bool {
    let context = context
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match context {
        Some(context) => {
            context.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_without_a_window_reports_false() {
        assert!(!request_close(&new_context_handle()));
    }

    #[test]
    fn closing_with_a_context_queues_a_close_command() {
        let handle = new_context_handle();
        *handle.lock().unwrap() = Some(eframe::egui::Context::default());
        assert!(request_close(&handle));
    }
}

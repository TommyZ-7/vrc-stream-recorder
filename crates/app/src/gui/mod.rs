// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings GUI process: eframe window plus a background IPC client.

pub mod actions;
pub mod client;
pub mod focus;
pub mod launcher;
pub mod state;

pub use client::{GuiSession, spawn_gui_session};
pub use focus::FocusListener;
pub use state::{ConnectionState, GuiState, SaveStatus, SharedGuiState};
pub use vrc_ui::{UiDeps, run_settings_window};

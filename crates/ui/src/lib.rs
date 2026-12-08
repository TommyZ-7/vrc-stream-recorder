// SPDX-License-Identifier: GPL-3.0-or-later

//! egui settings window for VRC Stream Recorder.
//!
//! The crate is deliberately independent of `vrc-app`: the application
//! depends on this crate, and all shared state comes from `vrc_core`.

pub mod app;
pub mod model;
pub mod theme;

pub use app::{SettingsApp, UiDeps, run_settings, run_settings_with_config};
pub use model::{Field, SettingsModel, UiAction};

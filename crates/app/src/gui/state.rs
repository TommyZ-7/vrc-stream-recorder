// SPDX-License-Identifier: GPL-3.0-or-later

//! GUI-process state cache types.
//!
//! The concrete data types live in `vrc-ui` so the egui crate can render them
//! without depending on `vrc-app`; this module is the app-facing re-export.

pub use vrc_ui::{
    ConnectionState, GuiState, SaveStatus, SharedGuiState, shared_gui_state,
};

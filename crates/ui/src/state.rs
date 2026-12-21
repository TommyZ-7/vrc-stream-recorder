// SPDX-License-Identifier: GPL-3.0-or-later

//! GUI-process state cache and IPC-facing status types.
//!
//! The settings window reads only this local snapshot. Network/process IPC is
//! owned by background session threads in `vrc-app`; the egui frame thread
//! never waits on the daemon.

use std::sync::{Arc, RwLock};

use vrc_core::config::{Config, ConfigFieldError};
use vrc_core::state::AppSnapshot;

/// Connection state of the settings GUI process to the recording daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected { daemon_pid: u32 },
    Disconnected { reason: String },
}

/// Result/status of the most recent config save request.
#[derive(Debug, Clone, PartialEq)]
pub enum SaveStatus {
    Idle,
    Pending { config: Config },
    Succeeded { config: Config, revision: u64 },
    Rejected { errors: Vec<ConfigFieldError> },
    Failed { message: String },
}

/// Local state cache owned by the GUI process.
#[derive(Debug, Clone, PartialEq)]
pub struct GuiState {
    pub snapshot: AppSnapshot,
    pub config: Config,
    pub config_revision: u64,
    /// Monotonic epoch incremented on the first State after each daemon
    /// connection, so a restarted daemon whose revision resets to 0 is still
    /// recognized as a new authoritative config source.
    pub config_epoch: u64,
    /// Whether the current connection has supplied its authoritative State.
    pub config_received: bool,
    pub connection: ConnectionState,
    pub save_status: SaveStatus,
    pub operation_error: Option<String>,
    pub diagnostics_text: String,
    pub closing: bool,
}

impl Default for GuiState {
    fn default() -> Self {
        Self {
            snapshot: AppSnapshot::default(),
            config: Config::default(),
            config_revision: 0,
            config_epoch: 0,
            config_received: false,
            connection: ConnectionState::Connecting,
            save_status: SaveStatus::Idle,
            operation_error: None,
            diagnostics_text: String::new(),
            closing: false,
        }
    }
}

pub type SharedGuiState = Arc<RwLock<GuiState>>;

/// Construct a shared GUI state cache for the connecting phase.
pub fn shared_gui_state(initial_config: Config) -> SharedGuiState {
    Arc::new(RwLock::new(GuiState {
        config: initial_config,
        ..GuiState::default()
    }))
}

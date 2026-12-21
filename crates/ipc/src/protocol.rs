// SPDX-License-Identifier: GPL-3.0-or-later

//! Versioned daemon/settings-GUI protocol types.

use serde::{Deserialize, Serialize};
use vrc_core::config::{Config, ConfigFieldError};
use vrc_core::state::AppSnapshot;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

pub type ClientId = u64;

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientRequest {
    Hello {
        protocol_version: u32,
        kind: ClientKind,
        pid: u32,
    },
    Command {
        request_id: u64,
        command: DaemonCommand,
    },
    GetDiagnostics {
        request_id: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientKind {
    SettingsGui,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DaemonCommand {
    Start,
    Stop,
    SaveConfig { config: Config },
    OpenFolder,
    CheckUpdate,
    ApplyUpdate,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CommandOutcome {
    Completed,
    ConfigSaved { revision: u64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CommandError {
    Rejected(String),
    InvalidConfig(Vec<ConfigFieldError>),
    SaveFailed(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateFrame {
    pub snapshot: AppSnapshot,
    pub config: Config,
    pub config_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ServerFrame {
    Hello {
        protocol_version: u32,
        daemon_pid: u32,
    },
    HelloRejected {
        reason: String,
    },
    State(Box<StateFrame>),
    Response {
        request_id: u64,
        result: Result<CommandOutcome, CommandError>,
    },
    DiagnosticsChunk {
        request_id: u64,
        seq: u32,
        final_chunk: bool,
        text: String,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GuiFocusRequest {
    ShowSettings,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GuiFocusReply {
    Ack,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ServerEvent {
    Connected {
        client: ClientId,
        pid: u32,
    },
    Command {
        client: ClientId,
        request_id: u64,
        command: DaemonCommand,
    },
    Diagnostics {
        client: ClientId,
        request_id: u64,
    },
    Disconnected(ClientId),
}

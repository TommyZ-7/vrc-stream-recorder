// SPDX-License-Identifier: GPL-3.0-or-later

//! Single-instance IPC: the first process listens on a Unix socket (or a
//! Windows named pipe) and a later process sends a message asking the running
//! instance to show its settings.

use serde::{Deserialize, Serialize};

/// Message sent from a second instance to the running one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcMessage {
    /// Bring the running instance's settings window to the front.
    ShowSettings,
}

/// Why an IPC operation failed.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid IPC message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("another instance is already running")]
    AlreadyRunning,
    #[error("single-instance IPC is not supported on this platform")]
    Unsupported,
    #[error("timed out waiting for an IPC message")]
    Timeout,
}

#[cfg(unix)]
mod unix;

#[cfg(unix)]
pub use unix::{IpcListener, default_socket_path, send_message};

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::{IpcListener, PIPE_NAME_PREFIX, default_socket_path, pipe_name, send_message};

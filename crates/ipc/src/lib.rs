// SPDX-License-Identifier: GPL-3.0-or-later

//! Single-instance IPC: the first process listens on a Unix socket and a later
//! process sends a message asking the running instance to show its settings.
//!
//! Windows support (named pipes) arrives in Plan 2; until then the same public
//! API exists on Windows but returns [`IpcError::Unsupported`].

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

/// Windows placeholder for the named-pipe implementation added in Plan 2.
#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use crate::{IpcError, IpcMessage};

    /// Listening end of the single-instance socket.
    pub struct IpcListener {
        path: PathBuf,
    }

    impl IpcListener {
        /// Binds the listener. Not implemented on Windows in Plan 1.
        pub fn bind(_path: &Path) -> Result<IpcListener, IpcError> {
            Err(IpcError::Unsupported)
        }

        /// Accepts a pending connection. Not implemented on Windows in Plan 1.
        pub fn try_recv(&self) -> Result<Option<IpcMessage>, IpcError> {
            Err(IpcError::Unsupported)
        }

        /// Polls until a message arrives. Not implemented on Windows in Plan 1.
        pub fn recv_blocking(&self, _timeout: Duration) -> Result<Option<IpcMessage>, IpcError> {
            Err(IpcError::Unsupported)
        }

        /// Path of the bound socket.
        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    /// Sends one message. Not implemented on Windows in Plan 1.
    pub fn send_message(_path: &Path, _msg: IpcMessage) -> Result<bool, IpcError> {
        Err(IpcError::Unsupported)
    }

    /// Default socket location. Kept identical to the Unix naming so Plan 2
    /// can swap in a named pipe without changing callers.
    pub fn default_socket_path(runtime_dir: &Path) -> PathBuf {
        runtime_dir.join("vrc-stream-recorder.sock")
    }
}

#[cfg(windows)]
pub use windows::{IpcListener, default_socket_path, send_message};

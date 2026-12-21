// SPDX-License-Identifier: GPL-3.0-or-later

//! Versioned, local-only, bidirectional IPC used between the recording daemon
//! and the settings GUI, plus the tiny focus protocol for GUI single-instance.

use serde::{Deserialize, Serialize};

pub mod framing;
pub mod protocol;
pub mod server;
pub mod transport;

#[cfg(unix)]
mod unix;

#[cfg(unix)]
pub use unix::{FrameConnection, FrameListener, daemon_endpoint, gui_endpoint};

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::{
    FrameConnection, FrameListener, PIPE_NAME_PREFIX, daemon_endpoint, gui_endpoint, pipe_name,
};

/// Test-isolated daemon endpoint. On Windows test-source builds the endpoint
/// includes `scope`; on other builds/platforms it is the normal endpoint.
pub fn daemon_endpoint_with_scope(
    runtime_dir: &std::path::Path,
    scope: &str,
) -> std::path::PathBuf {
    #[cfg(all(windows, feature = "test-endpoint-scope"))]
    {
        let _ = runtime_dir;
        windows::daemon_endpoint_scoped(scope)
    }
    #[cfg(not(all(windows, feature = "test-endpoint-scope")))]
    {
        let _ = scope;
        daemon_endpoint(runtime_dir)
    }
}

/// Test-isolated GUI focus endpoint.
pub fn gui_endpoint_with_scope(runtime_dir: &std::path::Path, scope: &str) -> std::path::PathBuf {
    #[cfg(all(windows, feature = "test-endpoint-scope"))]
    {
        let _ = runtime_dir;
        windows::gui_endpoint_scoped(scope)
    }
    #[cfg(not(all(windows, feature = "test-endpoint-scope")))]
    {
        let _ = scope;
        gui_endpoint(runtime_dir)
    }
}

pub use protocol::{
    ClientId, ClientKind, ClientRequest, CommandError, CommandOutcome, DaemonCommand,
    GuiFocusReply, GuiFocusRequest, MAX_FRAME_BYTES, PROTOCOL_VERSION, ServerEvent, ServerFrame,
    StateFrame,
};
pub use server::{ServerHandle, serve};

/// Why an IPC operation failed.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid IPC message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("another instance is already running")]
    AlreadyRunning,
    #[error("IPC is not supported on this platform")]
    Unsupported,
    #[error("timed out waiting for IPC")]
    Timeout,
    #[error("IPC connection is closed")]
    Closed,
    #[error("invalid IPC protocol frame: {0}")]
    Protocol(String),
}

/// Small focus request/reply helpers shared by the GUI and its launcher.
pub fn send_focus_request(
    endpoint: &std::path::Path,
    timeout: std::time::Duration,
) -> Result<bool, IpcError> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + timeout;
    let mut connection = match FrameConnection::connect(endpoint, timeout) {
        Ok(connection) => connection,
        Err(IpcError::Io(err))
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(err),
    };

    let request = serde_json::to_vec(&GuiFocusRequest::ShowSettings)?;
    connection.send(&request)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(IpcError::Timeout);
    }
    let reply = connection.recv(remaining.max(Duration::from_millis(1)))?;
    let reply: GuiFocusReply = serde_json::from_slice(&reply)?;
    Ok(reply == GuiFocusReply::Ack)
}

/// Receive one focus request and reply with `Ack`.
pub fn serve_one_focus_request(
    connection: &mut FrameConnection,
    timeout: std::time::Duration,
) -> Result<GuiFocusRequest, IpcError> {
    let payload = connection.recv(timeout)?;
    let request: GuiFocusRequest = serde_json::from_slice(&payload)?;
    let reply = serde_json::to_vec(&GuiFocusReply::Ack)?;
    connection.send(&reply)?;
    Ok(request)
}

/// Serialize one protocol value into a frame payload.
pub(crate) fn encode_value<T: Serialize>(value: &T) -> Result<Vec<u8>, IpcError> {
    Ok(serde_json::to_vec(value)?)
}

/// Deserialize one frame payload as a protocol value.
pub(crate) fn decode_value<T: for<'de> Deserialize<'de>>(payload: &[u8]) -> Result<T, IpcError> {
    Ok(serde_json::from_slice(payload)?)
}

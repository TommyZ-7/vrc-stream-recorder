// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows local IPC surface re-exported from [`vrc_ipc`].
//!
//! The implementation lives in `vrc-ipc` because the command-line and
//! application layers already depend on that crate. This module exposes the
//! named-pipe transport and protocol alongside the per-session default pipe.

use std::path::PathBuf;

pub use vrc_ipc::{
    FrameConnection, FrameListener, GuiFocusReply, GuiFocusRequest, IpcError, MAX_FRAME_BYTES,
    PIPE_NAME_PREFIX, PROTOCOL_VERSION, daemon_endpoint, gui_endpoint, pipe_name,
    send_focus_request, serve_one_focus_request,
};

/// Filesystem-style path of the default daemon named pipe, for diagnostics.
pub fn pipe_path() -> PathBuf {
    daemon_endpoint(std::path::Path::new(r"C:\ignored"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_path_matches_the_daemon_ipc_default() {
        assert_eq!(
            pipe_path(),
            daemon_endpoint(std::path::Path::new(r"C:\ignored"))
        );
        assert!(pipe_path().to_string_lossy().starts_with(PIPE_NAME_PREFIX));
    }
}

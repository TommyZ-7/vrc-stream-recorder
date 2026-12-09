// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows single-instance IPC surface.
//!
//! The implementation lives in [`vrc_ipc`] because the command-line and
//! application layers already depend on that crate. This module re-exports the
//! named-pipe API together with the platform bundle's per-session pipe name.

use std::path::PathBuf;

pub use vrc_ipc::{
    IpcError, IpcListener, IpcMessage, PIPE_NAME_PREFIX, default_socket_path, pipe_name,
    send_message,
};

/// Filesystem-style path of the named pipe, for diagnostics and logging.
pub fn pipe_path() -> PathBuf {
    PathBuf::from(pipe_name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_path_matches_the_ipc_default() {
        assert_eq!(
            pipe_path(),
            default_socket_path(std::path::Path::new(r"C:\ignored"))
        );
    }
}

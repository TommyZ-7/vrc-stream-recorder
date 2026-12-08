// SPDX-License-Identifier: GPL-3.0-or-later

//! Unix-domain socket implementation of the single-instance IPC.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::{IpcError, IpcMessage};

/// Listening end of the single-instance socket.
#[derive(Debug)]
pub struct IpcListener {
    listener: UnixListener,
    path: PathBuf,
}

impl IpcListener {
    /// Binds the listener, replacing a stale socket file if one is present.
    pub fn bind(path: &Path) -> Result<IpcListener, IpcError> {
        if path.exists() {
            // A previous instance may still be running; if it answers, this
            // process must exit instead of stealing the socket.
            if send_message(path, IpcMessage::ShowSettings).unwrap_or(false) {
                return Err(IpcError::AlreadyRunning);
            }
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(IpcError::Io(err)),
            }
        }

        let listener = UnixListener::bind(path)?;
        listener.set_nonblocking(true)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;

        Ok(IpcListener {
            listener,
            path: path.to_path_buf(),
        })
    }

    /// Accepts a pending connection, returning `None` when none is waiting.
    pub fn try_recv(&self) -> Result<Option<IpcMessage>, IpcError> {
        let (stream, _addr) = match self.listener.accept() {
            Ok(accepted) => accepted,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
            Err(err) => return Err(IpcError::Io(err)),
        };

        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        let line = line.trim();
        if line.is_empty() {
            return Ok(None);
        }

        Ok(Some(serde_json::from_str(line)?))
    }

    /// Polls until a message arrives or `timeout` elapses.
    pub fn recv_blocking(&self, timeout: Duration) -> Result<Option<IpcMessage>, IpcError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(msg) = self.try_recv()? {
                return Ok(Some(msg));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Path of the bound socket.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Sends one message to the listener at `path`.
///
/// Returns `Ok(false)` when no listener is running.
pub fn send_message(path: &Path, msg: IpcMessage) -> Result<bool, IpcError> {
    let mut stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(IpcError::Io(err)),
    };

    let mut bytes = serde_json::to_vec(&msg)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    stream.flush()?;

    Ok(true)
}

/// Default socket location inside the per-user runtime directory.
pub fn default_socket_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("vrc-stream-recorder.sock")
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;

    use super::*;

    #[test]
    fn listener_receives_show_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        assert!(send_message(&path, IpcMessage::ShowSettings).unwrap());
        let msg = listener
            .recv_blocking(std::time::Duration::from_secs(1))
            .unwrap();
        assert_eq!(msg, Some(IpcMessage::ShowSettings));
    }

    #[test]
    fn send_without_listener_returns_false() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.sock");
        assert!(!send_message(&path, IpcMessage::ShowSettings).unwrap());
    }

    #[test]
    fn stale_socket_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stale.sock");
        std::fs::write(&path, b"stale").unwrap();
        let listener = IpcListener::bind(&path).unwrap();
        assert!(send_message(&path, IpcMessage::ShowSettings).unwrap());
        assert_eq!(
            listener
                .recv_blocking(std::time::Duration::from_secs(1))
                .unwrap(),
            Some(IpcMessage::ShowSettings)
        );
    }

    #[test]
    fn second_bind_reports_already_running() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let _listener = IpcListener::bind(&path).unwrap();
        assert!(matches!(
            IpcListener::bind(&path),
            Err(IpcError::AlreadyRunning)
        ));
    }

    #[test]
    fn socket_permissions_are_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        let mode = std::fs::metadata(listener.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn listener_path_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        assert_eq!(listener.path(), path);
    }

    #[test]
    fn try_recv_returns_none_without_connection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        assert_eq!(listener.try_recv().unwrap(), None);
    }

    #[test]
    fn recv_blocking_returns_none_at_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        let msg = listener
            .recv_blocking(std::time::Duration::from_millis(50))
            .unwrap();
        assert_eq!(msg, None);
    }

    #[test]
    fn message_without_trailing_newline_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(b"\"ShowSettings\"").unwrap();
        stream.flush().unwrap();
        drop(stream);
        assert_eq!(
            listener
                .recv_blocking(std::time::Duration::from_secs(1))
                .unwrap(),
            Some(IpcMessage::ShowSettings)
        );
    }

    #[test]
    fn invalid_json_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(b"not json\n").unwrap();
        stream.flush().unwrap();
        drop(stream);
        assert!(matches!(
            listener
                .recv_blocking(std::time::Duration::from_secs(1))
                .unwrap_err(),
            IpcError::Json(_)
        ));
    }

    #[test]
    fn default_socket_path_uses_runtime_dir() {
        assert_eq!(
            default_socket_path(Path::new("/run/user/1000")),
            PathBuf::from("/run/user/1000/vrc-stream-recorder.sock")
        );
    }
}

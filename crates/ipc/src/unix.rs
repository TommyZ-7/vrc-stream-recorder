// SPDX-License-Identifier: GPL-3.0-or-later

//! Unix-domain socket implementation of the single-instance IPC.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::{IpcError, IpcMessage};

/// Maximum time a single accepted connection may wait for its JSON line.
const READ_TIMEOUT: Duration = Duration::from_secs(1);

/// Permissions required on the socket itself.
const SOCKET_MODE: u32 = 0o600;

/// Listening end of the single-instance socket.
#[derive(Debug)]
pub struct IpcListener {
    listener: UnixListener,
    path: PathBuf,
}

/// Maps a socket bind failure to the public IPC error.
///
/// `AddrInUse` means another process won the race between the stale-socket
/// check and the bind, so it is reported as `AlreadyRunning`.
fn map_bind_error(err: std::io::Error) -> IpcError {
    if err.kind() == std::io::ErrorKind::AddrInUse {
        IpcError::AlreadyRunning
    } else {
        IpcError::Io(err)
    }
}

impl IpcListener {
    /// Binds the listener, replacing a stale socket file if one is present.
    ///
    /// The socket's parent directory must be a real directory owned by the
    /// current user and not writable by anyone else. This keeps a shared
    /// `/tmp` from hosting the socket even if a caller passes such a path: the
    /// single-instance channel must not be replaceable by other local users.
    pub fn bind(path: &Path) -> Result<IpcListener, IpcError> {
        require_private_parent(path)?;

        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                require_owned_path(path, &metadata)?;
                // A previous instance may still be running; if it answers,
                // this process must exit instead of stealing the socket.
                if metadata.file_type().is_socket()
                    && send_message(path, IpcMessage::ShowSettings).unwrap_or(false)
                {
                    return Err(IpcError::AlreadyRunning);
                }
                match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(IpcError::Io(err)),
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(IpcError::Io(err)),
        }

        let listener = UnixListener::bind(path).map_err(map_bind_error)?;
        listener.set_nonblocking(true)?;

        // Restrict the socket immediately after bind. The owning directory is
        // already 0700, so the small pre-chmod window is not externally
        // reachable; if chmod or validation fails, remove the socket rather
        // than leave a permissive endpoint behind.
        if let Err(err) = secure_socket(path) {
            drop(listener);
            let _ = fs::remove_file(path);
            return Err(err);
        }

        Ok(IpcListener {
            listener,
            path: path.to_path_buf(),
        })
    }

    /// Accepts a pending connection, returning `None` when none is waiting.
    ///
    /// Reading the message is bounded by the listener's read timeout so a peer
    /// that connects without sending cannot stall the caller indefinitely.
    pub fn try_recv(&self) -> Result<Option<IpcMessage>, IpcError> {
        self.try_recv_with_read_timeout(READ_TIMEOUT)
    }

    fn try_recv_with_read_timeout(
        &self,
        read_timeout: Duration,
    ) -> Result<Option<IpcMessage>, IpcError> {
        let (stream, _addr) = match self.listener.accept() {
            Ok(accepted) => accepted,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
            Err(err) => return Err(IpcError::Io(err)),
        };

        stream.set_read_timeout(Some(read_timeout))?;

        let mut line = String::new();
        match BufReader::new(stream).read_line(&mut line) {
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(None);
            }
            Err(err) => return Err(IpcError::Io(err)),
        }

        let line = line.trim();
        if line.is_empty() {
            return Ok(None);
        }

        Ok(Some(serde_json::from_str(line)?))
    }

    /// Polls until a message arrives or `timeout` elapses.
    ///
    /// The overall deadline is honored even if a connected peer stops sending:
    /// each read waits at most for the remaining time.
    pub fn recv_blocking(&self, timeout: Duration) -> Result<Option<IpcMessage>, IpcError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }

            if let Some(msg) = self.try_recv_with_read_timeout(remaining.min(READ_TIMEOUT))? {
                return Ok(Some(msg));
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }

    /// Path of the bound socket.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Sends one message to the listener at `path`.
///
/// Returns `Ok(false)` when no listener is running. An existing path that is
/// not a user-owned socket is rejected instead of followed, so a planted file
/// or symlink cannot redirect the message.
pub fn send_message(path: &Path, msg: IpcMessage) -> Result<bool, IpcError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => require_owned_socket_path(path, &metadata)?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(IpcError::Io(err)),
    }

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

/// Require `path` to be a socket owned by the current user.
fn require_owned_socket_path(path: &Path, metadata: &fs::Metadata) -> Result<(), IpcError> {
    require_owned_path(path, metadata)?;
    if !metadata.file_type().is_socket() {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is not a socket", path.display()),
        )));
    }

    Ok(())
}

/// Require `path` not to be a symlink and to belong to the current user.
fn require_owned_path(path: &Path, metadata: &fs::Metadata) -> Result<(), IpcError> {
    if metadata.file_type().is_symlink() {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is a symlink", path.display()),
        )));
    }
    if metadata.uid() != current_uid() {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is owned by uid {}", path.display(), metadata.uid()),
        )));
    }

    Ok(())
}

/// Require the socket's parent to be a real directory private to this user.
fn require_private_parent(path: &Path) -> Result<(), IpcError> {
    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} has no parent directory", path.display()),
        )));
    };

    let metadata = fs::symlink_metadata(parent)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is not a real directory", parent.display()),
        )));
    }
    if metadata.uid() != current_uid() {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is owned by uid {}", parent.display(), metadata.uid()),
        )));
    }
    if metadata.permissions().mode() & 0o022 != 0 {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is writable by other users", parent.display()),
        )));
    }

    Ok(())
}

/// Restrict a newly bound socket to its owner and verify the result.
fn secure_socket(path: &Path) -> Result<(), IpcError> {
    fs::set_permissions(path, fs::Permissions::from_mode(SOCKET_MODE))?;
    let metadata = fs::symlink_metadata(path)?;
    require_owned_socket_path(path, &metadata)?;
    if metadata.permissions().mode() & 0o777 != SOCKET_MODE {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} does not have mode 0600", path.display()),
        )));
    }

    Ok(())
}

/// Current effective UID.
fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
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

    #[test]
    fn silent_client_does_not_block_try_recv() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        let _silent_client = UnixStream::connect(&path).unwrap();

        let started = std::time::Instant::now();
        let result = listener.try_recv();
        let elapsed = started.elapsed();

        assert!(matches!(result, Ok(None)), "unexpected result: {result:?}");
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "try_recv blocked for {elapsed:?}"
        );
    }

    #[test]
    fn recv_blocking_honors_deadline_with_silent_client() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        let _silent_client = UnixStream::connect(&path).unwrap();

        let started = std::time::Instant::now();
        let result = listener.recv_blocking(std::time::Duration::from_millis(100));
        let elapsed = started.elapsed();

        assert_eq!(result.unwrap(), None);
        assert!(
            elapsed < READ_TIMEOUT,
            "recv_blocking exceeded its 100 ms deadline: {elapsed:?}"
        );
    }

    #[test]
    fn bind_addr_in_use_maps_to_already_running() {
        assert!(matches!(
            map_bind_error(std::io::Error::from(std::io::ErrorKind::AddrInUse)),
            IpcError::AlreadyRunning
        ));
        assert!(matches!(
            map_bind_error(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            IpcError::Io(_)
        ));
    }

    #[test]
    fn bind_rejects_a_shared_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        let path = shared.join("app.sock");

        let error = IpcListener::bind(&path).unwrap_err();

        assert!(matches!(
            error,
            IpcError::Io(err) if err.kind() == std::io::ErrorKind::PermissionDenied
        ));
    }

    #[test]
    fn bind_rejects_a_symlinked_socket_path() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"do not touch").unwrap();
        let path = dir.path().join("app.sock");
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let error = IpcListener::bind(&path).unwrap_err();

        assert!(matches!(
            error,
            IpcError::Io(err) if err.kind() == std::io::ErrorKind::PermissionDenied
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"do not touch");
    }

    #[test]
    fn send_message_rejects_a_symlink_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"").unwrap();
        let path = dir.path().join("app.sock");
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let error = send_message(&path, IpcMessage::ShowSettings).unwrap_err();

        assert!(matches!(
            error,
            IpcError::Io(err) if err.kind() == std::io::ErrorKind::PermissionDenied
        ));
    }

    #[test]
    fn send_message_rejects_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        std::fs::write(&path, b"not a socket").unwrap();

        let error = send_message(&path, IpcMessage::ShowSettings).unwrap_err();

        assert!(matches!(
            error,
            IpcError::Io(err) if err.kind() == std::io::ErrorKind::PermissionDenied
        ));
    }

    #[test]
    fn bind_accepts_the_owner_only_test_directory() {
        let dir = tempfile::tempdir().unwrap();
        let listener = IpcListener::bind(&dir.path().join("app.sock")).unwrap();

        let metadata = std::fs::symlink_metadata(listener.path()).unwrap();
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.uid(), current_uid());
        assert_eq!(metadata.permissions().mode() & 0o777, SOCKET_MODE);
    }
}

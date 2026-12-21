// SPDX-License-Identifier: GPL-3.0-or-later

//! Unix-domain socket transport for the versioned bidirectional IPC.

use fs2::FileExt;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::framing::{decode_len, encode_frame};
use crate::transport::{CONNECT_POLL, WRITE_TIMEOUT, ensure_frame_size};
use crate::{IpcError, MAX_FRAME_BYTES};

const SOCKET_MODE: u32 = 0o600;
const READY_POLL: Duration = Duration::from_millis(10);

/// Path of the daemon's runtime endpoint inside `runtime_dir`.
pub fn daemon_endpoint(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("vrc-stream-recorder-daemon.sock")
}

/// Path of the settings GUI's focus endpoint inside `runtime_dir`.
pub fn gui_endpoint(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("vrc-stream-recorder-gui.sock")
}

#[derive(Debug)]
pub struct FrameListener {
    listener: UnixListener,
    path: PathBuf,
    stop: Arc<AtomicBool>,
}

#[derive(Debug)]
pub struct FrameConnection {
    stream: UnixStream,
}

impl FrameListener {
    /// Bind a private local endpoint without soliciting or sending frames to a
    /// previous listener. A live previous listener is reported as
    /// [`IpcError::AlreadyRunning`].
    pub fn bind(endpoint: &Path) -> Result<Self, IpcError> {
        require_private_parent(endpoint)?;
        let lock = acquire_bind_lock(endpoint)?;
        let result = bind_locked(endpoint);
        let _ = FileExt::unlock(&lock);
        result
    }

    /// Accept the next connection. Polling keeps shutdown prompt without
    /// blocking the caller indefinitely in a test or during server teardown.
    pub fn accept(&self) -> Result<FrameConnection, IpcError> {
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Err(IpcError::Closed);
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    return Ok(FrameConnection { stream });
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(READY_POLL);
                }
                Err(err) => return Err(IpcError::Io(err)),
            }
        }
    }

    /// Internal server stop hook. Dropping a listener also makes accept loop
    /// return promptly.
    pub(crate) fn stop_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop accepting new connections and wake `accept` promptly.
    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for FrameListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_bind_lock(endpoint: &Path) -> Result<fs::File, IpcError> {
    let parent = endpoint.parent().ok_or_else(|| {
        IpcError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no parent directory", endpoint.display()),
        ))
    })?;
    let name = endpoint
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            IpcError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no valid file name", endpoint.display()),
            ))
        })?;
    let lock_path = parent.join(format!(".{name}.lock"));
    match fs::symlink_metadata(&lock_path) {
        Ok(metadata) => {
            require_owned_path(&lock_path, &metadata)?;
            if !metadata.is_file() {
                return Err(IpcError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{} is not a regular lock file", lock_path.display()),
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(IpcError::Io(err)),
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    let metadata = fs::symlink_metadata(&lock_path)?;
    require_owned_path(&lock_path, &metadata)?;
    if !metadata.is_file() {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a regular lock file", lock_path.display()),
        )));
    }
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(SOCKET_MODE))?;
    file.lock_exclusive()?;
    Ok(file)
}

fn bind_locked(endpoint: &Path) -> Result<FrameListener, IpcError> {
    for _ in 0..4 {
        match fs::symlink_metadata(endpoint) {
            Ok(metadata) => {
                require_owned_path(endpoint, &metadata)?;
                require_owned_socket_path(endpoint, &metadata)?;

                // A live socket means another daemon/GUI owns the endpoint.
                // Probe with a connect and send nothing on success.
                match UnixStream::connect(endpoint) {
                    Ok(stream) => {
                        drop(stream);
                        return Err(IpcError::AlreadyRunning);
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                        ) =>
                    {
                        match fs::remove_file(endpoint) {
                            Ok(()) => {}
                            Err(remove_err) if remove_err.kind() == io::ErrorKind::NotFound => {
                                thread::sleep(Duration::from_millis(5));
                                continue;
                            }
                            Err(remove_err) => return Err(IpcError::Io(remove_err)),
                        }
                    }
                    Err(err) => return Err(IpcError::Io(err)),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(IpcError::Io(err)),
        }

        let listener = match UnixListener::bind(endpoint) {
            Ok(listener) => listener,
            Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
                return Err(IpcError::AlreadyRunning);
            }
            Err(err) => return Err(IpcError::Io(err)),
        };
        listener.set_nonblocking(true)?;

        if let Err(err) = secure_socket(endpoint) {
            drop(listener);
            let _ = fs::remove_file(endpoint);
            return Err(err);
        }

        return Ok(FrameListener {
            listener,
            path: endpoint.to_path_buf(),
            stop: Arc::new(AtomicBool::new(false)),
        });
    }
    Err(IpcError::Io(io::Error::other(
        "could not bind Unix IPC endpoint after repeated stale-socket races",
    )))
}

impl FrameConnection {
    /// Connect to `endpoint`, retrying absence/refusal until `timeout`.
    pub fn connect(endpoint: &Path, timeout: Duration) -> Result<Self, IpcError> {
        let deadline = Instant::now() + timeout;
        loop {
            match fs::symlink_metadata(endpoint) {
                Ok(metadata) => {
                    require_owned_path(endpoint, &metadata)?;
                    require_owned_socket_path(endpoint, &metadata)?;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    if Instant::now() >= deadline {
                        return Err(IpcError::Io(err));
                    }
                    thread::sleep(CONNECT_POLL);
                    continue;
                }
                Err(err) => return Err(IpcError::Io(err)),
            }

            match UnixStream::connect(endpoint) {
                Ok(stream) => return Ok(Self { stream }),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Err(IpcError::Io(err));
                    }
                    thread::sleep(CONNECT_POLL);
                }
                Err(err) => return Err(IpcError::Io(err)),
            }
        }
    }

    /// Send one frame with the 4-byte big-endian length prefix. The overall
    /// write is bounded by one deadline, not one timeout per partial write.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), IpcError> {
        ensure_frame_size(frame)?;
        let encoded = encode_frame(frame)?;
        let deadline = Instant::now() + WRITE_TIMEOUT;
        let mut remaining_bytes: &[u8] = &encoded;
        while !remaining_bytes.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(IpcError::Timeout);
            }
            self.stream.set_write_timeout(Some(remaining))?;
            match self.stream.write(remaining_bytes) {
                Ok(0) => return Err(IpcError::Closed),
                Ok(written) => remaining_bytes = &remaining_bytes[written..],
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(IpcError::Timeout);
                }
                Err(err) => return Err(IpcError::Io(err)),
            }
        }
        Ok(())
    }

    /// Receive one frame, bounded by `timeout` for the whole frame.
    pub fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>, IpcError> {
        let deadline = Instant::now() + timeout;
        let mut header = [0u8; 4];
        read_exact_deadline(&mut self.stream, &mut header, deadline)?;
        let len = decode_len(header)?;
        debug_assert!(len <= MAX_FRAME_BYTES);
        let mut payload = vec![0u8; len];
        read_exact_deadline(&mut self.stream, &mut payload, deadline)?;
        Ok(payload)
    }

    pub(crate) fn try_clone(&self) -> Result<Self, IpcError> {
        Ok(Self {
            stream: self.stream.try_clone()?,
        })
    }

    pub(crate) fn shutdown(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

fn read_exact_deadline(
    stream: &mut UnixStream,
    mut buffer: &mut [u8],
    deadline: Instant,
) -> Result<(), IpcError> {
    while !buffer.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(IpcError::Timeout);
        }
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(buffer) {
            Ok(0) => return Err(IpcError::Closed),
            Ok(read) => {
                let (_, rest) = buffer.split_at_mut(read);
                buffer = rest;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(IpcError::Timeout);
            }
            Err(err) => return Err(IpcError::Io(err)),
        }
    }
    Ok(())
}

fn require_owned_path(path: &Path, metadata: &fs::Metadata) -> Result<(), IpcError> {
    if metadata.file_type().is_symlink() {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is a symlink", path.display()),
        )));
    }
    if metadata.uid() != current_uid() {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is owned by uid {}", path.display(), metadata.uid()),
        )));
    }
    Ok(())
}

fn require_owned_socket_path(path: &Path, metadata: &fs::Metadata) -> Result<(), IpcError> {
    require_owned_path(path, metadata)?;
    if !metadata.file_type().is_socket() {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a socket", path.display()),
        )));
    }
    Ok(())
}

fn require_private_parent(path: &Path) -> Result<(), IpcError> {
    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no parent directory", path.display()),
        )));
    };

    let metadata = fs::symlink_metadata(parent)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a real directory", parent.display()),
        )));
    }
    if metadata.uid() != current_uid() {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is owned by uid {}", parent.display(), metadata.uid()),
        )));
    }
    if metadata.permissions().mode() & 0o022 != 0 {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is writable by other users", parent.display()),
        )));
    }
    Ok(())
}

fn secure_socket(path: &Path) -> Result<(), IpcError> {
    fs::set_permissions(path, fs::Permissions::from_mode(SOCKET_MODE))?;
    let metadata = fs::symlink_metadata(path)?;
    require_owned_socket_path(path, &metadata)?;
    if metadata.permissions().mode() & 0o777 != SOCKET_MODE {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} does not have mode 0600", path.display()),
        )));
    }
    Ok(())
}

fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn socket_in_tempdir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        // tempfile directories are already private, enforce mode explicitly.
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = daemon_endpoint(dir.path());
        (dir, path)
    }

    #[test]
    fn bind_creates_owner_only_socket() {
        let (_dir, path) = socket_in_tempdir();
        let listener = FrameListener::bind(&path).unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.uid(), current_uid());
        assert_eq!(metadata.permissions().mode() & 0o777, SOCKET_MODE);
        assert_eq!(listener.path(), path);
    }

    #[test]
    fn second_bind_reports_already_running_and_first_stays_usable() {
        let (_dir, path) = socket_in_tempdir();
        let listener = FrameListener::bind(&path).unwrap();
        assert!(matches!(
            FrameListener::bind(&path),
            Err(IpcError::AlreadyRunning)
        ));

        // The live listener only sees a liveness probe connection (closed
        // without data), never an application frame.
        let probe = listener.accept().unwrap();
        let mut probe = probe;
        // The probe connection is the duplicate bind's connect-and-close. It
        // must not contain a frame; receiving it ends with Closed/Timeout.
        let result = probe.recv(Duration::from_millis(100));
        assert!(matches!(
            result,
            Err(IpcError::Closed) | Err(IpcError::Timeout) | Err(IpcError::Io(_))
        ));

        let stop = listener.stop_handle();
        stop.store(true, Ordering::SeqCst);
    }

    #[test]
    fn symlink_regular_file_and_permissive_parent_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();

        let real = dir.path().join("real.sock");
        let link = dir.path().join("link.sock");
        symlink(&real, &link).unwrap();
        assert!(matches!(FrameListener::bind(&link), Err(IpcError::Io(_))));

        let file = dir.path().join("file.sock");
        fs::write(&file, b"not a socket").unwrap();
        assert!(matches!(FrameListener::bind(&file), Err(IpcError::Io(_))));

        let permissive = tempfile::tempdir().unwrap();
        fs::set_permissions(permissive.path(), fs::Permissions::from_mode(0o775)).unwrap();
        let path = daemon_endpoint(permissive.path());
        assert!(matches!(FrameListener::bind(&path), Err(IpcError::Io(_))));
    }

    #[test]
    fn stale_socket_is_replaced_without_sending_frames() {
        let (_dir, path) = socket_in_tempdir();
        {
            let _old = UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let listener = FrameListener::bind(&path).unwrap();
        assert_eq!(listener.path(), path);
    }
    #[test]
    fn concurrent_binds_over_stale_socket_yield_exactly_one_listener() {
        use std::sync::Barrier;

        let (_dir, path) = socket_in_tempdir();
        {
            let stale = UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(SOCKET_MODE)).unwrap();
            drop(stale);
        }
        assert!(fs::symlink_metadata(&path).is_ok());

        let barrier = Arc::new(Barrier::new(4));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            threads.push(thread::spawn(move || {
                barrier.wait();
                FrameListener::bind(&path)
            }));
        }
        let mut listeners = Vec::new();
        let mut already_running = 0usize;
        for thread in threads {
            match thread.join().unwrap() {
                Ok(listener) => listeners.push(listener),
                Err(IpcError::AlreadyRunning) => already_running += 1,
                Err(other) => panic!("unexpected concurrent bind error: {other}"),
            }
        }
        assert_eq!(
            listeners.len(),
            1,
            "exactly one process may own the endpoint"
        );
        assert_eq!(already_running, 3);
    }
}

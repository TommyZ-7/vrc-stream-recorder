// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows named-pipe implementation of the single-instance IPC.
//!
//! The server owns one message-mode pipe instance at a time and serves it from
//! a dedicated thread. Every client connection carries exactly one JSON
//! message, matching the Unix implementation's newline-terminated protocol.
//! `PIPE_REJECT_REMOTE_CLIENTS` keeps the pipe local to the machine; the
//! default security descriptor restricts it to the current user's token.

use std::ffi::c_void;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING,
    ERROR_MORE_DATA, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_WRITE, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects,
};
use windows::core::{Error as WindowsError, PCWSTR};

use crate::{IpcError, IpcMessage};

/// Name of the process-wide single-instance pipe.
pub const PIPE_NAME: &str = r"\\.\pipe\vrc-stream-recorder";

/// Maximum size of one JSON message, in bytes.
const PIPE_BUFFER_SIZE: u32 = 64 * 1024;

/// How long a connected client has to send its message before the connection
/// is discarded. This prevents a silent client from wedging the server.
const READ_TIMEOUT_MS: u32 = 1_000;

/// How long `send_message` waits for a busy pipe before giving up.
const SEND_WAIT_MS: u32 = 500;

/// Listening end of the single-instance pipe.
pub struct IpcListener {
    path: PathBuf,
    receiver: Receiver<Result<IpcMessage, IpcError>>,
    control: Arc<PipeControl>,
    thread: Option<JoinHandle<()>>,
}

impl IpcListener {
    /// Bind the named pipe, replacing no state because pipes vanish with their
    /// last handle.
    ///
    /// `path` is used when it already names a pipe (`\\.\pipe\...`); otherwise
    /// the fixed [`PIPE_NAME`] is used so callers can keep passing a runtime
    /// directory derived path. A busy pipe means another instance owns the
    /// single-instance role and is reported as [`IpcError::AlreadyRunning`].
    pub fn bind(path: &Path) -> Result<IpcListener, IpcError> {
        let pipe_name = pipe_name_for(path);
        let listener_path = PathBuf::from(&pipe_name);

        // Ask an existing instance to come to the front. A missing pipe is the
        // normal first-instance path; a busy pipe is resolved by the create
        // call below.
        if send_to_pipe(&pipe_name, IpcMessage::ShowSettings).unwrap_or(false) {
            return Err(IpcError::AlreadyRunning);
        }

        let stop_event = create_event()?;
        let io_event = match create_event() {
            Ok(event) => event,
            Err(err) => {
                close_raw(stop_event);
                return Err(err);
            }
        };

        let initial = create_pipe(&pipe_name).map_err(|err| {
            close_raw(stop_event);
            close_raw(io_event);
            match err {
                IpcError::Io(io) if is_busy_bind(&io) => IpcError::AlreadyRunning,
                other => other,
            }
        })?;

        let control = Arc::new(PipeControl {
            stop: AtomicBool::new(false),
            event: OwnedHandle(stop_event),
        });

        let (sender, receiver) = crossbeam_channel::unbounded();
        let worker_control = Arc::clone(&control);
        let initial_raw = initial.0 as isize;
        let io_raw = io_event.0 as isize;
        let thread = match thread::Builder::new()
            .name("windows-ipc".to_owned())
            .spawn(move || {
                pipe_thread(initial_raw, io_raw, pipe_name, sender, worker_control);
            }) {
            Ok(thread) => thread,
            Err(err) => {
                close_raw(initial);
                close_raw(io_event);
                return Err(IpcError::Io(err));
            }
        };

        Ok(IpcListener {
            path: listener_path,
            receiver,
            control,
            thread: Some(thread),
        })
    }

    /// Receives a queued message without blocking.
    pub fn try_recv(&self) -> Result<Option<IpcMessage>, IpcError> {
        match self.receiver.try_recv() {
            Ok(Ok(message)) => Ok(Some(message)),
            Ok(Err(err)) => Err(err),
            Err(_) => Ok(None),
        }
    }

    /// Waits up to `timeout` for the next message.
    ///
    /// A timeout is reported as `Ok(None)`, and a closed listener behaves the
    /// same way so shutdown does not surface a spurious error.
    pub fn recv_blocking(&self, timeout: Duration) -> Result<Option<IpcMessage>, IpcError> {
        match self.receiver.recv_timeout(timeout) {
            Ok(Ok(message)) => Ok(Some(message)),
            Ok(Err(err)) => Err(err),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => Ok(None),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => Ok(None),
        }
    }

    /// Path of the named pipe.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IpcListener {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::SeqCst);
        // SAFETY: the event is owned by `control` and remains open until the
        // worker has joined and all Arc references are gone.
        unsafe {
            let _ = SetEvent(self.control.event.0);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Sends one message to the pipe at `path`.
///
/// Returns `Ok(false)` when no listener is running.
pub fn send_message(path: &Path, msg: IpcMessage) -> Result<bool, IpcError> {
    send_to_pipe(&pipe_name_for(path), msg)
}

/// Default pipe location. The runtime directory is ignored because Windows
/// named pipes do not live on the filesystem.
pub fn default_socket_path(_runtime_dir: &Path) -> PathBuf {
    PathBuf::from(PIPE_NAME)
}

fn pipe_name_for(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\.\pipe\") {
        raw.into_owned()
    } else {
        PIPE_NAME.to_owned()
    }
}

fn send_to_pipe(pipe_name: &str, msg: IpcMessage) -> Result<bool, IpcError> {
    let wide: Vec<u16> = pipe_name.encode_utf16().chain(Some(0)).collect();
    let mut bytes = serde_json::to_vec(&msg)?;
    bytes.push(b'\n');

    for _ in 0..2 {
        // SAFETY: `wide` is a NUL-terminated pipe name and all other arguments
        // are valid for a blocking client handle.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };

        match opened {
            Ok(handle) => {
                let handle = OwnedHandle(handle);
                let mut written = 0u32;
                // SAFETY: `handle` is a connected writable pipe; `bytes` lives
                // through the call.
                match unsafe { WriteFile(handle.0, Some(&bytes), Some(&mut written), None) } {
                    Ok(()) => {}
                    Err(err) => return Err(IpcError::Io(io_error(err))),
                }
                if written as usize != bytes.len() {
                    return Err(IpcError::Io(io::Error::other(
                        "named-pipe write did not send the whole message",
                    )));
                }
                return Ok(true);
            }
            Err(err) => match win32_code(&err) {
                code if code == ERROR_FILE_NOT_FOUND.0 => return Ok(false),
                code if code == ERROR_PIPE_BUSY.0 => {
                    // SAFETY: `wide` is a valid pipe name.
                    let ready = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), SEND_WAIT_MS) };
                    if !ready.as_bool() {
                        return Ok(false);
                    }
                }
                _ => return Err(IpcError::Io(io_error(err))),
            },
        }
    }

    Ok(false)
}

/// Returns true when a bind failure means another instance owns the pipe.
fn is_busy_bind(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code)
            if code == ERROR_PIPE_BUSY.0 as i32 || code == ERROR_ACCESS_DENIED.0 as i32
    )
}

fn create_pipe(pipe_name: &str) -> Result<HANDLE, IpcError> {
    let wide: Vec<u16> = pipe_name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated pipe name; the security descriptor is
    // the process default, which limits access to the current user, SYSTEM,
    // and administrators.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            PIPE_BUFFER_SIZE,
            0,
            None,
        )
    };

    if handle.is_invalid() {
        // SAFETY: reading the last error directly after the failed call.
        let error = unsafe { GetLastError() };
        return Err(IpcError::Io(io::Error::from_raw_os_error(error.0 as i32)));
    }
    Ok(handle)
}

fn create_event() -> Result<HANDLE, IpcError> {
    // SAFETY: a manual-reset, initially unsignaled event has no preconditions.
    unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map_err(|err| IpcError::Io(io_error(err)))
}

fn close_raw(handle: HANDLE) {
    if !handle.is_invalid() {
        // SAFETY: ownership of `handle` was transferred to this helper.
        unsafe {
            let _ = CloseHandle(handle);
        }
    }
}

/// Wrapper that closes a Win32 handle exactly once.
struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn from_raw(raw: isize) -> OwnedHandle {
        OwnedHandle(HANDLE(raw as *mut c_void))
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        close_raw(self.0);
    }
}

/// Stop flag and the event that wakes the pipe thread during shutdown.
struct PipeControl {
    stop: AtomicBool,
    event: OwnedHandle,
}

// SAFETY: `SetEvent` and `CloseHandle` are safe to call from any thread, and
// the event handle is only used through those APIs.
unsafe impl Send for PipeControl {}
unsafe impl Sync for PipeControl {}

fn pipe_thread(
    initial_pipe: isize,
    io_event: isize,
    pipe_name: String,
    sender: Sender<Result<IpcMessage, IpcError>>,
    control: Arc<PipeControl>,
) {
    let io_event = OwnedHandle::from_raw(io_event);
    let mut next = Some(OwnedHandle::from_raw(initial_pipe));

    loop {
        if control.stop.load(Ordering::SeqCst) {
            break;
        }

        let pipe = match next.take() {
            Some(pipe) => pipe,
            None => match create_pipe(&pipe_name) {
                Ok(handle) => OwnedHandle(handle),
                Err(_) => {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
            },
        };

        let keep_going = serve(&pipe, &control, io_event.0, &sender);
        drop(pipe);
        if !keep_going {
            break;
        }
    }
}

fn serve(
    pipe: &OwnedHandle,
    control: &PipeControl,
    io_event: HANDLE,
    sender: &Sender<Result<IpcMessage, IpcError>>,
) -> bool {
    match connect(pipe.0, control, io_event) {
        ConnectResult::Connected => {}
        ConnectResult::Stopped => return false,
        ConnectResult::Failed => return true,
    }

    match read_message(pipe.0, control, io_event) {
        ReadResult::Message(Ok(message)) => {
            if sender.send(Ok(message)).is_err() {
                return false;
            }
        }
        ReadResult::Message(Err(err)) => {
            if sender.send(Err(err)).is_err() {
                return false;
            }
        }
        ReadResult::Empty | ReadResult::Timeout => {}
        ReadResult::Stopped => return false,
    }

    // SAFETY: disconnects the client from a server instance we still own.
    unsafe {
        let _ = DisconnectNamedPipe(pipe.0);
    }
    true
}

enum ConnectResult {
    Connected,
    Stopped,
    Failed,
}

fn connect(pipe: HANDLE, control: &PipeControl, io_event: HANDLE) -> ConnectResult {
    // SAFETY: `io_event` is a manual-reset event owned by the pipe thread.
    unsafe {
        let _ = ResetEvent(io_event);
    }
    let mut overlapped = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };

    // SAFETY: the handle is an overlapped server instance and `overlapped`
    // lives until the operation is canceled or completed.
    match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
        Ok(()) => ConnectResult::Connected,
        Err(err) => match win32_code(&err) {
            code if code == ERROR_IO_PENDING.0 => {
                match wait_for_io(io_event, control.event.0, u32::MAX) {
                    IoWait::Ready => overlapped_connect_result(pipe, &overlapped),
                    IoWait::Stop => {
                        cancel_and_drain(pipe, &overlapped);
                        ConnectResult::Stopped
                    }
                    IoWait::Timeout => {
                        cancel_and_drain(pipe, &overlapped);
                        ConnectResult::Failed
                    }
                    IoWait::Failed => {
                        cancel_and_drain(pipe, &overlapped);
                        ConnectResult::Failed
                    }
                }
            }
            code if code == ERROR_PIPE_CONNECTED.0 || code == ERROR_NO_DATA.0 => {
                ConnectResult::Connected
            }
            _ => ConnectResult::Failed,
        },
    }
}

fn overlapped_connect_result(pipe: HANDLE, overlapped: &OVERLAPPED) -> ConnectResult {
    let mut bytes = 0u32;
    // SAFETY: `overlapped` belongs to the completed connect operation.
    match unsafe { GetOverlappedResult(pipe, overlapped, &mut bytes, false) } {
        Ok(()) => ConnectResult::Connected,
        Err(err) => match win32_code(&err) {
            code if code == ERROR_PIPE_CONNECTED.0
                || code == ERROR_NO_DATA.0
                || code == ERROR_BROKEN_PIPE.0 =>
            {
                ConnectResult::Connected
            }
            _ => ConnectResult::Failed,
        },
    }
}

enum ReadResult {
    Message(Result<IpcMessage, IpcError>),
    Empty,
    Timeout,
    Stopped,
}

fn read_message(pipe: HANDLE, control: &PipeControl, io_event: HANDLE) -> ReadResult {
    let mut buffer = vec![0u8; PIPE_BUFFER_SIZE as usize];
    // SAFETY: `io_event` is a manual-reset event owned by the pipe thread.
    unsafe {
        let _ = ResetEvent(io_event);
    }
    let mut overlapped = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };

    // SAFETY: the handle is a connected overlapped pipe instance, `buffer`
    // lives through the operation, and `overlapped` is not reused until the
    // operation completes or is canceled.
    match unsafe { ReadFile(pipe, Some(&mut buffer), None, Some(&mut overlapped)) } {
        Ok(()) => {}
        Err(err) => match win32_code(&err) {
            code if code == ERROR_IO_PENDING.0 => {
                match wait_for_io(io_event, control.event.0, READ_TIMEOUT_MS) {
                    IoWait::Ready => {}
                    IoWait::Stop => {
                        cancel_and_drain(pipe, &overlapped);
                        return ReadResult::Stopped;
                    }
                    IoWait::Timeout => {
                        cancel_and_drain(pipe, &overlapped);
                        return ReadResult::Timeout;
                    }
                    IoWait::Failed => {
                        cancel_and_drain(pipe, &overlapped);
                        return ReadResult::Message(Err(IpcError::Io(io::Error::other(
                            "waiting for an IPC read failed",
                        ))));
                    }
                }
            }
            code if code == ERROR_BROKEN_PIPE.0
                || code == ERROR_PIPE_NOT_CONNECTED.0
                || code == ERROR_NO_DATA.0 =>
            {
                return ReadResult::Empty;
            }
            _ => return ReadResult::Message(Err(IpcError::Io(io_error(err)))),
        },
    }

    let mut read = 0u32;
    // SAFETY: `overlapped` belongs to the completed read operation.
    match unsafe { GetOverlappedResult(pipe, &overlapped, &mut read, false) } {
        Ok(()) => {}
        Err(err) => match win32_code(&err) {
            code if code == ERROR_BROKEN_PIPE.0
                || code == ERROR_PIPE_NOT_CONNECTED.0
                || code == ERROR_NO_DATA.0
                || code == ERROR_MORE_DATA.0
                || code == ERROR_OPERATION_ABORTED.0 =>
            {
                // Oversized messages are discarded rather than parsed
                // partially, matching the "one full message" contract.
                return ReadResult::Empty;
            }
            _ => return ReadResult::Message(Err(IpcError::Io(io_error(err)))),
        },
    }

    if read == 0 {
        return ReadResult::Empty;
    }

    let text = match std::str::from_utf8(&buffer[..read as usize]) {
        Ok(text) => text.trim(),
        Err(err) => {
            return ReadResult::Message(Err(IpcError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                err,
            ))));
        }
    };
    if text.is_empty() {
        return ReadResult::Empty;
    }

    match serde_json::from_str(text) {
        Ok(message) => ReadResult::Message(Ok(message)),
        Err(err) => ReadResult::Message(Err(IpcError::Json(err))),
    }
}

enum IoWait {
    Ready,
    Stop,
    Timeout,
    Failed,
}

fn wait_for_io(io_event: HANDLE, stop_event: HANDLE, timeout_ms: u32) -> IoWait {
    // SAFETY: both handles remain open for the duration of the call. The stop
    // event is index 1, so WAIT_OBJECT_0 + 1 identifies it.
    let result = unsafe { WaitForMultipleObjects(&[io_event, stop_event], false, timeout_ms) };
    if result == WAIT_OBJECT_0 {
        IoWait::Ready
    } else if result.0 == WAIT_OBJECT_0.0 + 1 {
        IoWait::Stop
    } else if result == WAIT_TIMEOUT {
        IoWait::Timeout
    } else {
        IoWait::Failed
    }
}

/// Cancel a pending overlapped operation and wait for its completion before
/// the stack-allocated `OVERLAPPED` goes out of scope.
fn cancel_and_drain(pipe: HANDLE, overlapped: &OVERLAPPED) {
    // SAFETY: the handle owns the overlapped operation. If the operation
    // completed between the wait timeout and this call, CancelIoEx fails with
    // ERROR_NOT_FOUND and the follow-up wait still observes the completion.
    unsafe {
        let _ = CancelIoEx(pipe, Some(overlapped));
    }
    let mut bytes = 0u32;
    // SAFETY: waiting for the canceled operation prevents a use-after-free of
    // `overlapped` after this function returns.
    unsafe {
        let _ = GetOverlappedResult(pipe, overlapped, &mut bytes, true);
    }
}

fn win32_code(error: &WindowsError) -> u32 {
    // Win32 errors are stored as HRESULT_FROM_WIN32; the low 16 bits hold the
    // original code.
    error.code().0 as u32 & 0xFFFF
}

fn io_error(error: WindowsError) -> io::Error {
    io::Error::from_raw_os_error(win32_code(&error) as i32)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::*;

    fn unique_pipe(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        PathBuf::from(format!(
            r"\\.\pipe\vrc-stream-recorder-test-{}-{label}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn default_socket_path_is_the_fixed_pipe() {
        assert_eq!(
            default_socket_path(Path::new(r"C:\Users\test\AppData\Local\Temp")),
            PathBuf::from(PIPE_NAME)
        );
    }

    #[test]
    fn runtime_paths_resolve_to_the_fixed_pipe() {
        assert_eq!(
            pipe_name_for(Path::new(r"C:\Users\test\runtime\vrc-stream-recorder.sock")),
            PIPE_NAME
        );
        assert_eq!(
            pipe_name_for(Path::new(r"\\.\pipe\custom-test-pipe")),
            r"\\.\pipe\custom-test-pipe"
        );
    }

    #[test]
    fn listener_receives_show_settings() {
        let path = unique_pipe("receive");
        let listener = IpcListener::bind(&path).unwrap();

        assert!(send_message(&path, IpcMessage::ShowSettings).unwrap());
        assert_eq!(
            listener.recv_blocking(Duration::from_secs(2)).unwrap(),
            Some(IpcMessage::ShowSettings)
        );
        assert_eq!(listener.path(), path);
    }

    #[test]
    fn send_without_listener_returns_false() {
        let path = unique_pipe("missing");
        assert!(!send_message(&path, IpcMessage::ShowSettings).unwrap());
    }

    #[test]
    fn second_bind_reports_already_running() {
        let path = unique_pipe("second");
        let _listener = IpcListener::bind(&path).unwrap();
        assert!(matches!(
            IpcListener::bind(&path),
            Err(IpcError::AlreadyRunning)
        ));
    }

    #[test]
    fn recv_blocking_returns_none_at_deadline() {
        let path = unique_pipe("deadline");
        let listener = IpcListener::bind(&path).unwrap();
        assert_eq!(
            listener.recv_blocking(Duration::from_millis(50)).unwrap(),
            None
        );
    }

    #[test]
    fn try_recv_returns_none_without_a_message() {
        let path = unique_pipe("try");
        let listener = IpcListener::bind(&path).unwrap();
        assert_eq!(listener.try_recv().unwrap(), None);
    }
}

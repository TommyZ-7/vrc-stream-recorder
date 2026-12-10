// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows named-pipe implementation of the single-instance IPC.
//!
//! The server keeps one message-mode pipe instance open for its whole life and
//! reuses it with `DisconnectNamedPipe`/`ConnectNamedPipe`, so a second process
//! never observes a "no pipe" gap between messages. Every client connection
//! carries exactly one JSON message, matching the Unix implementation's
//! newline-terminated protocol.
//!
//! The pipe name is suffixed with the current Windows session id and a hash of
//! the current user SID. Fast user switching separates sessions, and two users
//! sharing one session cannot collide on the same object name.
//! `PIPE_REJECT_REMOTE_CLIENTS` blocks remote clients; the default process DACL
//! is the second access-control layer. A stricter per-user SID security
//! descriptor is not constructed here.
//!
//! The listener reuses a broken pipe instance with `DisconnectNamedPipe`/
//! `ConnectNamedPipe`. If the handle itself fails, recreation backs off
//! exponentially instead of polling every 50 ms, and a dropped listener
//! receiver stops the worker.

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING,
    ERROR_MORE_DATA, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_WRITE, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::{
    CopySid, GetLengthSid, GetTokenInformation, PSID, SECURITY_MAX_SID_SIZE, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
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
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken, ResetEvent, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{Error as WindowsError, PCWSTR};

use crate::{IpcError, IpcMessage};

/// Base name of the per-session single-instance pipe.
pub const PIPE_NAME_PREFIX: &str = r"\\.\pipe\vrc-stream-recorder";

/// Namespace shared by every named pipe on Windows.
const PIPE_NAMESPACE: &str = r"\\.\pipe\";

/// Maximum size of one JSON message, in bytes.
const PIPE_BUFFER_SIZE: u32 = 64 * 1024;

/// How long a connected client has to send its message before the connection
/// is discarded. This prevents a silent client from wedging the server.
const READ_TIMEOUT_MS: u32 = 1_000;

/// Maximum time `send_message` spends retrying a busy pipe. This is longer than
/// the server read timeout so a connection stuck with a silent client can be
/// discarded and the new client retried.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// One `WaitNamedPipeW` slice while retrying a busy pipe.
const SEND_POLL_MS: u32 = 250;

/// First delay after a pipe instance cannot be recreated.
const RECREATE_INITIAL_MS: u64 = 50;

/// Maximum delay between pipe recreation attempts.
const RECREATE_MAX_MS: u64 = 2_000;

/// Cancellation slice while waiting out a recreation backoff. The stop event
/// wakes the worker immediately; this bound only covers event-wait failures.
const RECREATE_STOP_SLICE_MS: u32 = 10;

/// Listening end of the single-instance pipe.
pub struct IpcListener {
    path: PathBuf,
    receiver: Receiver<Result<IpcMessage, IpcError>>,
    control: Arc<PipeControl>,
    thread: Option<JoinHandle<()>>,
}

impl IpcListener {
    /// Bind the per-session named pipe.
    ///
    /// `path` is used when it already names a pipe (`\\.\pipe\...`,
    /// case-insensitive); otherwise the application's per-session
    /// [`pipe_name`] is used so callers can keep passing a runtime-directory
    /// derived path. A busy pipe means another instance owns the
    /// single-instance role and is reported as [`IpcError::AlreadyRunning`].
    pub fn bind(path: &Path) -> Result<IpcListener, IpcError> {
        let pipe_name = pipe_name_for(path);
        let listener_path = PathBuf::from(&pipe_name);

        // Ask an existing instance to come to the front. A missing pipe is the
        // normal first-instance path; an unresponsive busy pipe is resolved by
        // the create call below.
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
        try_recv_channel(&self.receiver)
    }

    /// Waits up to `timeout` for the next message.
    ///
    /// A timeout is reported as `Ok(None)`. A stopped listener thread is an
    /// error so callers can log/recover instead of silently polling forever.
    pub fn recv_blocking(&self, timeout: Duration) -> Result<Option<IpcMessage>, IpcError> {
        recv_channel(&self.receiver, timeout)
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
/// Returns `Ok(false)` only when no listener exists. A pipe that stays busy
/// past the retry deadline returns [`IpcError::Timeout`], distinguishing a
/// present-but-unresponsive server from an absent one.
pub fn send_message(path: &Path, msg: IpcMessage) -> Result<bool, IpcError> {
    send_to_pipe(&pipe_name_for(path), msg)
}

/// Default pipe location for this Windows session.
pub fn default_socket_path(_runtime_dir: &Path) -> PathBuf {
    PathBuf::from(pipe_name())
}

/// Per-session, per-user pipe name.
///
/// The session id separates fast-user-switching sessions. The SID hash
/// separates two users who share one session (for example a console session
/// and a remote/helper account); without it, the first user's pipe DACL would
/// make the second user's bind fail with ERROR_ACCESS_DENIED. If the SID
/// cannot be read, a hash of `USERDOMAIN\USERNAME` keeps normal same-user
/// single-instance behavior working.
pub fn pipe_name() -> String {
    format!(
        "{PIPE_NAME_PREFIX}-session-{}-{:016x}",
        current_session_id(),
        user_scope_hash()
    )
}

fn current_session_id() -> u32 {
    let mut session_id = 0u32;
    // SAFETY: both calls take plain process identifiers/output pointers.
    let pid = unsafe { GetCurrentProcessId() };
    // SAFETY: `session_id` is a valid output pointer.
    let ok = unsafe { ProcessIdToSessionId(pid, &mut session_id) };
    if ok.is_ok() { session_id } else { 0 }
}

/// Hash the current user's SID, or fall back to the environment identity.
fn user_scope_hash() -> u64 {
    current_user_sid_hash().unwrap_or_else(fallback_user_hash)
}

/// Read the current process token's user SID and hash its binary form.
fn current_user_sid_hash() -> Option<u64> {
    // SAFETY: the process pseudo-handle is always valid for OpenProcessToken.
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    let token = OwnedHandle(token);

    let mut needed = 0u32;
    // SAFETY: a null buffer with length zero asks for the required size. The
    // expected ERROR_INSUFFICIENT_BUFFER is ignored; `needed` is still set.
    unsafe {
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut needed);
    }
    if needed == 0 {
        return None;
    }

    // TOKEN_USER contains a pointer, so keep the buffer pointer-aligned.
    let words = (needed as usize).div_ceil(size_of::<usize>());
    let mut buffer = vec![0usize; words];
    // SAFETY: `buffer` is at least `needed` bytes and lives through the call.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
    }
    .ok()?;

    // SAFETY: a successful TokenUser query fills a TOKEN_USER at the start of
    // the pointer-aligned buffer.
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let sid = user.User.Sid;
    if sid.0.is_null() {
        return None;
    }

    // SAFETY: `sid` points into the live token buffer; the SID length is
    // bounded by SECURITY_MAX_SID_SIZE.
    let sid_length = unsafe { GetLengthSid(sid) };
    if sid_length == 0 || sid_length > SECURITY_MAX_SID_SIZE {
        return None;
    }

    let mut sid_bytes = [0u8; SECURITY_MAX_SID_SIZE as usize];
    // SAFETY: destination is SECURITY_MAX_SID_SIZE bytes and source is a valid
    // SID of the length returned above.
    unsafe {
        CopySid(
            SECURITY_MAX_SID_SIZE,
            PSID(sid_bytes.as_mut_ptr() as *mut c_void),
            sid,
        )
    }
    .ok()?;

    Some(sid_hash(&sid_bytes[..sid_length as usize]))
}

/// Stable FNV-1a hash used only to shorten the SID in the pipe name.
fn sid_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Fallback identity hash when the process token cannot be queried.
fn fallback_user_hash() -> u64 {
    let domain = std::env::var_os("USERDOMAIN").unwrap_or_default();
    let user = std::env::var_os("USERNAME").unwrap_or_default();
    let mut identity = domain.to_string_lossy().into_owned();
    identity.push('\\');
    identity.push_str(&user.to_string_lossy());
    sid_hash(identity.as_bytes())
}

fn is_pipe_path(raw: &str) -> bool {
    raw.get(..PIPE_NAMESPACE.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PIPE_NAMESPACE))
}

fn pipe_name_for(path: &Path) -> String {
    // Non-UTF-8 paths cannot be valid pipe names (the pipe namespace is a
    // Unicode object-manager path); fall back to the application default
    // instead of manufacturing a lossy name.
    match path.to_str() {
        Some(raw) if is_pipe_path(raw) => raw.to_owned(),
        _ => pipe_name(),
    }
}

fn try_recv_channel(
    receiver: &Receiver<Result<IpcMessage, IpcError>>,
) -> Result<Option<IpcMessage>, IpcError> {
    match receiver.try_recv() {
        Ok(Ok(message)) => Ok(Some(message)),
        Ok(Err(err)) => Err(err),
        Err(TryRecvError::Empty) => Ok(None),
        Err(TryRecvError::Disconnected) => Err(listener_stopped()),
    }
}

fn recv_channel(
    receiver: &Receiver<Result<IpcMessage, IpcError>>,
    timeout: Duration,
) -> Result<Option<IpcMessage>, IpcError> {
    match receiver.recv_timeout(timeout) {
        Ok(Ok(message)) => Ok(Some(message)),
        Ok(Err(err)) => Err(err),
        Err(RecvTimeoutError::Timeout) => Ok(None),
        Err(RecvTimeoutError::Disconnected) => Err(listener_stopped()),
    }
}

fn listener_stopped() -> IpcError {
    IpcError::Io(io::Error::new(
        io::ErrorKind::BrokenPipe,
        "Windows IPC listener thread stopped",
    ))
}

fn send_to_pipe(pipe_name: &str, msg: IpcMessage) -> Result<bool, IpcError> {
    let wide: Vec<u16> = pipe_name.encode_utf16().chain(Some(0)).collect();
    let mut bytes = serde_json::to_vec(&msg)?;
    bytes.push(b'\n');
    let deadline = Instant::now() + SEND_TIMEOUT;

    loop {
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
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(IpcError::Timeout);
                    }
                    let wait_ms =
                        u32::try_from(remaining.as_millis().min(u128::from(SEND_POLL_MS)).max(1))
                            .unwrap_or(SEND_POLL_MS);

                    // SAFETY: `wide` is a valid pipe name.
                    let ready = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), wait_ms) };
                    if !ready.as_bool() {
                        // SAFETY: reads the error from WaitNamedPipeW.
                        let wait_error = unsafe { GetLastError() };
                        if wait_error.0 == ERROR_FILE_NOT_FOUND.0 {
                            return Ok(false);
                        }
                        if wait_error.0 == ERROR_ACCESS_DENIED.0 {
                            return Err(IpcError::Io(io::Error::from_raw_os_error(
                                wait_error.0 as i32,
                            )));
                        }
                        if Instant::now() >= deadline {
                            return Err(IpcError::Timeout);
                        }
                    }
                    // Always retry CreateFileW after a successful wait; a
                    // transient busy state must not end the loop.
                    continue;
                }
                _ => return Err(IpcError::Io(io_error(err))),
            },
        }
    }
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
    // and administrators for this session-scoped name.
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

/// Bounded exponential backoff for pipe recreation failures.
struct RecreateBackoff {
    next_ms: u64,
}

impl RecreateBackoff {
    fn new() -> Self {
        Self {
            next_ms: RECREATE_INITIAL_MS,
        }
    }

    /// Return the current delay and double it for the next failure.
    fn next_delay(&mut self) -> Duration {
        let delay = Duration::from_millis(self.next_ms);
        self.next_ms = self.next_ms.saturating_mul(2).min(RECREATE_MAX_MS);
        delay
    }

    fn reset(&mut self) {
        self.next_ms = RECREATE_INITIAL_MS;
    }
}

/// Wait out a recreation backoff, waking immediately on listener shutdown.
fn wait_for_recreate(control: &PipeControl, delay: Duration) -> bool {
    let deadline = Instant::now() + delay;
    while !control.stop.load(Ordering::SeqCst) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        let slice = u32::try_from(
            remaining
                .as_millis()
                .min(u128::from(RECREATE_STOP_SLICE_MS))
                .max(1),
        )
        .unwrap_or(RECREATE_STOP_SLICE_MS);

        // SAFETY: the stop event remains open while `control` is alive.
        let _ = unsafe { WaitForSingleObject(control.event.0, slice) };
    }
    false
}

fn pipe_thread(
    initial_pipe: isize,
    io_event: isize,
    pipe_name: String,
    sender: Sender<Result<IpcMessage, IpcError>>,
    control: Arc<PipeControl>,
) {
    let io_event = OwnedHandle::from_raw(io_event);
    let mut pipe = OwnedHandle::from_raw(initial_pipe);
    let mut backoff = RecreateBackoff::new();

    'run: loop {
        if control.stop.load(Ordering::SeqCst) {
            break;
        }

        match serve(&pipe, &control, io_event.0, &sender) {
            ServeOutcome::Continue => {}
            ServeOutcome::Stop => break,
            ServeOutcome::Recreate => {
                // A fatal handle failure is the only path that drops and
                // recreates the instance. Normal message turnover reuses the
                // handle, so the no-pipe window is limited to error recovery.
                drop(pipe);
                loop {
                    if control.stop.load(Ordering::SeqCst) {
                        break 'run;
                    }
                    match create_pipe(&pipe_name) {
                        Ok(handle) => {
                            pipe = OwnedHandle(handle);
                            backoff.reset();
                            break;
                        }
                        Err(err) => {
                            log::warn!(
                                "Windows IPC pipe recreation failed for {pipe_name}: {err}; \
                                 retrying with backoff"
                            );
                            if sender.send(Err(err)).is_err() {
                                break 'run;
                            }
                            let delay = backoff.next_delay();
                            if !wait_for_recreate(&control, delay) {
                                break 'run;
                            }
                        }
                    }
                }
            }
        }
    }
}

enum ServeOutcome {
    Continue,
    Stop,
    Recreate,
}

fn serve(
    pipe: &OwnedHandle,
    control: &PipeControl,
    io_event: HANDLE,
    sender: &Sender<Result<IpcMessage, IpcError>>,
) -> ServeOutcome {
    match connect(pipe.0, control, io_event) {
        ConnectResult::Connected => {}
        ConnectResult::Stopped => return ServeOutcome::Stop,
        ConnectResult::Failed => return ServeOutcome::Recreate,
    }

    match read_message(pipe.0, control, io_event) {
        ReadResult::Message(Ok(message)) => {
            if sender.send(Ok(message)).is_err() {
                return ServeOutcome::Stop;
            }
        }
        ReadResult::Message(Err(err)) => {
            if sender.send(Err(err)).is_err() {
                return ServeOutcome::Stop;
            }
        }
        ReadResult::Empty | ReadResult::Timeout => {}
        ReadResult::Stopped => return ServeOutcome::Stop,
    }

    // SAFETY: disconnects the client from the server instance we still own.
    // Reusing this handle (instead of dropping it) leaves the pipe object
    // present for the next ConnectNamedPipe, eliminating the reconnect gap.
    match unsafe { DisconnectNamedPipe(pipe.0) } {
        Ok(()) => {}
        Err(err) if win32_code(&err) == ERROR_PIPE_NOT_CONNECTED.0 => {}
        Err(_) => return ServeOutcome::Recreate,
    }
    ServeOutcome::Continue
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
                    IoWait::Timeout | IoWait::Failed => {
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

fn is_pipe_closed(code: u32) -> bool {
    code == ERROR_BROKEN_PIPE.0 || code == ERROR_PIPE_NOT_CONNECTED.0 || code == ERROR_NO_DATA.0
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
        Err(err) => {
            let code = win32_code(&err);
            if code == ERROR_IO_PENDING.0 {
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
            } else if is_pipe_closed(code) || code == ERROR_MORE_DATA.0 {
                // Oversized messages and clients that closed immediately are
                // discarded without parsing a partial JSON document.
                return ReadResult::Empty;
            } else if code == ERROR_OPERATION_ABORTED.0 {
                return if control.stop.load(Ordering::SeqCst) {
                    ReadResult::Stopped
                } else {
                    ReadResult::Empty
                };
            } else {
                return ReadResult::Message(Err(IpcError::Io(io_error(err))));
            }
        }
    }

    let mut read = 0u32;
    // SAFETY: `overlapped` belongs to the completed read operation.
    match unsafe { GetOverlappedResult(pipe, &overlapped, &mut read, false) } {
        Ok(()) => {}
        Err(err) => {
            let code = win32_code(&err);
            if is_pipe_closed(code) || code == ERROR_MORE_DATA.0 {
                return ReadResult::Empty;
            }
            if code == ERROR_OPERATION_ABORTED.0 {
                return if control.stop.load(Ordering::SeqCst) {
                    ReadResult::Stopped
                } else {
                    ReadResult::Empty
                };
            }
            return ReadResult::Message(Err(IpcError::Io(io_error(err))));
        }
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
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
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

    fn raw_send(path: &Path, bytes: &[u8]) -> bool {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is a valid pipe name and the handle is closed by
        // `OwnedHandle`.
        let handle = match unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        } {
            Ok(handle) => OwnedHandle(handle),
            Err(_) => return false,
        };
        let mut written = 0u32;
        // SAFETY: the pipe is connected and `bytes` lives through the call.
        unsafe { WriteFile(handle.0, Some(bytes), Some(&mut written), None).is_ok() }
    }

    #[test]
    fn default_socket_path_is_the_per_session_pipe() {
        assert_eq!(
            default_socket_path(Path::new(r"C:\Users\test\AppData\Local\Temp")),
            PathBuf::from(pipe_name())
        );
    }

    #[test]
    fn pipe_name_is_stable_and_session_scoped() {
        let first = pipe_name();
        assert_eq!(first, pipe_name());
        assert!(first.starts_with(PIPE_NAME_PREFIX));
        assert!(first.contains("-session-"));
        // Session id plus a 16-hex-digit user SID hash.
        assert!(
            first
                .rsplit('-')
                .next()
                .is_some_and(|hash| hash.len() == 16 && hash.chars().all(|c| c.is_ascii_hexdigit())),
            "pipe name does not end with a user SID hash: {first}"
        );
    }

    #[test]
    fn sid_hash_is_stable_and_distinguishes_users() {
        let alice = [1u8, 2, 3, 4, 5];
        let bob = [1u8, 2, 3, 4, 6];

        assert_eq!(sid_hash(&alice), sid_hash(&alice));
        assert_ne!(sid_hash(&alice), sid_hash(&bob));
        assert_eq!(sid_hash(&[]), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn recreate_backoff_doubles_and_caps() {
        let mut backoff = RecreateBackoff::new();
        let mut delays = Vec::new();
        for _ in 0..8 {
            delays.push(backoff.next_delay().as_millis() as u64);
        }

        assert_eq!(
            delays,
            [50, 100, 200, 400, 800, 1600, 2000, 2000],
            "backoff must be bounded and must not poll every 50 ms forever"
        );

        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(50));
    }

    #[test]
    fn runtime_paths_resolve_to_the_default_pipe() {
        assert_eq!(
            pipe_name_for(Path::new(r"C:\Users\test\runtime\vrc-stream-recorder.sock")),
            pipe_name()
        );
    }

    #[test]
    fn explicit_pipe_paths_preserve_the_namespace_and_name() {
        assert_eq!(
            pipe_name_for(Path::new(r"\\.\pipe\custom-test-pipe")),
            r"\\.\pipe\custom-test-pipe"
        );
        assert_eq!(
            pipe_name_for(Path::new(r"\\.\PIPE\custom-test-pipe")),
            r"\\.\PIPE\custom-test-pipe"
        );
    }

    #[test]
    fn non_utf8_paths_fall_back_to_the_default_pipe() {
        let path = PathBuf::from(std::ffi::OsString::from_wide(&[0xD800]));
        assert!(path.to_str().is_none());
        assert_eq!(pipe_name_for(&path), pipe_name());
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
    fn back_to_back_messages_reuse_the_pipe_instance() {
        let path = unique_pipe("reconnect");
        let listener = IpcListener::bind(&path).unwrap();

        for _ in 0..2 {
            assert!(send_message(&path, IpcMessage::ShowSettings).unwrap());
            assert_eq!(
                listener.recv_blocking(Duration::from_secs(2)).unwrap(),
                Some(IpcMessage::ShowSettings)
            );
        }
    }

    #[test]
    fn oversized_message_is_discarded_and_the_listener_recovers() {
        let path = unique_pipe("oversized");
        let listener = IpcListener::bind(&path).unwrap();

        let oversized = vec![b'x'; PIPE_BUFFER_SIZE as usize + 1024];
        let _ = raw_send(&path, &oversized);
        assert_eq!(
            listener.recv_blocking(Duration::from_millis(400)).unwrap(),
            None
        );

        assert!(send_message(&path, IpcMessage::ShowSettings).unwrap());
        assert_eq!(
            listener.recv_blocking(Duration::from_secs(2)).unwrap(),
            Some(IpcMessage::ShowSettings)
        );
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

    #[test]
    fn a_disconnected_listener_channel_is_an_error() {
        let (sender, receiver) = crossbeam_channel::unbounded::<Result<IpcMessage, IpcError>>();
        drop(sender);

        assert!(matches!(try_recv_channel(&receiver), Err(IpcError::Io(_))));
        assert!(matches!(
            recv_channel(&receiver, Duration::from_millis(10)),
            Err(IpcError::Io(_))
        ));
    }
}

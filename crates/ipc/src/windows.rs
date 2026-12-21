// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows named-pipe transport for the versioned bidirectional IPC.
//!
//! Pipes are session- and user-SID-scoped, constructed as byte-mode duplex
//! overlapped instances with `PIPE_REJECT_REMOTE_CLIENTS`, and each connection
//! stays open for many frames. The listener checks for an existing instance
//! using `FILE_FLAG_FIRST_PIPE_INSTANCE` without sending application frames.

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING,
    ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Security::{
    CopySid, GetLengthSid, GetTokenInformation, PSID, SECURITY_MAX_SID_SIZE, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{Error as WindowsError, PCWSTR};

use crate::framing::{decode_len, encode_frame};
use crate::transport::{CONNECT_POLL, WRITE_TIMEOUT, ensure_frame_size};
use crate::{IpcError, MAX_FRAME_BYTES};

/// Base name of the per-session, per-user pipes.
pub const PIPE_NAME_PREFIX: &str = r"\\.\pipe\vrc-stream-recorder";
const PIPE_NAMESPACE: &str = r"\\.\pipe\";
const MAX_INSTANCES: u32 = 16;
const PIPE_BUFFER_SIZE: u32 = 64 * 1024;
const ACCEPT_POLL_MS: u64 = 10;

/// Endpoint for the recording daemon (session/user scoped).
pub fn daemon_endpoint(_runtime_dir: &Path) -> PathBuf {
    PathBuf::from(scoped_pipe_name("daemon"))
}

/// Endpoint for the settings GUI's focus listener (session/user scoped).
pub fn gui_endpoint(_runtime_dir: &Path) -> PathBuf {
    PathBuf::from(scoped_pipe_name("gui"))
}

/// Backwards-compatible name for the daemon's pipe.
pub fn pipe_name() -> String {
    scoped_pipe_name("daemon")
}

fn scoped_pipe_name(kind: &str) -> String {
    #[cfg(feature = "test-endpoint-scope")]
    if let Some(scope) =
        std::env::var_os("VRC_IPC_TEST_ENDPOINT_SCOPE").filter(|value| !value.is_empty())
    {
        return scoped_pipe_name_with_scope(kind, &scope.to_string_lossy());
    }
    scoped_pipe_name_with_scope(kind, "")
}

fn scoped_pipe_name_with_scope(kind: &str, scope: &str) -> String {
    let scope_part = if scope.is_empty() {
        String::new()
    } else {
        format!("-scope-{:016x}", sid_hash(scope.as_bytes()))
    };
    format!(
        "{PIPE_NAME_PREFIX}-{kind}{scope_part}-session-{}-{:016x}",
        current_session_id(),
        user_scope_hash()
    )
}

#[cfg(feature = "test-endpoint-scope")]
pub(crate) fn daemon_endpoint_scoped(scope: &str) -> PathBuf {
    PathBuf::from(scoped_pipe_name_with_scope("daemon", scope))
}

#[cfg(feature = "test-endpoint-scope")]
pub(crate) fn gui_endpoint_scoped(scope: &str) -> PathBuf {
    PathBuf::from(scoped_pipe_name_with_scope("gui", scope))
}

fn endpoint_pipe_name(endpoint: &Path) -> Result<String, IpcError> {
    let Some(raw) = endpoint.to_str() else {
        return Err(IpcError::Protocol(format!(
            "invalid named-pipe endpoint path: {}",
            endpoint.display()
        )));
    };
    if raw
        .get(..PIPE_NAMESPACE.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PIPE_NAMESPACE))
    {
        Ok(raw.trim_end_matches('\0').to_owned())
    } else {
        Err(IpcError::Protocol(format!(
            "endpoint is not a named pipe: {}",
            endpoint.display()
        )))
    }
}

/// Wrapper that closes a Win32 handle exactly once and may be shared between
/// the reader/writer threads.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: ownership of the handle was transferred to this wrapper.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

// SAFETY: Win32 pipe handles are safe to use concurrently for independent
// overlapped read/write operations; all mutation happens through OS calls.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

struct StopEvent(HANDLE);

impl StopEvent {
    fn new() -> Result<Self, IpcError> {
        // SAFETY: manual-reset, initially unsignaled event has no preconditions.
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|err| IpcError::Io(io_error(&err)))?;
        Ok(Self(handle))
    }

    fn signal(&self) {
        // SAFETY: event handle remains open while this wrapper is alive.
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for StopEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: ownership of the event handle was transferred here.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

// SAFETY: Win32 event handles are thread-safe.
unsafe impl Send for StopEvent {}
unsafe impl Sync for StopEvent {}

/// Listening end of the Windows named pipe.
pub struct FrameListener {
    path: PathBuf,
    receiver: Receiver<FrameConnection>,
    stop: Arc<AtomicBool>,
    wake: Arc<StopEvent>,
    thread: Option<JoinHandle<()>>,
}

impl FrameListener {
    /// Bind a new session/user-scoped named-pipe listener. If another listener
    /// already owns `endpoint`, returns `AlreadyRunning` without sending any
    /// frame to it.
    pub fn bind(endpoint: &Path) -> Result<Self, IpcError> {
        let name = endpoint_pipe_name(endpoint)?;
        let wake = Arc::new(StopEvent::new()?);
        let initial = create_pipe(&name, true).map_err(|err| match &err {
            IpcError::Io(io)
                if matches!(
                    io.raw_os_error(),
                    Some(code)
                        if code == ERROR_ACCESS_DENIED.0 as i32
                            || code == ERROR_PIPE_BUSY.0 as i32
                ) =>
            {
                IpcError::AlreadyRunning
            }
            _ => err,
        })?;

        let initial = OwnedHandle(initial);
        let (sender, receiver) = crossbeam_channel::unbounded::<FrameConnection>();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_wake = Arc::clone(&wake);
        let thread_name = name.clone();
        let thread = thread::Builder::new()
            .name("windows-ipc-accept".to_owned())
            .spawn(move || {
                accept_loop(initial, &thread_name, thread_wake, thread_stop, sender);
            })
            .map_err(IpcError::Io)?;

        Ok(Self {
            path: endpoint.to_path_buf(),
            receiver,
            stop,
            wake,
            thread: Some(thread),
        })
    }

    pub fn accept(&self) -> Result<FrameConnection, IpcError> {
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Err(IpcError::Closed);
            }
            match self
                .receiver
                .recv_timeout(Duration::from_millis(ACCEPT_POLL_MS))
            {
                Ok(connection) => return Ok(connection),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(IpcError::Closed),
            }
        }
    }

    pub(crate) fn stop_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop accepting new connections and wake the accept thread promptly.
    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.signal();
    }
}

impl Drop for FrameListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.signal();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn accept_loop(
    initial: OwnedHandle,
    pipe_name: &str,
    wake: Arc<StopEvent>,
    stop: Arc<AtomicBool>,
    sender: crossbeam_channel::Sender<FrameConnection>,
) {
    let mut pending = Some(initial);

    while !stop.load(Ordering::SeqCst) {
        let Some(pipe) = pending.take() else {
            match create_pipe(pipe_name, false) {
                Ok(handle) => {
                    pending = Some(OwnedHandle(handle));
                    continue;
                }
                Err(err) => {
                    log::warn!("Windows IPC pipe recreation failed for {pipe_name}: {err}");
                    wait_slice(&stop);
                    continue;
                }
            }
        };

        match connect_pipe(pipe.0, &wake) {
            ConnectOutcome::Connected => {
                // The listener instance now belongs to a live connection;
                // create the next instance for following clients.
                let next = create_pipe(pipe_name, false);
                if sender.send(FrameConnection::from_handle(pipe)).is_err() {
                    break;
                }
                match next {
                    Ok(handle) => pending = Some(OwnedHandle(handle)),
                    Err(err) => {
                        log::warn!("Windows IPC pipe recreation failed for {pipe_name}: {err}");
                        wait_slice(&stop);
                    }
                }
            }
            ConnectOutcome::Stopped => break,
            ConnectOutcome::Failed => {
                // Drop the broken instance and retry with a short bounded
                // delay instead of spinning.
                drop(pipe);
                wait_slice(&stop);
            }
        }
    }
}

fn wait_slice(stop: &AtomicBool) {
    let deadline = Instant::now() + Duration::from_millis(50);
    while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
}

enum ConnectOutcome {
    Connected,
    Stopped,
    Failed,
}

fn connect_pipe(pipe: HANDLE, wake: &StopEvent) -> ConnectOutcome {
    let Ok(io_event) = StopEvent::new() else {
        return ConnectOutcome::Failed;
    };
    let mut overlapped = OVERLAPPED {
        hEvent: io_event.0,
        ..Default::default()
    };
    // SAFETY: `pipe` is an overlapped server instance and `overlapped` lives
    // through the wait/cancel cycle.
    match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
        Ok(()) => ConnectOutcome::Connected,
        Err(err) => match win32_code(&err) {
            code if code == ERROR_IO_PENDING.0 => match wait_for_io(io_event.0, wake.0, u32::MAX) {
                IoWait::Ready => overlapped_connect_result(pipe, &overlapped),
                IoWait::Stop => {
                    cancel_and_drain(pipe, &overlapped);
                    ConnectOutcome::Stopped
                }
                IoWait::Timeout | IoWait::Failed => {
                    cancel_and_drain(pipe, &overlapped);
                    ConnectOutcome::Failed
                }
            },
            code if code == ERROR_PIPE_CONNECTED.0 => ConnectOutcome::Connected,
            _ => ConnectOutcome::Failed,
        },
    }
}

fn overlapped_connect_result(pipe: HANDLE, overlapped: &OVERLAPPED) -> ConnectOutcome {
    let mut transferred = 0u32;
    // SAFETY: `overlapped` belongs to the completed connect operation.
    match unsafe { GetOverlappedResult(pipe, overlapped, &mut transferred, false) } {
        Ok(()) => ConnectOutcome::Connected,
        Err(err)
            if matches!(
                win32_code(&err),
                code if code == ERROR_PIPE_CONNECTED.0
                    || code == ERROR_NO_DATA.0
                    || code == ERROR_BROKEN_PIPE.0
            ) =>
        {
            ConnectOutcome::Connected
        }
        Err(_) => ConnectOutcome::Failed,
    }
}

fn create_pipe(pipe_name: &str, first_instance: bool) -> Result<HANDLE, IpcError> {
    let wide: Vec<u16> = pipe_name.encode_utf16().chain(Some(0)).collect();
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first_instance {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    // SAFETY: `wide` is a NUL-terminated pipe name; the default DACL is the
    // current process token's owner-only DACL and the name is session/user
    // scoped; PIPE_REJECT_REMOTE_CLIENTS blocks remote access.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            open_mode,
            pipe_mode,
            MAX_INSTANCES,
            PIPE_BUFFER_SIZE,
            PIPE_BUFFER_SIZE,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        // SAFETY: read the error immediately after the failed call.
        let code = unsafe { GetLastError() };
        return Err(IpcError::Io(io::Error::from_raw_os_error(code.0 as i32)));
    }
    Ok(handle)
}

/// A bidirectional named-pipe connection. Clones share the underlying handle
/// and can perform independent overlapped reads and writes.
pub struct FrameConnection {
    handle: Arc<OwnedHandle>,
}

impl FrameConnection {
    fn from_handle(owned: OwnedHandle) -> Self {
        Self {
            handle: Arc::new(owned),
        }
    }

    pub fn connect(endpoint: &Path, timeout: Duration) -> Result<Self, IpcError> {
        let name = endpoint_pipe_name(endpoint)?;
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let deadline = Instant::now() + timeout;

        loop {
            // SAFETY: `wide` is NUL-terminated; flags request overlapped
            // full-duplex access.
            let opened = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                    None,
                )
            };
            match opened {
                Ok(handle) => return Ok(Self::from_handle(OwnedHandle(handle))),
                Err(err) => {
                    let code = win32_code(&err);
                    if code == ERROR_FILE_NOT_FOUND.0 {
                        if Instant::now() >= deadline {
                            return Err(IpcError::Io(io_error(&err)));
                        }
                        thread::sleep(CONNECT_POLL);
                        continue;
                    }
                    if code == ERROR_PIPE_BUSY.0 {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            return Err(IpcError::Timeout);
                        }
                        let wait_ms =
                            u32::try_from(remaining.as_millis().clamp(1, 250)).unwrap_or(250);
                        // SAFETY: `wide` is a valid pipe name.
                        let ready = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), wait_ms) };
                        if !ready.as_bool() {
                            // SAFETY: read the error immediately after failure.
                            let wait_err = unsafe { GetLastError() };
                            if wait_err.0 == ERROR_FILE_NOT_FOUND.0 {
                                if Instant::now() >= deadline {
                                    return Err(IpcError::Io(io_error(&err)));
                                }
                                thread::sleep(CONNECT_POLL);
                            }
                        }
                        if Instant::now() >= deadline {
                            return Err(IpcError::Timeout);
                        }
                        continue;
                    }
                    return Err(IpcError::Io(io_error(&err)));
                }
            }
        }
    }

    pub fn send(&mut self, frame: &[u8]) -> Result<(), IpcError> {
        ensure_frame_size(frame)?;
        let encoded = encode_frame(frame)?;
        let deadline = Instant::now() + WRITE_TIMEOUT;
        let mut offset = 0usize;
        while offset < encoded.len() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(IpcError::Timeout);
            }
            let written = overlapped_write(&self.handle.0, &encoded[offset..], remaining)?;
            if written == 0 {
                return Err(IpcError::Closed);
            }
            offset += written;
        }
        Ok(())
    }

    pub fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>, IpcError> {
        let deadline = Instant::now() + timeout;
        let mut header = [0u8; 4];
        read_exact_deadline(&self.handle.0, &mut header, deadline)?;
        let len = decode_len(header)?;
        debug_assert!(len <= MAX_FRAME_BYTES);
        let mut payload = vec![0u8; len];
        read_exact_deadline(&self.handle.0, &mut payload, deadline)?;
        Ok(payload)
    }

    pub(crate) fn try_clone(&self) -> Result<Self, IpcError> {
        Ok(Self {
            handle: Arc::clone(&self.handle),
        })
    }

    pub(crate) fn shutdown(&self) {
        // SAFETY: canceling all pending I/O on this handle wakes a reader or
        // writer; the handle remains open until all Arc clones are dropped.
        unsafe {
            let _ = CancelIoEx(self.handle.0, None);
        }
    }
}

fn read_exact_deadline(
    handle: &HANDLE,
    mut buffer: &mut [u8],
    deadline: Instant,
) -> Result<(), IpcError> {
    while !buffer.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(IpcError::Timeout);
        }
        let read = overlapped_read(handle, buffer, remaining)?;
        if read == 0 {
            return Err(IpcError::Closed);
        }
        let (_, rest) = buffer.split_at_mut(read);
        buffer = rest;
    }
    Ok(())
}

fn overlapped_read(
    handle: &HANDLE,
    buffer: &mut [u8],
    timeout: Duration,
) -> Result<usize, IpcError> {
    let event = StopEvent::new()?;
    let mut overlapped = OVERLAPPED {
        hEvent: event.0,
        ..Default::default()
    };
    // SAFETY: `handle` is an overlapped pipe handle, buffer lives through the
    // operation, and overlapped is drained before this function returns.
    match unsafe { ReadFile(*handle, Some(buffer), None, Some(&mut overlapped)) } {
        Ok(()) => {}
        Err(err) => match win32_code(&err) {
            code if code == ERROR_IO_PENDING.0 => {
                let timeout_ms = duration_ms_ceil(timeout);
                if !wait_for_single(event.0, timeout_ms) {
                    cancel_and_drain(*handle, &overlapped);
                    return Err(IpcError::Timeout);
                }
            }
            code if is_pipe_closed(code) || code == ERROR_OPERATION_ABORTED.0 => {
                return Err(IpcError::Closed);
            }
            _ => return Err(IpcError::Io(io_error(&err))),
        },
    }
    let mut read = 0u32;
    // SAFETY: overlapped operation has completed or was issued successfully.
    match unsafe { GetOverlappedResult(*handle, &overlapped, &mut read, false) } {
        Ok(()) => Ok(read as usize),
        Err(err)
            if is_pipe_closed(win32_code(&err))
                || win32_code(&err) == ERROR_OPERATION_ABORTED.0 =>
        {
            Err(IpcError::Closed)
        }
        Err(err) => Err(IpcError::Io(io_error(&err))),
    }
}

fn overlapped_write(handle: &HANDLE, buffer: &[u8], timeout: Duration) -> Result<usize, IpcError> {
    let event = StopEvent::new()?;
    let mut overlapped = OVERLAPPED {
        hEvent: event.0,
        ..Default::default()
    };
    // SAFETY: `handle` is an overlapped duplex pipe, buffer lives through the
    // operation, and overlapped is drained before returning.
    match unsafe { WriteFile(*handle, Some(buffer), None, Some(&mut overlapped)) } {
        Ok(()) => {}
        Err(err) => match win32_code(&err) {
            code if code == ERROR_IO_PENDING.0 => {
                let timeout_ms = duration_ms_ceil(timeout);
                if !wait_for_single(event.0, timeout_ms) {
                    cancel_and_drain(*handle, &overlapped);
                    return Err(IpcError::Timeout);
                }
            }
            code if is_pipe_closed(code) || code == ERROR_OPERATION_ABORTED.0 => {
                return Err(IpcError::Closed);
            }
            _ => return Err(IpcError::Io(io_error(&err))),
        },
    }
    let mut written = 0u32;
    // SAFETY: overlapped operation has completed.
    match unsafe { GetOverlappedResult(*handle, &overlapped, &mut written, false) } {
        Ok(()) => Ok(written as usize),
        Err(err)
            if is_pipe_closed(win32_code(&err))
                || win32_code(&err) == ERROR_OPERATION_ABORTED.0 =>
        {
            Err(IpcError::Closed)
        }
        Err(err) => Err(IpcError::Io(io_error(&err))),
    }
}

fn wait_for_single(event: HANDLE, timeout_ms: u32) -> bool {
    // SAFETY: event handle remains open for the duration of the wait.
    let result = unsafe { WaitForSingleObject(event, timeout_ms) };
    result == WAIT_OBJECT_0
}

fn duration_ms_ceil(duration: Duration) -> u32 {
    let millis = duration.as_millis().min(u128::from(u32::MAX)).max(1);
    u32::try_from(millis).unwrap_or(u32::MAX)
}

enum IoWait {
    Ready,
    Stop,
    Timeout,
    Failed,
}

fn wait_for_io(io_event: HANDLE, stop_event: HANDLE, timeout_ms: u32) -> IoWait {
    // SAFETY: both handles remain open for the call.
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

fn cancel_and_drain(pipe: HANDLE, overlapped: &OVERLAPPED) {
    // SAFETY: cancel the specific operation and wait for completion before
    // `overlapped` leaves the stack.
    unsafe {
        let _ = CancelIoEx(pipe, Some(overlapped));
    }
    let mut transferred = 0u32;
    // SAFETY: waiting drains the canceled operation.
    unsafe {
        let _ = GetOverlappedResult(pipe, overlapped, &mut transferred, true);
    }
}

fn is_pipe_closed(code: u32) -> bool {
    code == ERROR_BROKEN_PIPE.0 || code == ERROR_PIPE_NOT_CONNECTED.0 || code == ERROR_NO_DATA.0
}

fn current_session_id() -> u32 {
    let mut session_id = 0u32;
    // SAFETY: both calls take plain process identifiers/output pointers.
    let pid = unsafe { GetCurrentProcessId() };
    // SAFETY: `session_id` is a valid output pointer.
    let ok = unsafe { ProcessIdToSessionId(pid, &mut session_id) };
    if ok.is_ok() { session_id } else { 0 }
}

fn user_scope_hash() -> u64 {
    current_user_sid_hash().unwrap_or_else(fallback_user_hash)
}

fn current_user_sid_hash() -> Option<u64> {
    // SAFETY: the process pseudo-handle is valid for OpenProcessToken.
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    let token = OwnedHandle(token);
    let mut needed = 0u32;
    // SAFETY: null buffer with length zero asks for the needed size.
    unsafe {
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut needed);
    }
    if needed == 0 {
        return None;
    }
    let words = (needed as usize).div_ceil(size_of::<usize>());
    let mut buffer = vec![0usize; words];
    // SAFETY: pointer-aligned buffer of at least `needed` bytes.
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
    // SAFETY: successful TokenUser query filled TOKEN_USER at buffer start.
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let sid = user.User.Sid;
    if sid.0.is_null() {
        return None;
    }
    // SAFETY: `sid` points into the live token buffer.
    let sid_length = unsafe { GetLengthSid(sid) };
    if sid_length == 0 || sid_length > SECURITY_MAX_SID_SIZE {
        return None;
    }
    let mut sid_bytes = [0u8; SECURITY_MAX_SID_SIZE as usize];
    // SAFETY: destination is SECURITY_MAX_SID_SIZE bytes and source is valid.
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

fn sid_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn fallback_user_hash() -> u64 {
    let domain = std::env::var_os("USERDOMAIN").unwrap_or_default();
    let user = std::env::var_os("USERNAME").unwrap_or_default();
    let mut identity = domain.to_string_lossy().into_owned();
    identity.push('\\');
    identity.push_str(&user.to_string_lossy());
    sid_hash(identity.as_bytes())
}

fn win32_code(error: &WindowsError) -> u32 {
    error.code().0 as u32 & 0xFFFF
}

fn io_error(error: &WindowsError) -> io::Error {
    io::Error::from_raw_os_error(win32_code(error) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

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
    fn endpoints_are_distinct_and_session_user_scoped() {
        let daemon = scoped_pipe_name("daemon");
        let gui = scoped_pipe_name("gui");
        assert!(daemon.starts_with(PIPE_NAME_PREFIX));
        assert!(daemon.contains("-session-"));
        assert!(daemon.contains("daemon"));
        assert!(gui.contains("gui"));
        assert_ne!(daemon, gui);
        let hash = daemon.rsplit('-').next().unwrap();
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn non_pipe_endpoint_is_rejected() {
        assert!(matches!(
            endpoint_pipe_name(Path::new(r"C:\Temp\app.sock")),
            Err(IpcError::Protocol(_))
        ));
    }

    #[test]
    fn sid_hash_is_stable_and_distinguishes_users() {
        let alice = [1u8, 2, 3, 4, 5];
        let bob = [1u8, 2, 3, 4, 6];
        assert_eq!(sid_hash(&alice), sid_hash(&alice));
        assert_ne!(sid_hash(&alice), sid_hash(&bob));
    }

    #[test]
    fn listener_roundtrips_frames_larger_than_old_buffer() {
        let endpoint = unique_pipe("roundtrip");
        let listener = FrameListener::bind(&endpoint).unwrap();
        let server = thread::spawn(move || {
            let mut server = listener.accept().unwrap();
            let received = server.recv(Duration::from_secs(5)).unwrap();
            server.send(b"reply").unwrap();
            received
        });
        let mut client = FrameConnection::connect(&endpoint, Duration::from_secs(2)).unwrap();
        let payload = vec![b'a'; 200 * 1024];
        client.send(&payload).unwrap();
        assert_eq!(server.join().unwrap(), payload);
        assert_eq!(client.recv(Duration::from_secs(2)).unwrap(), b"reply");
    }

    #[test]
    fn duplicate_listener_bind_reports_already_running() {
        let endpoint = unique_pipe("duplicate");
        let _listener = FrameListener::bind(&endpoint).unwrap();
        assert!(matches!(
            FrameListener::bind(&endpoint),
            Err(IpcError::AlreadyRunning)
        ));
    }
}

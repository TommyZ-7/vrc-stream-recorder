// SPDX-License-Identifier: GPL-3.0-or-later

//! Console control events for graceful shutdown.
//!
//! Ctrl+C, Ctrl+Break, console close, logoff, and shutdown are translated into
//! one channel message. The application worker thread forwards the message to
//! the controller so an active recording is finalized instead of being killed
//! with the process. The handler itself only sends on a channel, as required
//! for code that runs inside a Windows control handler.

use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, Sender};

use vrc_platform::PlatformError;
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT,
    CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    SetConsoleCtrlHandler, SetStdHandle,
};
use windows::core::{BOOL, w};

/// Sender used by the static control handler.
static QUIT_TX: OnceLock<Sender<()>> = OnceLock::new();

/// Install a console control handler and return its event receiver.
///
/// Only the first call can install a handler; later calls return an error
/// because the process-wide handler already owns the static sender.
pub fn install_quit_handler() -> Result<Receiver<()>, PlatformError> {
    let (tx, rx) = mpsc::channel();
    if QUIT_TX.set(tx).is_err() {
        return Err(PlatformError::Io(std::io::Error::other(
            "a console control handler is already installed",
        )));
    }

    // SAFETY: `handler` is a valid PHANDLER_ROUTINE and the add flag registers
    // it for this process. The handler only reads a static channel.
    unsafe { SetConsoleCtrlHandler(Some(handler), true) }.map_err(|err| {
        PlatformError::Io(std::io::Error::other(format!(
            "failed to install the console control handler: {err}"
        )))
    })?;

    Ok(rx)
}

/// Attach this GUI process to the console that launched it, if any.
///
/// `--check`, `--help`, and `--debug` are normally run from a terminal while
/// the binary is built with the `windows` subsystem, where the process starts
/// without stdout/stderr. Attaching to the parent console and reopening
/// `CONOUT$` restores normal CLI output without showing a modal dialog.
pub fn attach_parent_console() {
    // Redirected stdout/stderr must be preserved. In particular, packaging
    // scripts run `--check` with Start-Process redirection; replacing those
    // pipes with CONOUT$ would hide the check output and break the release.
    // SAFETY: GetStdHandle is safe to query; an invalid handle simply means
    // that stream was not inherited.
    let stdout_ready = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }
        .map(|handle| !handle.is_invalid())
        .unwrap_or(false);
    // SAFETY: same as stdout.
    let stderr_ready = unsafe { GetStdHandle(STD_ERROR_HANDLE) }
        .map(|handle| !handle.is_invalid())
        .unwrap_or(false);
    if stdout_ready && stderr_ready {
        return;
    }

    // SAFETY: AttachConsole accepts the documented parent-process constant and
    // fails harmlessly when the process was started from Explorer.
    let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok();

    // Fill only the missing streams. Existing redirected handles stay intact.
    // SAFETY: `CONOUT$` is a static NUL-terminated name. The returned handle
    // is intentionally kept open for the process lifetime.
    unsafe {
        if let Ok(handle) = CreateFileW(
            w!("CONOUT$"),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            if !handle.is_invalid() {
                if !stdout_ready {
                    let _ = SetStdHandle(STD_OUTPUT_HANDLE, handle);
                }
                if !stderr_ready {
                    let _ = SetStdHandle(STD_ERROR_HANDLE, handle);
                }
                // `SetStdHandle` stores the raw handle; it is intentionally
                // kept valid for the process lifetime instead of closed here.
            }
        }
    }

    log::debug!(
        "parent console attach attempted (attached={attached}, stdout_ready={stdout_ready}, stderr_ready={stderr_ready})"
    );
}

unsafe extern "system" fn handler(control: u32) -> BOOL {
    let handled = matches!(
        control,
        CTRL_C_EVENT
            | CTRL_BREAK_EVENT
            | CTRL_CLOSE_EVENT
            | CTRL_LOGOFF_EVENT
            | CTRL_SHUTDOWN_EVENT
    );

    if handled {
        if let Some(tx) = QUIT_TX.get() {
            // Ignore a disconnected receiver: the application is already
            // shutting down.
            let _ = tx.send(());
        }
    }

    BOOL::from(handled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_events_are_recognized() {
        // SAFETY: the handler has no Rust-side preconditions; it only sends on
        // an optional channel.
        unsafe {
            assert_eq!(handler(CTRL_C_EVENT), BOOL::from(true));
            assert_eq!(handler(CTRL_CLOSE_EVENT), BOOL::from(true));
            assert_eq!(handler(0xFFFF), BOOL::from(false));
        }
    }
}

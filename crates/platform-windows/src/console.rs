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
use windows::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    SetConsoleCtrlHandler,
};
use windows::core::BOOL;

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

/// Forward shutdown control events to the application worker.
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

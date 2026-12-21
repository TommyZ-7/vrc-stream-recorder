// SPDX-License-Identifier: GPL-3.0-or-later

//! Single-instance focus endpoint owned by the settings GUI process.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use vrc_ipc::{FrameListener, IpcError, serve_one_focus_request};
use vrc_ui::SharedUiContext;

/// Listener that wakes/focuses the existing settings window.
pub struct FocusListener {
    listener: Arc<FrameListener>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FocusListener {
    /// Bind the GUI focus endpoint and start accepting ShowSettings requests.
    pub fn spawn(
        endpoint: PathBuf,
        focus_requested: Arc<AtomicBool>,
        context: SharedUiContext,
    ) -> Result<Self, IpcError> {
        let listener = Arc::new(FrameListener::bind(&endpoint)?);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_listener = Arc::clone(&listener);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("gui-focus-listener".to_owned())
            .spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    match thread_listener.accept() {
                        Ok(mut connection) => {
                            if serve_one_focus_request(&mut connection, Duration::from_secs(1))
                                .is_ok()
                            {
                                focus_requested.store(true, Ordering::SeqCst);
                                if let Some(ctx) = context
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .clone()
                                {
                                    ctx.request_repaint();
                                }
                            }
                        }
                        Err(IpcError::Closed) => break,
                        Err(_) => thread::sleep(Duration::from_millis(10)),
                    }
                }
            })
            .map_err(IpcError::Io)?;
        Ok(Self {
            listener,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for FocusListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.listener.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

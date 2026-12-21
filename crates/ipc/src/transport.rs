// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared bounds and UTF-8-safe chunking for local IPC.

use std::time::Duration;

use crate::{IpcError, MAX_FRAME_BYTES};

pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const CONNECT_POLL: Duration = Duration::from_millis(10);

/// Split text into UTF-8-safe pieces small enough to stay well below the
/// maximum serialized frame size even after JSON escaping.
pub(crate) fn diagnostics_chunks(text: &str) -> Vec<String> {
    // Leave ample room for JSON escaping and the frame envelope.
    let target = (MAX_FRAME_BYTES / 8).max(1024);
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < text.len() {
        let mut end = (start + target).min(text.len());
        while end < text.len() && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            // A single character larger than target is impossible with
            // target >= 1024 bytes, but advance safely to satisfy progress.
            end = text[start..]
                .char_indices()
                .nth(1)
                .map(|(idx, _)| start + idx)
                .unwrap_or(text.len());
        }
        chunks.push(text[start..end].to_owned());
        start = end;
    }
    chunks
}

pub(crate) fn ensure_frame_size(payload: &[u8]) -> Result<(), IpcError> {
    if payload.is_empty() {
        return Err(IpcError::Protocol("zero-length frame".to_owned()));
    }
    if payload.len() > MAX_FRAME_BYTES {
        return Err(IpcError::Protocol(format!(
            "frame of {} bytes exceeds limit {MAX_FRAME_BYTES}",
            payload.len()
        )));
    }
    Ok(())
}

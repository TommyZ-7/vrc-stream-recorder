// SPDX-License-Identifier: GPL-3.0-or-later

//! Length-prefixed JSON framing: four big-endian bytes followed by payload.

use crate::{IpcError, MAX_FRAME_BYTES};

/// Encode one payload with the 4-byte big-endian length prefix.
pub fn encode_frame(payload: &[u8]) -> Result<Vec<u8>, IpcError> {
    if payload.is_empty() {
        return Err(IpcError::Protocol("zero-length frame".to_owned()));
    }
    if payload.len() > MAX_FRAME_BYTES {
        return Err(IpcError::Protocol(format!(
            "frame of {} bytes exceeds limit {MAX_FRAME_BYTES}",
            payload.len()
        )));
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

/// Validate a received length header.
pub fn decode_len(header: [u8; 4]) -> Result<usize, IpcError> {
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        return Err(IpcError::Protocol("zero-length frame".to_owned()));
    }
    if len > MAX_FRAME_BYTES {
        return Err(IpcError::Protocol(format!(
            "frame of {len} bytes exceeds limit {MAX_FRAME_BYTES}"
        )));
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_and_oversized_frames() {
        assert!(matches!(encode_frame(&[]), Err(IpcError::Protocol(_))));
        assert!(matches!(
            decode_len([0, 0, 0, 0]),
            Err(IpcError::Protocol(_))
        ));
        let over = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
        assert!(matches!(decode_len(over), Err(IpcError::Protocol(_))));
    }
}

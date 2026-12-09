// SPDX-License-Identifier: GPL-3.0-or-later

//! Asset checksum and temporary-file helpers.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::UpdateError;

pub(crate) const TEMP_PREFIX: &str = ".vrc-update-";
const READ_CHUNK: usize = 64 * 1024;

/// Compute the lowercase hexadecimal SHA-256 of a file.
pub fn checksum_file(path: &Path) -> Result<String, UpdateError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; READ_CHUNK];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(sha256_hex(&hasher.finalize()))
}

/// Copy a reader into a writer in chunks, retrying interrupted reads, and
/// report `(written, total)` progress. `total` may be `0` when unknown.
pub(crate) fn copy_stream<R: Read + ?Sized, W: Write + ?Sized>(
    reader: &mut R,
    writer: &mut W,
    total: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, UpdateError> {
    let mut buffer = [0_u8; READ_CHUNK];
    let mut written = 0_u64;
    progress(0, total);
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                writer.write_all(&buffer[..read])?;
                written += read as u64;
                progress(written, total);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(written)
}

/// Remove stale `.vrc-update-*` files from `dir`.
///
/// Temporary files normally disappear when a download fails or completes, but
/// a killed process can leave one behind. Only regular files with the updater's
/// prefix are removed, and only when older than `max_age`.
pub fn cleanup_stale_temp_files(dir: &Path, max_age: Duration) -> Result<usize, UpdateError> {
    let mut removed = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        if !entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
            continue;
        }
        let modified = entry.metadata()?.modified()?;
        let age = modified.elapsed().unwrap_or(Duration::ZERO);
        if age >= max_age {
            std::fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Encode a SHA-256 digest as lowercase hexadecimal.
pub(crate) fn sha256_hex(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    struct InterruptOnce {
        data: &'static [u8],
        position: usize,
        interrupted: bool,
    }

    impl Read for InterruptOnce {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(io::Error::new(io::ErrorKind::Interrupted, "test interrupt"));
            }
            let remaining = &self.data[self.position..];
            let count = remaining.len().min(buffer.len());
            buffer[..count].copy_from_slice(&remaining[..count]);
            self.position += count;
            Ok(count)
        }
    }

    #[test]
    fn copy_stream_retries_interrupted_reads() {
        let mut reader = InterruptOnce {
            data: b"abcdef",
            position: 0,
            interrupted: false,
        };
        let mut output = Vec::new();
        let mut progress = Vec::new();
        let written = copy_stream(&mut reader, &mut output, 6, &mut |written, total| {
            progress.push((written, total));
        })
        .expect("copy succeeds");

        assert_eq!(written, 6);
        assert_eq!(output, b"abcdef");
        assert_eq!(progress.first(), Some(&(0, 6)));
        assert_eq!(progress.last(), Some(&(6, 6)));
    }

    #[test]
    fn cleanup_removes_only_stale_temp_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let stale = dir.path().join(format!("{TEMP_PREFIX}stale"));
        let unrelated = dir.path().join("keep.bin");
        std::fs::write(&stale, b"partial").expect("write stale temp");
        std::fs::write(&unrelated, b"keep").expect("write unrelated");
        std::thread::sleep(Duration::from_millis(5));

        let removed =
            cleanup_stale_temp_files(dir.path(), Duration::from_millis(1)).expect("cleanup");
        assert_eq!(removed, 1);
        assert!(!stale.exists());
        assert!(unrelated.exists());
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Local};
use log::{Level, LevelFilter, Log, Metadata, Record, SetLoggerError};

/// A single captured log line.
#[derive(Debug, Clone)]
pub struct DiagEntry {
    pub at: DateTime<Local>,
    pub level: Level,
    pub target: String,
    pub message: String,
}

impl fmt::Display for DiagEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {}: {}",
            self.at.format("%Y-%m-%d %H:%M:%S"),
            self.level,
            self.target,
            self.message
        )
    }
}

/// In-memory ring buffer of recent log entries.
///
/// The buffer never writes to disk; it exists so the settings UI can show and
/// copy recent diagnostics.
#[derive(Debug)]
pub struct Diagnostics {
    capacity: usize,
    entries: Mutex<VecDeque<DiagEntry>>,
}

impl Diagnostics {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Mutex::new(VecDeque::with_capacity(capacity)),
        }
    }

    /// Locks the buffer, recovering from a poisoned mutex so that logging never
    /// panics just because another thread panicked while holding the lock.
    fn lock(&self) -> MutexGuard<'_, VecDeque<DiagEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn push(&self, level: Level, target: &str, message: impl Into<String>) {
        if self.capacity == 0 {
            return;
        }
        let entry = DiagEntry {
            at: Local::now(),
            level,
            target: target.to_owned(),
            message: message.into(),
        };
        let mut entries = self.lock();
        if entries.len() == self.capacity {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    /// Returns the buffered entries, oldest first, one per line.
    pub fn snapshot(&self) -> String {
        let entries = self.lock();
        entries
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    pub fn clear(&self) {
        self.lock().clear();
    }
}

/// [`log::Log`] implementation that records info/warn/error into a
/// [`Diagnostics`] buffer. With `debug` enabled, records are also echoed to
/// stderr.
pub struct DiagnosticsLogger {
    diag: Arc<Diagnostics>,
    debug: bool,
}

impl DiagnosticsLogger {
    fn format(record: &Record<'_>) -> String {
        format!("{} {}: {}", record.level(), record.target(), record.args())
    }
}

impl Log for DiagnosticsLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        matches!(metadata.level(), Level::Info | Level::Warn | Level::Error)
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if self.debug {
            eprintln!("{}", Self::format(record));
        }
        self.diag
            .push(record.level(), record.target(), record.args().to_string());
    }

    fn flush(&self) {}
}

/// Installs the global logger, recording info/warn/error into `diag`.
///
/// The global maximum level is always `Info`; `debug` only mirrors records to
/// stderr and does not change which records are captured.
pub fn init_logging(diag: Arc<Diagnostics>, debug: bool) -> Result<(), SetLoggerError> {
    log::set_boxed_logger(Box::new(DiagnosticsLogger { diag, debug }))?;
    log::set_max_level(LevelFilter::Info);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Log;

    #[test]
    fn ring_buffer_drops_oldest() {
        let d = Diagnostics::new(3);
        d.push(log::Level::Info, "t", "one");
        d.push(log::Level::Warn, "t", "two");
        d.push(log::Level::Error, "t", "three");
        d.push(log::Level::Info, "t", "four");
        let text = d.snapshot();
        assert!(!text.contains("one"));
        assert!(text.contains("two"));
        assert!(text.contains("four"));
        assert_eq!(d.len(), 3);
    }

    #[test]
    fn snapshot_has_level_and_target() {
        let d = Diagnostics::new(8);
        d.push(log::Level::Warn, "gst", "dropped frame");
        let text = d.snapshot();
        assert!(text.contains("WARN"));
        assert!(text.contains("gst"));
        assert!(text.contains("dropped frame"));
    }

    #[test]
    fn logger_writes_to_buffer() {
        let d = Arc::new(Diagnostics::new(8));
        let logger = DiagnosticsLogger {
            diag: d.clone(),
            debug: false,
        };
        logger.log(
            &log::Record::builder()
                .args(format_args!("hello {}", 42))
                .level(log::Level::Info)
                .target("test")
                .build(),
        );
        assert!(d.snapshot().contains("hello 42"));
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Audio input discovery, notification sinks, timing, and disk-space contracts.
//!
//! Like the video abstraction, the platform crate only defines the contracts;
//! the OS-specific crates implement [`AudioInput`], while [`SystemClock`] and
//! [`RealDiskSpace`] have small system-backed implementations here that every
//! platform can use. [`Notifier`] and [`OscSink`] remain contracts until the
//! tray and OSC tasks provide their implementations.

use std::any::Any;
use std::path::Path;
use std::time::Instant;

use gstreamer as gst;
use vrc_core::error::StartError;

use crate::PlatformError;

/// Source selector that captures all system audio instead of one application.
///
/// The platform audio implementation interprets this sentinel; the configured
/// application selector is ignored while it is in effect.
pub const SYSTEM_AUDIO_SOURCE: &str = "system";

/// One audio source feeding a recording track.
///
/// The struct lives in `vrc-platform` rather than `vrc-gstpipe` because the
/// platform trait [`AudioInput`] returns it and `vrc-gstpipe` already depends
/// on this crate for [`VideoInputInfo`](crate::VideoInputInfo); the reverse
/// dependency would be a cycle.
pub struct AudioSourceSpec {
    /// Source element, owned by the audio bin once the chain is built.
    pub element: gst::Element,
    /// Gain applied before the mixer.
    pub volume_db: f32,
    /// Disabled sources are replaced by silence but keep their handle.
    pub enabled: bool,
    /// Source label used in diagnostics.
    pub name: &'static str,
    /// Producer handle kept alive for the lifetime of the chain.
    pub handle: Option<Box<dyn Any + Send>>,
}

/// Settings for one audio capture source.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioSourceConfig {
    /// Whether the source should be captured.
    pub enabled: bool,
    /// Configured source selector, such as `auto` or a device name.
    pub source: String,
    /// Gain in decibels applied to the source.
    pub volume_db: f32,
}

/// Result of probing an audio capture source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioProbe {
    /// Whether the configured source can be captured.
    pub available: bool,
    /// Human-readable description of the selected source.
    pub description: String,
}

/// An audio capture device that can be probed and turned into a source spec.
pub trait AudioInput: Send + Sync {
    /// Inspect the configured source and report whether it is usable.
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError>;

    /// Build the source element for a recording pipeline.
    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError>;
}

/// User-facing notification raised by the controller.
#[derive(Debug, Clone, PartialEq)]
pub enum Notification {
    /// A recording could not start; the string is the diagnostic detail.
    StartFailed(String),
    /// The video input disappeared while recording.
    InputLost,
    /// Free space is low; the value is the last measured availability.
    DiskLow {
        /// Available space in GiB at the time of the check.
        available_gb: f64,
    },
    /// Finalizing a recording failed; the string is the diagnostic detail.
    FinalizeFailed(String),
    /// Any other error; the string is the diagnostic detail.
    Other(String),
}

impl Notification {
    /// Locale key for the short, user-facing summary.
    pub fn summary_key(&self) -> &'static str {
        match self {
            Notification::StartFailed(_) => "notify.start_failed",
            Notification::InputLost => "notify.input_lost",
            Notification::DiskLow { .. } => "notify.disk_low",
            Notification::FinalizeFailed(_) => "notify.finalize_failed",
            Notification::Other(_) => "notify.other_error",
        }
    }
}

/// Delivers user-facing notifications.
pub trait Notifier: Send + Sync {
    /// Show `n` to the user.
    fn notify(&self, n: &Notification);
}

/// Sends recording state and chatbox messages to VRChat over OSC.
pub trait OscSink: Send + Sync {
    /// Set VRChat's record toggle to `on`.
    fn set_record(&self, on: bool);

    /// Show `message` in VRChat's chatbox.
    fn chatbox(&self, message: &str);
}

/// Wall-clock-independent time source.
pub trait Clock: Send + Sync {
    /// The current instant.
    fn now(&self) -> Instant;
}

/// Free-space probe used before a recording starts.
pub trait DiskSpace: Send + Sync {
    /// Bytes available on the filesystem holding `path`.
    fn available(&self, path: &Path) -> Result<u64, PlatformError>;
}

/// [`Clock`] backed by [`Instant::now`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// [`DiskSpace`] backed by the filesystem.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealDiskSpace;

impl DiskSpace for RealDiskSpace {
    fn available(&self, path: &Path) -> Result<u64, PlatformError> {
        fs2::available_space(path).map_err(PlatformError::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_summary_keys_are_exact() {
        let cases = [
            (
                Notification::StartFailed(String::new()),
                "notify.start_failed",
            ),
            (Notification::InputLost, "notify.input_lost"),
            (
                Notification::DiskLow { available_gb: 1.5 },
                "notify.disk_low",
            ),
            (
                Notification::FinalizeFailed(String::new()),
                "notify.finalize_failed",
            ),
            (Notification::Other(String::new()), "notify.other_error"),
        ];

        for (notification, key) in cases {
            assert_eq!(notification.summary_key(), key);
        }
    }
}

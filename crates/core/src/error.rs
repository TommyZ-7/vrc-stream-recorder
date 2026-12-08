// SPDX-License-Identifier: GPL-3.0-or-later

//! Errors raised while starting or finalizing a recording.
//!
//! [`StartError`] is platform-agnostic so `vrc-gstpipe` and the
//! platform crates can share one error type without depending on each other.
//! The UI never shows the raw error: [`StartError::message_key`] returns a
//! locale key for a short summary, and [`StartError::detail`] holds the
//! diagnostic text for the log and the settings screen.

/// Why a recording could not start.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum StartError {
    #[error("video input unavailable: {0}")]
    VideoUnavailable(String),
    #[error("video input is HDR, which is not supported")]
    VideoHdrUnsupported,
    #[error("video resolution {width}x{height} is not supported")]
    VideoResolutionUnsupported { width: u32, height: u32 },
    #[error("audio input unavailable: {0}")]
    AudioUnavailable(String),
    #[error("not enough disk space: {available_gb:.1} GB available, {required_gb} GB required")]
    DiskSpaceLow { available_gb: f64, required_gb: u32 },
    #[error("output directory unavailable: {0}")]
    OutputDirUnavailable(String),
    #[error("no usable encoder: {0}")]
    EncoderUnavailable(String),
    #[error("encoder initialization failed: {0}")]
    EncoderInitFailed(String),
    #[error("pipeline error: {0}")]
    PipelineError(String),
    #[error("timed out during {0}")]
    Timeout(&'static str),
    #[error("GStreamer initialization failed: {0}")]
    GstInitFailed(String),
    #[error("{0}")]
    Other(String),
}

impl StartError {
    /// Locale key for the short, user-facing summary.
    pub fn message_key(&self) -> &'static str {
        match self {
            StartError::VideoUnavailable(_) => "error.video_unavailable",
            StartError::VideoHdrUnsupported => "error.video_hdr_unsupported",
            StartError::VideoResolutionUnsupported { .. } => "error.video_resolution",
            StartError::AudioUnavailable(_) => "error.audio_unavailable",
            StartError::DiskSpaceLow { .. } => "error.disk_low",
            StartError::OutputDirUnavailable(_) => "error.output_dir",
            StartError::EncoderUnavailable(_) => "error.encoder_unavailable",
            StartError::EncoderInitFailed(_) => "error.encoder_init",
            StartError::PipelineError(_) => "error.pipeline",
            StartError::Timeout(_) => "error.timeout",
            StartError::GstInitFailed(_) => "error.gst_init",
            StartError::Other(_) => "error.other",
        }
    }

    /// Diagnostic detail, including the inner value for variants that carry
    /// one. This goes to the log and the settings status area, not the tray
    /// tooltip.
    pub fn detail(&self) -> String {
        match self {
            StartError::VideoUnavailable(name) => {
                format!("video input `{name}` is unavailable")
            }
            StartError::VideoHdrUnsupported => {
                "video input uses HDR, which is not supported".to_string()
            }
            StartError::VideoResolutionUnsupported { width, height } => {
                format!("{width}x{height} is not supported")
            }
            StartError::AudioUnavailable(name) => {
                format!("audio input `{name}` is unavailable")
            }
            StartError::DiskSpaceLow {
                available_gb,
                required_gb,
            } => format!("only {available_gb:.1} GB available, {required_gb} GB required"),
            StartError::OutputDirUnavailable(path) => {
                format!("output directory `{path}` is unavailable")
            }
            StartError::EncoderUnavailable(name) => format!("encoder `{name}` is unavailable"),
            StartError::EncoderInitFailed(message) => {
                format!("encoder initialization failed: {message}")
            }
            StartError::PipelineError(message) => format!("pipeline error: {message}"),
            StartError::Timeout(step) => format!("timed out during {step}"),
            StartError::GstInitFailed(message) => {
                format!("GStreamer initialization failed: {message}")
            }
            StartError::Other(message) => message.clone(),
        }
    }
}

/// Why finalizing a recording failed after the pipeline stopped.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FinalizeError {
    #[error("timed out waiting for end of stream")]
    EosTimeout,
    #[error("recording file is empty")]
    FileEmpty,
    #[error("recording file io error: {0}")]
    Io(String),
    #[error("pipeline error while finalizing: {0}")]
    PipelineError(String),
}

impl FinalizeError {
    /// Locale key for the short, user-facing summary.
    pub fn message_key(&self) -> &'static str {
        "error.finalize_failed"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Language;
    use crate::i18n::I18n;

    #[test]
    fn start_error_has_message_key_and_detail() {
        let e = StartError::VideoUnavailable("VRCSender1".into());
        assert_eq!(e.message_key(), "error.video_unavailable");
        assert!(e.detail().contains("VRCSender1"));
    }

    #[test]
    fn every_start_error_maps_to_a_localized_key() {
        let errors = [
            StartError::VideoUnavailable("v".into()),
            StartError::VideoHdrUnsupported,
            StartError::VideoResolutionUnsupported {
                width: 1920,
                height: 1080,
            },
            StartError::AudioUnavailable("a".into()),
            StartError::DiskSpaceLow {
                available_gb: 1.5,
                required_gb: 6,
            },
            StartError::OutputDirUnavailable("/x".into()),
            StartError::EncoderUnavailable("e".into()),
            StartError::EncoderInitFailed("init".into()),
            StartError::PipelineError("p".into()),
            StartError::Timeout("preroll"),
            StartError::GstInitFailed("g".into()),
            StartError::Other("o".into()),
        ];

        let en = I18n::new(Language::En);
        let ja = I18n::new(Language::Ja);
        for error in &errors {
            let key = error.message_key();
            assert_ne!(en.t(key), key, "{key} is missing from en.toml");
            assert_ne!(ja.t(key), key, "{key} is missing from ja.toml");
            assert!(!error.detail().is_empty(), "{error:?} has an empty detail");
        }
    }

    #[test]
    fn message_keys_are_exact() {
        let cases = [
            (
                StartError::VideoUnavailable(String::new()),
                "error.video_unavailable",
            ),
            (
                StartError::VideoHdrUnsupported,
                "error.video_hdr_unsupported",
            ),
            (
                StartError::VideoResolutionUnsupported {
                    width: 0,
                    height: 0,
                },
                "error.video_resolution",
            ),
            (
                StartError::AudioUnavailable(String::new()),
                "error.audio_unavailable",
            ),
            (
                StartError::DiskSpaceLow {
                    available_gb: 0.0,
                    required_gb: 0,
                },
                "error.disk_low",
            ),
            (
                StartError::OutputDirUnavailable(String::new()),
                "error.output_dir",
            ),
            (
                StartError::EncoderUnavailable(String::new()),
                "error.encoder_unavailable",
            ),
            (
                StartError::EncoderInitFailed(String::new()),
                "error.encoder_init",
            ),
            (StartError::PipelineError(String::new()), "error.pipeline"),
            (StartError::Timeout("play"), "error.timeout"),
            (StartError::GstInitFailed(String::new()), "error.gst_init"),
            (StartError::Other(String::new()), "error.other"),
        ];

        for (error, key) in cases {
            assert_eq!(error.message_key(), key);
        }
    }

    #[test]
    fn details_include_the_inner_values() {
        let resolution = StartError::VideoResolutionUnsupported {
            width: 1918,
            height: 1078,
        };
        assert!(resolution.detail().contains("1918x1078"));

        let disk = StartError::DiskSpaceLow {
            available_gb: 2.5,
            required_gb: 6,
        };
        let detail = disk.detail();
        assert!(detail.contains("2.5"));
        assert!(detail.contains('6'));

        assert!(StartError::Timeout("preroll").detail().contains("preroll"));
        assert!(StartError::Other("boom".into()).detail().contains("boom"));
    }

    #[test]
    fn finalize_errors_are_distinct_and_display_their_cause() {
        assert_ne!(FinalizeError::EosTimeout, FinalizeError::FileEmpty);
        assert!(!FinalizeError::EosTimeout.to_string().is_empty());
        assert!(!FinalizeError::FileEmpty.to_string().is_empty());
        assert!(
            FinalizeError::Io("disk full".into())
                .to_string()
                .contains("disk full")
        );
        assert!(
            FinalizeError::PipelineError("no pipeline".into())
                .to_string()
                .contains("no pipeline")
        );
    }

    #[test]
    fn finalize_errors_map_to_a_localized_key() {
        let en = I18n::new(Language::En);
        let ja = I18n::new(Language::Ja);
        for error in [
            FinalizeError::EosTimeout,
            FinalizeError::FileEmpty,
            FinalizeError::Io(String::new()),
            FinalizeError::PipelineError(String::new()),
        ] {
            let key = error.message_key();
            assert_eq!(key, "error.finalize_failed");
            assert_ne!(en.t(key), key, "{key} is missing from en.toml");
            assert_ne!(ja.t(key), key, "{key} is missing from ja.toml");
        }
    }
}

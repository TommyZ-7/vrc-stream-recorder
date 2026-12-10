// SPDX-License-Identifier: GPL-3.0-or-later

//! Synthetic Windows sources used by `--test-source`.
//!
//! These sources build `videotestsrc` and `audiotestsrc` elements so the
//! Windows acceptance path can exercise the real GStreamer pipeline, encoders,
//! muxer, and file output without VRChat, Spout2, or WASAPI. They are compiled
//! only with the `test-source` feature.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::error::StartError;
use vrc_platform::audio::{AudioInput, AudioProbe, AudioSourceConfig, AudioSourceSpec};
use vrc_platform::{VideoInput, VideoInputInfo};

/// Width produced by the synthetic video source.
const TEST_WIDTH: u32 = 1920;

/// Height produced by the synthetic video source.
const TEST_HEIGHT: u32 = 1080;

/// Frame rate produced by the synthetic video source.
const TEST_FPS: i32 = 60;

/// `videotestsrc` pattern used by the synthetic source.
const TEST_PATTERN: &str = "smpte";

/// Synthetic 1080p60 video source for `--test-source`.
pub struct WindowsTestVideoInput {
    last_frame: Arc<Mutex<Option<Instant>>>,
}

impl WindowsTestVideoInput {
    /// Create a test source that has not produced a frame yet.
    pub fn new() -> Self {
        Self {
            last_frame: Arc::new(Mutex::new(None)),
        }
    }
}

impl Default for WindowsTestVideoInput {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoInput for WindowsTestVideoInput {
    fn probe(&self) -> Result<VideoInputInfo, StartError> {
        Ok(VideoInputInfo {
            width: TEST_WIDTH,
            height: TEST_HEIGHT,
            format: "I420".to_owned(),
            node_id: None,
            zero_copy: false,
        })
    }

    fn build_src(&self, _info: &VideoInputInfo) -> Result<gst::Element, StartError> {
        ensure_gst()?;

        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .property_from_str("pattern", TEST_PATTERN)
            .build()
            .map_err(|err| unavailable(format!("failed to create videotestsrc: {err}")))?;

        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .field("width", TEST_WIDTH as i32)
            .field("height", TEST_HEIGHT as i32)
            .field("framerate", gst::Fraction::new(TEST_FPS, 1))
            .build();
        let filter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .map_err(|err| unavailable(format!("failed to create capsfilter: {err}")))?;

        let bin = gst::Bin::new();
        bin.add_many([&src, &filter])
            .map_err(|err| unavailable(format!("failed to build test video source: {err}")))?;
        gst::Element::link_many([&src, &filter])
            .map_err(|err| unavailable(format!("failed to link test video source: {err}")))?;

        attach_frame_probe(&src, &self.last_frame)?;

        let target = filter
            .static_pad("src")
            .ok_or_else(|| unavailable("test video capsfilter has no src pad"))?;
        let ghost = gst::GhostPad::with_target(&target)
            .map_err(|err| unavailable(format!("failed to create test video ghost pad: {err}")))?;
        bin.add_pad(&ghost)
            .map_err(|err| unavailable(format!("failed to export test video source: {err}")))?;

        Ok(bin.upcast())
    }

    fn signal_present(&self) -> Result<bool, StartError> {
        Ok(true)
    }

    fn last_new_frame(&self) -> Option<Instant> {
        *self
            .last_frame
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Synthetic audio source for `--test-source`.
#[derive(Debug, Clone, Copy)]
pub struct WindowsTestAudioInput {
    label: &'static str,
}

impl WindowsTestAudioInput {
    /// Create a test source with a diagnostic label.
    pub fn new(label: &'static str) -> Self {
        Self { label }
    }
}

impl Default for WindowsTestAudioInput {
    fn default() -> Self {
        Self::new("test")
    }
}

impl AudioInput for WindowsTestAudioInput {
    fn probe(&self, _cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        Ok(AudioProbe {
            available: true,
            description: format!("{} test source", self.label),
        })
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        ensure_gst()?;

        let element = gst::ElementFactory::make("audiotestsrc")
            .property("is-live", true)
            .property_from_str("wave", "sine")
            .build()
            .map_err(|err| unavailable(format!("failed to create audiotestsrc: {err}")))?;

        Ok(AudioSourceSpec {
            element,
            volume_db: cfg.volume_db,
            enabled: cfg.enabled,
            name: self.label,
            handle: None,
        })
    }
}

/// Record the arrival time of every buffer produced by `src`.
fn attach_frame_probe(
    src: &gst::Element,
    last_frame: &Arc<Mutex<Option<Instant>>>,
) -> Result<(), StartError> {
    let pad = src
        .static_pad("src")
        .ok_or_else(|| unavailable("test source has no src pad"))?;
    let last_frame = Arc::clone(last_frame);

    pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        *last_frame
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
        gst::PadProbeReturn::Ok
    });

    Ok(())
}

fn ensure_gst() -> Result<(), StartError> {
    gst::init().map_err(|err| StartError::GstInitFailed(err.to_string()))
}

fn unavailable(detail: impl std::fmt::Display) -> StartError {
    StartError::Other(detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_probe_describes_the_pattern_source() {
        let input = WindowsTestVideoInput::new();
        let info = input.probe().unwrap();

        assert_eq!(info.width, TEST_WIDTH);
        assert_eq!(info.height, TEST_HEIGHT);
        assert_eq!(info.format, "I420");
        assert!(!info.zero_copy);
        assert_eq!(input.last_new_frame(), None);
    }

    #[test]
    fn audio_probe_is_always_available() {
        let input = WindowsTestAudioInput::new("vrchat");
        let cfg = AudioSourceConfig {
            enabled: true,
            source: "auto".into(),
            volume_db: 0.0,
            system_audio: false,
        };
        let probe = input.probe(&cfg).unwrap();

        assert!(probe.available);
        assert!(probe.description.contains("test source"));
    }

    #[test]
    fn video_build_src_creates_a_live_test_bin() {
        gst::init().unwrap();
        if gst::ElementFactory::find("videotestsrc").is_none() {
            eprintln!("skipping: videotestsrc is not installed");
            return;
        }

        let input = WindowsTestVideoInput::new();
        let info = input.probe().unwrap();
        let src = input.build_src(&info).unwrap();
        let bin = src
            .clone()
            .downcast::<gst::Bin>()
            .expect("test video source is a bin");

        assert!(src.static_pad("src").is_some());
        let test_src = bin
            .iterate_elements()
            .find(|element| {
                element
                    .factory()
                    .is_some_and(|factory| factory.name() == "videotestsrc")
            })
            .expect("test bin contains videotestsrc");
        assert!(test_src.property::<bool>("is-live"));
    }

    #[test]
    fn audio_build_src_preserves_volume_and_label() {
        gst::init().unwrap();
        if gst::ElementFactory::find("audiotestsrc").is_none() {
            eprintln!("skipping: audiotestsrc is not installed");
            return;
        }

        let input = WindowsTestAudioInput::new("mic");
        let cfg = AudioSourceConfig {
            enabled: false,
            source: "auto".into(),
            volume_db: -6.0,
            system_audio: false,
        };
        let spec = input.build_src(&cfg).unwrap();

        assert_eq!(spec.name, "mic");
        assert_eq!(spec.volume_db, -6.0);
        assert!(!spec.enabled);
        assert!(spec.handle.is_none());
    }
}

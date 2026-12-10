// SPDX-License-Identifier: GPL-3.0-or-later

//! In-memory fakes for controller and application tests.
//!
//! These fakes keep their observable state behind `Arc<Mutex<_>>` handles so a
//! test can move a `Box<dyn Trait>` into the controller and still inspect what
//! the controller did afterwards.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::error::StartError;
use vrc_platform::audio::{
    AudioInput, AudioProbe, AudioSourceConfig, AudioSourceSpec, Clock, DiskSpace, Notification,
    Notifier, OscSink,
};
use vrc_platform::{AppPaths, PlatformError, VideoInput, VideoInputInfo};

/// Bytes in one GiB, used both by [`FakeDisk`] and by disk-threshold tests.
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Video input controlled by the test.
#[derive(Clone)]
pub struct FakeVideoInput {
    missing: Arc<AtomicBool>,
    last_frame: Arc<Mutex<Option<Instant>>>,
    resolution: Arc<Mutex<(u32, u32)>>,
    frame_count: Arc<Mutex<Option<Arc<AtomicU64>>>>,
    caps_filter: Arc<Mutex<Option<gst::Element>>>,
}

impl Default for FakeVideoInput {
    fn default() -> Self {
        Self {
            missing: Arc::new(AtomicBool::new(false)),
            last_frame: Arc::new(Mutex::new(None)),
            resolution: Arc::new(Mutex::new((1920, 1080))),
            frame_count: Arc::new(Mutex::new(None)),
            caps_filter: Arc::new(Mutex::new(None)),
        }
    }
}

impl FakeVideoInput {
    /// Create an available 1920x1080 I420 source.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark the source as unavailable (or available again).
    pub fn set_missing(&self, missing: bool) {
        self.missing.store(missing, Ordering::SeqCst);
    }

    /// Pretend a new frame arrived at `at`.
    pub fn set_last_frame(&self, at: Instant) {
        *self.last_frame.lock().unwrap() = Some(at);
    }

    /// Change the resolution reported by [`VideoInput::probe`] and the caps of
    /// the most recently built source, so a running pipeline renegotiates.
    pub fn change_resolution(&self, width: u32, height: u32) {
        *self.resolution.lock().unwrap() = (width, height);
        if let Some(filter) = self.caps_filter.lock().unwrap().clone() {
            filter.set_property("caps", source_caps(width, height));
        }
    }

    /// Frames delivered by the most recently built source.
    ///
    /// [`VideoInput::build_src`] replaces the counter, so after a restart this
    /// only counts frames from the new source.
    pub fn frame_count(&self) -> u64 {
        self.frame_count
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |counter| counter.load(Ordering::SeqCst))
    }
}

impl VideoInput for FakeVideoInput {
    fn probe(&self) -> Result<VideoInputInfo, StartError> {
        if self.missing.load(Ordering::SeqCst) {
            return Err(StartError::VideoUnavailable(
                "fake video input is missing".into(),
            ));
        }

        let (width, height) = *self.resolution.lock().unwrap();
        Ok(VideoInputInfo {
            width,
            height,
            format: "I420".into(),
            node_id: None,
            zero_copy: false,
        })
    }

    fn build_src(&self, _info: &VideoInputInfo) -> Result<gst::Element, StartError> {
        let (width, height) = *self.resolution.lock().unwrap();

        let bin = gst::Bin::new();
        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .build()
            .map_err(fake_source_error)?;
        let caps_filter = gst::ElementFactory::make("capsfilter")
            .property("caps", source_caps(width, height))
            .build()
            .map_err(fake_source_error)?;
        bin.add_many([&src, &caps_filter])
            .map_err(fake_source_error)?;
        gst::Element::link_many([&src, &caps_filter]).map_err(fake_source_error)?;

        let target = caps_filter.static_pad("src").ok_or_else(|| {
            StartError::VideoUnavailable("fake video capsfilter has no `src` pad".into())
        })?;
        let ghost = gst::GhostPad::builder_with_target(&target)
            .map_err(fake_source_error)?
            .name("src")
            .build();
        bin.add_pad(&ghost).map_err(fake_source_error)?;

        let counter = Arc::new(AtomicU64::new(0));
        *self.frame_count.lock().unwrap() = Some(Arc::clone(&counter));
        let last_frame = Arc::clone(&self.last_frame);
        ghost.add_probe(gst::PadProbeType::BUFFER, move |_pad, _info| {
            *last_frame.lock().unwrap() = Some(Instant::now());
            counter.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        });

        *self.caps_filter.lock().unwrap() = Some(caps_filter);

        Ok(bin.upcast())
    }

    fn signal_present(&self) -> Result<bool, StartError> {
        Ok(!self.missing.load(Ordering::SeqCst))
    }

    fn last_new_frame(&self) -> Option<Instant> {
        *self.last_frame.lock().unwrap()
    }
}

/// Caps of the fake live test source.
fn source_caps(width: u32, height: u32) -> gst::Caps {
    gst::Caps::builder("video/x-raw")
        .field("format", "I420")
        .field("width", width as i32)
        .field("height", height as i32)
        .field("framerate", gst::Fraction::new(30, 1))
        .build()
}

fn fake_source_error(detail: impl std::fmt::Display) -> StartError {
    StartError::VideoUnavailable(format!("failed to build the fake video source: {detail}"))
}

/// Audio input controlled by the test.
#[derive(Debug, Clone)]
pub struct FakeAudioInput {
    label: &'static str,
    available: Arc<AtomicBool>,
    last_source: Arc<Mutex<Option<String>>>,
    last_system_audio: Arc<Mutex<Option<bool>>>,
}

impl FakeAudioInput {
    /// Create an available source labelled `label`.
    pub fn new(label: &'static str) -> Self {
        Self {
            label,
            available: Arc::new(AtomicBool::new(true)),
            last_source: Arc::new(Mutex::new(None)),
            last_system_audio: Arc::new(Mutex::new(None)),
        }
    }

    /// Mark the source as unavailable (or available again).
    pub fn set_available(&self, available: bool) {
        self.available.store(available, Ordering::SeqCst);
    }

    /// Source selector the controller last passed to `probe` or `build_src`.
    pub fn last_source(&self) -> Option<String> {
        self.last_source.lock().unwrap().clone()
    }

    /// System-audio flag the controller last passed to `probe` or `build_src`.
    pub fn last_system_audio(&self) -> Option<bool> {
        *self.last_system_audio.lock().unwrap()
    }

    fn record(&self, cfg: &AudioSourceConfig) {
        *self.last_source.lock().unwrap() = Some(cfg.source.clone());
        *self.last_system_audio.lock().unwrap() = Some(cfg.system_audio);
    }
}

impl AudioInput for FakeAudioInput {
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        self.record(cfg);
        if !self.available.load(Ordering::SeqCst) {
            return Err(StartError::AudioUnavailable(format!(
                "fake {} input is unavailable",
                self.label
            )));
        }

        Ok(AudioProbe {
            available: true,
            description: format!("fake {} input", self.label),
        })
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        self.record(cfg);
        let element = gst::ElementFactory::make("audiotestsrc")
            .property("is-live", true)
            .build()
            .map_err(|err| {
                StartError::AudioUnavailable(format!(
                    "failed to create the fake {} audiotestsrc: {err}",
                    self.label
                ))
            })?;

        Ok(AudioSourceSpec {
            element,
            volume_db: cfg.volume_db,
            enabled: cfg.enabled,
            name: self.label,
            handle: None,
        })
    }
}

/// [`AppPaths`] rooted at a temporary directory.
#[derive(Debug, Clone)]
pub struct FakePaths {
    root: PathBuf,
}

impl FakePaths {
    /// Root every application directory under `root`.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl AppPaths for FakePaths {
    fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }

    fn runtime_dir(&self) -> PathBuf {
        self.root.join("runtime")
    }

    fn default_videos_dir(&self) -> PathBuf {
        self.root.join("Videos/VRChat")
    }

    fn open_folder(&self, _path: &Path) -> Result<(), PlatformError> {
        Ok(())
    }
}

/// [`Notifier`] that records every notification.
#[derive(Debug, Clone, Default)]
pub struct FakeNotifier {
    notifications: Arc<Mutex<Vec<Notification>>>,
}

impl FakeNotifier {
    /// Notifications recorded so far, in order.
    pub fn notifications(&self) -> Vec<Notification> {
        self.notifications.lock().unwrap().clone()
    }
}

impl Notifier for FakeNotifier {
    fn notify(&self, n: &Notification) {
        self.notifications.lock().unwrap().push(n.clone());
    }
}

/// [`OscSink`] that records record-toggle calls.
#[derive(Debug, Clone, Default)]
pub struct FakeOsc {
    record_calls: Arc<Mutex<Vec<bool>>>,
}

impl FakeOsc {
    /// Record-toggle values passed to [`OscSink::set_record`], in order.
    pub fn record_calls(&self) -> Vec<bool> {
        self.record_calls.lock().unwrap().clone()
    }
}

impl OscSink for FakeOsc {
    fn set_record(&self, on: bool) {
        self.record_calls.lock().unwrap().push(on);
    }
}

/// [`Clock`] whose instant tests can move forward.
#[derive(Debug, Clone)]
pub struct FakeClock {
    now: Arc<Mutex<Instant>>,
}

impl FakeClock {
    /// Create a clock frozen at `now`.
    pub fn new(now: Instant) -> Self {
        Self {
            now: Arc::new(Mutex::new(now)),
        }
    }

    /// The current instant.
    pub fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }

    /// Move the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        *self.now.lock().unwrap() += by;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        FakeClock::now(self)
    }
}

/// [`DiskSpace`] with a settable number of GiB available.
#[derive(Debug, Clone)]
pub struct FakeDisk {
    available_bytes: Arc<AtomicU64>,
    failing: Arc<AtomicBool>,
}

impl FakeDisk {
    /// Create a disk reporting `gb` GiB of free space.
    pub fn with_gb(gb: f64) -> Self {
        Self {
            available_bytes: Arc::new(AtomicU64::new(gb_to_bytes(gb))),
            failing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Create a disk whose free-space probes always fail.
    pub fn with_failure() -> Self {
        let disk = Self::with_gb(10.0);
        disk.set_failure(true);
        disk
    }

    /// Change the reported free space to `gb` GiB.
    pub fn set_gb(&self, gb: f64) {
        self.available_bytes
            .store(gb_to_bytes(gb), Ordering::SeqCst);
    }

    /// Make [`DiskSpace::available`] fail (or succeed again).
    pub fn set_failure(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }
}

impl DiskSpace for FakeDisk {
    fn available(&self, _path: &Path) -> Result<u64, PlatformError> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(PlatformError::Io(std::io::Error::other(
                "fake disk probe failure",
            )));
        }

        Ok(self.available_bytes.load(Ordering::SeqCst))
    }
}

fn gb_to_bytes(gb: f64) -> u64 {
    (gb * GIB) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_present_reflects_the_missing_flag() {
        let input = FakeVideoInput::new();

        assert_eq!(input.signal_present(), Ok(true));

        input.set_missing(true);

        assert_eq!(input.signal_present(), Ok(false));
    }
}

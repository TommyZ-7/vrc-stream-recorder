// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(target_os = "linux")]

//! End-to-end Linux recording test.
//!
//! This test uses the real GStreamer engine with x264/AAC and fake platform
//! sources. It does not open a tray or settings window, bind D-Bus, or require
//! VRChat, PipeWire, Spout2PW, or a display. Run it single-threaded because the
//! live GStreamer pipelines are heavy:
//!
//! ```text
//! cargo test -p vrc-app --test end_to_end_linux -- --test-threads=1
//! ```

use std::path::PathBuf;
use std::time::Duration;

use vrc_app::commands::{Command, StartOrigin, StopOrigin};
use vrc_app::controller::{Controller, ControllerDeps, SideEffect};
use vrc_core::config::{ColorRange, Config, EncoderId, Fps, ResolutionCap, TrackLayout};
use vrc_core::state::State;
use vrc_gstpipe::engine::GstEngine;
use vrc_platform::AppPaths;
use vrc_platform::audio::{Notifier, OscSink, SystemClock};
use vrc_test_support::fake::{
    FakeAudioInput, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};
use vrc_test_support::ffprobe_json;

/// Controller plus the sinks the app shell would normally drive from its
/// side effects.
struct RealHarness {
    controller: Controller,
    osc: FakeOsc,
    notifier: FakeNotifier,
    output_dir: PathBuf,
    _temp: tempfile::TempDir,
}

impl RealHarness {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("failed to create the test tempdir");
        let root = temp.path().to_path_buf();
        let paths = FakePaths::new(root);
        let output_dir = paths.default_videos_dir();
        let osc = FakeOsc::default();
        let notifier = FakeNotifier::default();

        let mut config = Config::default();
        config.output.filename_template = "e2e".into();
        config.output.encoder = EncoderId::X264;
        config.output.fps = Fps::Fps30;
        config.output.resolution_cap = ResolutionCap::P720;
        config.output.color_range = ColorRange::Limited;
        config.audio.vrchat_enabled = true;
        config.audio.mic_enabled = true;
        config.audio.track_layout = TrackLayout::One;
        config.system.disk_threshold_gb = 1;
        config.osc.chatbox = false;
        config.osc.enabled = false;

        let deps = ControllerDeps {
            config,
            paths: Box::new(paths),
            video: Box::new(FakeVideoInput::new()),
            vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
            mic_audio: Box::new(FakeAudioInput::new("mic")),
            engine: Box::new(GstEngine::new().expect("failed to create the GStreamer engine")),
            notifier: Box::new(notifier.clone()),
            osc: Box::new(osc.clone()),
            clock: Box::new(SystemClock),
            disk: Box::new(FakeDisk::with_gb(10.0)),
            update: None,
        };

        Self {
            controller: Controller::new(deps),
            osc,
            notifier,
            output_dir,
            _temp: temp,
        }
    }

    /// Drive the controller and apply its side effects like the app shell does.
    fn handle(&mut self, command: Command) -> Vec<SideEffect> {
        let effects = self.controller.handle(command);
        for effect in &effects {
            match effect {
                SideEffect::OscRecord(on) => self.osc.set_record(*on),
                SideEffect::Chatbox(message) => self.osc.chatbox(message),
                SideEffect::Notify(notification) => self.notifier.notify(notification),
                _ => {}
            }
        }
        effects
    }

    fn output_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&self.output_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().is_some_and(|ext| ext == "mp4"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    }
}

#[test]
fn test_source_records_six_seconds_and_reports_state() {
    let mut h = RealHarness::new();

    let effects = h.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(
        effects.contains(&SideEffect::OscRecord(true)),
        "start must write OSC record=true: {effects:?}"
    );
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(
        matches!(h.controller.snapshot().state, State::Recording(_)),
        "start left the controller in {:?}",
        h.controller.snapshot().state
    );

    // Record for six seconds so the duration assertion below has more than one
    // five-second fragment to finalize.
    std::thread::sleep(Duration::from_secs(6));

    let effects = h.handle(Command::Tick);
    assert!(
        matches!(h.controller.snapshot().state, State::Recording(_)),
        "the tick stopped the recording unexpectedly: {effects:?} notifications: {:#?}",
        h.notifier.notifications()
    );

    let effects = h.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert!(
        effects.contains(&SideEffect::OscRecord(false)),
        "stop must write OSC record=false: {effects:?}"
    );
    assert_eq!(h.osc.record_calls(), vec![true, false]);
    assert!(
        matches!(h.controller.snapshot().state, State::Idle),
        "stop left the controller in {:?} notifications: {:#?}",
        h.controller.snapshot().state,
        h.notifier.notifications()
    );

    let files = h.output_files();
    assert_eq!(files.len(), 1, "expected one finalized file: {files:?}");
    let json = ffprobe_json(&files[0]);

    let streams = json["streams"]
        .as_array()
        .unwrap_or_else(|| panic!("ffprobe output has no streams: {json}"));

    let video: Vec<_> = streams
        .iter()
        .filter(|stream| stream["codec_type"] == "video")
        .collect();
    assert_eq!(video.len(), 1, "expected one video stream: {json}");
    assert_eq!(video[0]["codec_name"], "h264");
    assert_eq!(video[0]["profile"], "High");
    assert_eq!(video[0]["width"], 1280);
    assert_eq!(video[0]["height"], 720);
    assert_eq!(video[0]["r_frame_rate"], "30/1");

    let audio: Vec<_> = streams
        .iter()
        .filter(|stream| stream["codec_type"] == "audio")
        .collect();
    assert_eq!(audio.len(), 1, "expected one AAC track: {json}");
    assert_eq!(audio[0]["codec_name"], "aac");
    assert_eq!(audio[0]["sample_rate"], "48000");
    assert_eq!(audio[0]["channels"], 2);

    let duration = json["format"]["duration"]
        .as_str()
        .and_then(|duration| duration.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("ffprobe did not report a duration: {json}"));
    assert!(
        duration >= 5.5,
        "the finalized recording is too short: {duration}s"
    );
    assert!(
        duration <= 8.0,
        "the finalized recording is unexpectedly long: {duration}s"
    );

    let status = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&files[0])
        .args(["-f", "null", "-"])
        .status()
        .expect("failed to run ffmpeg to decode the finalized file");
    assert!(
        status.success(),
        "the finalized file is not decodable: {}",
        files[0].display()
    );
}

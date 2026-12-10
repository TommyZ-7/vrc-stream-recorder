// SPDX-License-Identifier: GPL-3.0-or-later

//! Resolution-change split tests against the real GStreamer engine.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use vrc_app::commands::{Command, StartOrigin, StopOrigin};
use vrc_app::controller::{Controller, ControllerDeps, SideEffect};
use vrc_core::config::{Config, EncoderId};
use vrc_core::state::{AppSnapshot, State};
use vrc_gstpipe::engine::GstEngine;
use vrc_platform::AppPaths;
use vrc_platform::audio::{Notifier, OscSink};
use vrc_test_support::fake::{
    FakeAudioInput, FakeClock, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};
use vrc_test_support::ffprobe_json;

/// Controller plus the sinks the app shell would normally drive from its
/// side effects. The tests assert on the sinks, not on the effect list.
struct HarnessController {
    inner: Controller,
    osc: FakeOsc,
    notifier: FakeNotifier,
}

impl HarnessController {
    fn handle(&mut self, cmd: Command) -> Vec<SideEffect> {
        let effects = self.inner.handle(cmd);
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

    fn snapshot(&self) -> AppSnapshot {
        self.inner.snapshot()
    }
}

struct RealHarness {
    controller: HarnessController,
    video: FakeVideoInput,
    vrchat_audio: FakeAudioInput,
    disk: FakeDisk,
    osc: FakeOsc,
    output_dir: PathBuf,
    _temp: tempfile::TempDir,
}

impl RealHarness {
    fn new() -> Self {
        Self::with_config(Config::default())
    }

    fn with_config(mut config: Config) -> Self {
        vrc_gstpipe::init().unwrap();

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let video = FakeVideoInput::new();
        let vrchat_audio = FakeAudioInput::new("vrchat");
        let osc = FakeOsc::default();
        let notifier = FakeNotifier::default();
        let disk = FakeDisk::with_gb(10.0);
        let paths = FakePaths::new(root);
        let output_dir = paths.default_videos_dir();

        config.output.filename_template = "split".into();
        config.output.encoder = EncoderId::X264;
        config.system.disk_threshold_gb = 1;
        config.osc.chatbox = false;

        let deps = ControllerDeps {
            config,
            paths: Box::new(paths),
            video: Box::new(video.clone()),
            vrchat_audio: Box::new(vrchat_audio.clone()),
            mic_audio: Box::new(FakeAudioInput::new("mic")),
            engine: Box::new(GstEngine::new().unwrap()),
            notifier: Box::new(notifier.clone()),
            osc: Box::new(osc.clone()),
            clock: Box::new(FakeClock::new(Instant::now())),
            disk: Box::new(disk.clone()),
            update: None,
        };

        let controller = HarnessController {
            inner: Controller::new(deps),
            osc: osc.clone(),
            notifier,
        };

        Self {
            controller,
            video,
            vrchat_audio,
            disk,
            osc,
            output_dir,
            _temp: temp,
        }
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

    fn wait_for_source_frame(&self) {
        self.wait_for_frame_count(1);
    }

    /// Wait for the current source to deliver at least `target` frames without
    /// polling the controller, so the chain can observe a caps change while the
    /// engine is still un-polled.
    fn wait_for_frame_count(&self, target: u64) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let count = self.video.frame_count();
            if count >= target {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {target} source frames; got {count}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_for_frame(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if self.video.frame_count() > 0 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for a video frame; state {:?}",
                self.controller.snapshot().state
            );
            self.controller.handle(Command::Tick);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_for_files(&mut self, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if self.output_files().len() >= count {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {count} files; state {:?}, files {:?}",
                self.controller.snapshot().state,
                self.output_files(),
            );
            self.controller.handle(Command::Tick);
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn assert_playable(path: &Path) -> serde_json::Value {
    let json = ffprobe_json(path);
    let duration = json["format"]["duration"]
        .as_str()
        .and_then(|duration| duration.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("ffprobe reported no duration for {}", path.display()));
    assert!(
        duration > 0.0,
        "the finalized split file has zero duration: {}",
        path.display()
    );

    let streams = json["streams"]
        .as_array()
        .unwrap_or_else(|| panic!("ffprobe output has no streams: {json}"));
    let video = streams
        .iter()
        .find(|stream| stream["codec_type"] == "video")
        .unwrap_or_else(|| panic!("no video stream in {}: {json}", path.display()));
    assert_eq!(video["codec_name"], "h264", "{}", path.display());
    assert!(
        video["width"].as_u64().unwrap_or_default() > 0
            && video["height"].as_u64().unwrap_or_default() > 0,
        "invalid video dimensions in {}: {json}",
        path.display()
    );

    let audio = streams
        .iter()
        .find(|stream| stream["codec_type"] == "audio")
        .unwrap_or_else(|| panic!("no audio stream in {}: {json}", path.display()));
    assert_eq!(audio["codec_name"], "aac", "{}", path.display());

    assert!(
        ffprobe_packet_count(path, "v:0") > 0,
        "no video packets in {}",
        path.display()
    );
    assert!(
        ffprobe_packet_count(path, "a:0") > 0,
        "no audio packets in {}",
        path.display()
    );

    let status = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-f", "null", "-"])
        .status()
        .unwrap_or_else(|err| panic!("failed to run ffmpeg on {}: {err}", path.display()));
    assert!(
        status.success(),
        "the finalized split file is not decodable: {}",
        path.display()
    );

    json
}

fn ffprobe_packet_count(path: &Path, selector: &str) -> u64 {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            selector,
            "-count_packets",
            "-show_entries",
            "stream=nb_read_packets",
            "-of",
            "default=nokey=1:noprint_wrappers=1",
        ])
        .arg(path)
        .output()
        .unwrap_or_else(|err| panic!("failed to run ffprobe on {}: {err}", path.display()));
    assert!(
        output.status.success(),
        "ffprobe packet count failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
}

#[test]
fn resolution_change_splits_files_and_keeps_recording_state() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.wait_for_frame();
    h.controller.handle(Command::Tick); // seed the engine's initial resolution
    assert_eq!(h.output_files().len(), 1);

    h.video.change_resolution(1280, 720);
    h.wait_for_files(2);
    h.wait_for_frame();

    let snapshot = h.controller.snapshot();
    let State::Recording(session) = &snapshot.state else {
        panic!("expected Recording, got {:?}", snapshot.state);
    };
    assert_eq!(session.split_index, 1);
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(h.osc.chatbox_calls().is_empty());

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    let files = h.output_files();
    assert_eq!(files.len(), 2);
    let first = assert_playable(&files[0]);
    let second = assert_playable(&files[1]);
    assert_eq!(first["streams"][0]["width"], 1920);
    assert_eq!(second["streams"][0]["width"], 1280);
}

#[test]
fn split_with_low_disk_finalizes_the_old_file_and_does_not_start_one() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.wait_for_frame();
    h.controller.handle(Command::Tick);
    assert_eq!(h.output_files().len(), 1);

    // The threshold is 1 GiB, so a split requires 2 GiB like a normal start.
    h.disk.set_gb(1.5);
    h.video.change_resolution(1280, 720);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        h.controller.handle(Command::Tick);
        if matches!(h.controller.snapshot().state, State::Error(_)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the split disk failure; state {:?}",
            h.controller.snapshot().state
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let snapshot = h.controller.snapshot();
    let State::Error(error) = &snapshot.state else {
        panic!("expected a disk start error, got {:?}", snapshot.state);
    };
    assert_eq!(error.kind, vrc_core::state::ErrorKind::Start);
    assert_eq!(error.message_key, "error.disk_low");

    let files = h.output_files();
    assert_eq!(files.len(), 1, "the split must not open a new file");
    assert_playable(&files[0]);
}

#[test]
fn split_preserves_system_audio_mode_and_source() {
    let mut config = Config::default();
    config.audio.vrchat_system_audio = true;
    config.audio.vrchat_source = "custom-app".into();
    let mut h = RealHarness::with_config(config);

    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert_eq!(h.vrchat_audio.last_system_audio(), Some(true));
    assert_eq!(h.vrchat_audio.last_source().as_deref(), Some("custom-app"));
    h.wait_for_frame();
    h.controller.handle(Command::Tick);

    h.video.change_resolution(1280, 720);
    h.wait_for_files(2);
    h.wait_for_frame();

    assert_eq!(
        h.vrchat_audio.last_system_audio(),
        Some(true),
        "the split source must keep system-wide capture"
    );
    assert_eq!(
        h.vrchat_audio.last_source().as_deref(),
        Some("custom-app"),
        "the split source must keep the configured app selector"
    );
    let State::Recording(session) = h.controller.snapshot().state else {
        panic!("expected Recording");
    };
    assert_eq!(session.split_index, 1);
    assert!(session.plan.audio.vrchat_system_audio);
    assert_eq!(session.plan.audio.vrchat_source, "custom-app");

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
}

#[test]
fn blocked_change_before_first_tick_is_reported() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.wait_for_source_frame(); // deliberately do not Tick/seed yet
    let before = h.video.frame_count();

    h.video.change_resolution(1280, 720);
    h.wait_for_frame_count(before + 1); // chain observes B and blocks
    let before = h.video.frame_count();
    h.video.change_resolution(1920, 1080); // A -> B -> A before any poll
    h.wait_for_frame_count(before + 1);
    h.wait_for_files(2);
    h.wait_for_frame();

    let snapshot = h.controller.snapshot();
    let State::Recording(session) = &snapshot.state else {
        panic!("expected Recording, got {:?}", snapshot.state);
    };
    assert_eq!(session.split_index, 1);
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(h.osc.chatbox_calls().is_empty());

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    let files = h.output_files();
    assert_eq!(files.len(), 2);
    let first = assert_playable(&files[0]);
    let second = assert_playable(&files[1]);
    assert_eq!(first["streams"][0]["width"], 1920);
    assert_eq!(second["streams"][0]["width"], 1920);
}

#[test]
fn clustered_changes_use_the_latest_resolution() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.wait_for_source_frame(); // no Tick before the clustered changes
    let before = h.video.frame_count();

    h.video.change_resolution(1280, 720);
    h.wait_for_frame_count(before + 1);
    let before = h.video.frame_count();
    h.video.change_resolution(960, 540);
    h.wait_for_frame_count(before + 1);
    h.wait_for_files(2);
    h.wait_for_frame();

    let snapshot = h.controller.snapshot();
    let State::Recording(session) = &snapshot.state else {
        panic!("expected Recording, got {:?}", snapshot.state);
    };
    assert_eq!(session.split_index, 1);
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(h.osc.chatbox_calls().is_empty());

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    let files = h.output_files();
    assert_eq!(files.len(), 2);
    let first = assert_playable(&files[0]);
    let second = assert_playable(&files[1]);
    assert_eq!(first["streams"][0]["width"], 1920);
    assert_eq!(second["streams"][0]["width"], 960);
}

#[test]
fn two_resolution_changes_produce_three_playable_files() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.wait_for_frame();
    h.controller.handle(Command::Tick);

    h.video.change_resolution(1280, 720);
    h.wait_for_files(2);
    h.wait_for_frame();
    h.controller.handle(Command::Tick);

    h.video.change_resolution(960, 540);
    h.wait_for_files(3);
    h.wait_for_frame();

    let snapshot = h.controller.snapshot();
    let State::Recording(session) = &snapshot.state else {
        panic!("expected Recording, got {:?}", snapshot.state);
    };
    assert_eq!(session.split_index, 2);
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(h.osc.chatbox_calls().is_empty());

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    let files = h.output_files();
    assert_eq!(files.len(), 3);
    for path in &files {
        assert_playable(path);
    }
}

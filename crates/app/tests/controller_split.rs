// SPDX-License-Identifier: GPL-3.0-or-later

//! Resolution-change split tests against the real GStreamer engine.

use std::path::PathBuf;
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
    osc: FakeOsc,
    output_dir: PathBuf,
    _temp: tempfile::TempDir,
}

impl RealHarness {
    fn new() -> Self {
        vrc_gstpipe::init().unwrap();

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let video = FakeVideoInput::new();
        let osc = FakeOsc::default();
        let notifier = FakeNotifier::default();
        let disk = FakeDisk::with_gb(10.0);
        let paths = FakePaths::new(root);
        let output_dir = paths.default_videos_dir();

        let mut config = Config::default();
        config.output.filename_template = "split".into();
        config.output.encoder = EncoderId::X264;
        config.system.disk_threshold_gb = 1;
        config.osc.chatbox = false;

        let deps = ControllerDeps {
            config,
            paths: Box::new(paths),
            video: Box::new(video.clone()),
            vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
            mic_audio: Box::new(FakeAudioInput::new("mic")),
            engine: Box::new(GstEngine::new().unwrap()),
            notifier: Box::new(notifier.clone()),
            osc: Box::new(osc.clone()),
            clock: Box::new(FakeClock::new(Instant::now())),
            disk: Box::new(disk),
        };

        let controller = HarnessController {
            inner: Controller::new(deps),
            osc: osc.clone(),
            notifier,
        };

        Self {
            controller,
            video,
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
    assert!(ffprobe_json(&files[0])["streams"][0]["codec_name"] == "h264");
    assert!(ffprobe_json(&files[1])["streams"][0]["codec_name"] == "h264");
    assert_eq!(ffprobe_json(&files[0])["streams"][0]["width"], 1920);
    assert_eq!(ffprobe_json(&files[1])["streams"][0]["width"], 1280);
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
    assert_eq!(ffprobe_json(&files[0])["streams"][0]["width"], 1920);
    assert_eq!(ffprobe_json(&files[1])["streams"][0]["width"], 1920);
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
    assert_eq!(ffprobe_json(&files[0])["streams"][0]["width"], 1920);
    assert_eq!(ffprobe_json(&files[1])["streams"][0]["width"], 960);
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
        assert_eq!(ffprobe_json(path)["streams"][0]["codec_name"], "h264");
    }
}

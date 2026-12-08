// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use vrc_app::commands::{Command, StartOrigin, StopOrigin};
use vrc_app::controller::{Controller, ControllerDeps, SideEffect};
use vrc_core::config::{Config, EncoderId, Language};
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::state::{ErrorKind, RecordingSession, ResolvedPath, State, StopReason};
use vrc_gstpipe::engine::{EngineEvent, FinalizeResult, RecordingEngine, StartRequest};
use vrc_platform::AppPaths;
use vrc_test_support::fake::{
    FakeAudioInput, FakeClock, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};

#[derive(Debug, Default)]
struct FakeEngineState {
    start_calls: usize,
    stop_calls: usize,
    active: bool,
    last_path: Option<PathBuf>,
    events: Vec<EngineEvent>,
}

/// Recording engine fake. Its state is shared so the harness can read the
/// counters after the controller has taken ownership of the engine.
#[derive(Debug, Clone, Default)]
struct FakeEngine {
    state: Arc<Mutex<FakeEngineState>>,
}

impl FakeEngine {
    fn new() -> Self {
        Self::default()
    }

    fn start_calls(&self) -> usize {
        self.state.lock().unwrap().start_calls
    }

    fn stop_calls(&self) -> usize {
        self.state.lock().unwrap().stop_calls
    }

    fn queue_event(&self, event: EngineEvent) {
        self.state.lock().unwrap().events.push(event);
    }
}

impl RecordingEngine for FakeEngine {
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError> {
        let mut state = self.state.lock().unwrap();
        state.start_calls += 1;
        state.active = true;

        let path = req.plan.output_dir.join("fake-recording.mp4");
        state.last_path = Some(path.clone());

        Ok(RecordingSession {
            path,
            started_at: req.plan.started_at,
            resolved: ResolvedPath {
                video: "videotestsrc".into(),
                convert: "videoconvert".into(),
                encoder: "x264enc".into(),
                zero_copy: false,
                cpu_fallback: true,
            },
            plan: req.plan,
            split_index: 0,
        })
    }

    fn stop(&mut self, _reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        let mut state = self.state.lock().unwrap();
        state.stop_calls += 1;
        state.active = false;
        Ok(FinalizeResult {
            path: state.last_path.clone().unwrap_or_default(),
            bytes: 1024,
        })
    }

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, StartError> {
        Err(StartError::Other(
            "FakeEngine does not implement split".into(),
        ))
    }

    fn poll_events(&mut self) -> Vec<EngineEvent> {
        std::mem::take(&mut self.state.lock().unwrap().events)
    }

    fn is_recording(&self) -> bool {
        self.state.lock().unwrap().active
    }
}

struct TestHarness {
    controller: Controller,
    video: FakeVideoInput,
    engine: FakeEngine,
    disk: FakeDisk,
    output_dir: PathBuf,
    _temp: tempfile::TempDir,
}

impl TestHarness {
    fn new() -> Self {
        vrc_gstpipe::init().unwrap();

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let video = FakeVideoInput::new();
        let vrchat_audio = FakeAudioInput::new("vrchat");
        let mic_audio = FakeAudioInput::new("mic");
        let engine = FakeEngine::new();
        let notifier = FakeNotifier::default();
        let osc = FakeOsc::default();
        let clock = FakeClock::new(Instant::now());
        let disk = FakeDisk::with_gb(10.0);
        let paths = FakePaths::new(root);
        let output_dir = paths.default_videos_dir();

        let mut config = Config::default();
        config.output.encoder = EncoderId::X264;
        config.system.disk_threshold_gb = 1;

        let deps = ControllerDeps {
            config,
            paths: Box::new(paths),
            video: Box::new(video.clone()),
            vrchat_audio: Box::new(vrchat_audio),
            mic_audio: Box::new(mic_audio),
            engine: Box::new(engine.clone()),
            notifier: Box::new(notifier),
            osc: Box::new(osc),
            clock: Box::new(clock),
            disk: Box::new(disk.clone()),
        };

        Self {
            controller: Controller::new(deps),
            video,
            engine,
            disk,
            output_dir,
            _temp: temp,
        }
    }

    fn output_dir_has_mp4(&self) -> bool {
        std::fs::read_dir(&self.output_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.path().extension().is_some_and(|ext| ext == "mp4"))
            })
            .unwrap_or(false)
    }
}

#[test]
fn start_success_enters_recording_and_writes_osc_true() {
    let mut h = TestHarness::new();
    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert!(effects.contains(&SideEffect::OscRecord(true)));
}

#[test]
fn start_with_missing_video_fails_cleanly() {
    let mut h = TestHarness::new();
    h.video.set_missing(true);
    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Osc,
    });
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert!(!h.output_dir_has_mp4());
}

#[test]
fn stop_after_start_finalizes_and_writes_osc_false() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    let effects = h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert_eq!(h.engine.stop_calls(), 1);
}

#[test]
fn double_start_is_rejected() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert_eq!(h.engine.start_calls(), 1);
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
}

#[test]
fn low_disk_space_fails_before_the_engine_starts() {
    let mut h = TestHarness::new();
    // Threshold is 1 GiB, so start requires at least 2 GiB.
    h.disk.set_gb(1.5);

    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Ui,
    });
    assert_eq!(h.engine.start_calls(), 0);

    let snapshot = h.controller.snapshot();
    let State::Error(error) = &snapshot.state else {
        panic!("expected a start error, got {:?}", snapshot.state);
    };
    assert_eq!(error.kind, ErrorKind::Start);
    assert_eq!(error.message_key, "error.disk_low");
    assert_eq!(snapshot.last_error.as_ref(), Some(error));
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
}

#[test]
fn quit_while_recording_stops_with_app_exit_and_quits() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });

    let effects = h.controller.handle(Command::Quit);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert!(effects.contains(&SideEffect::Quit));
    assert!(
        !effects.iter().any(|e| matches!(e, SideEffect::Chatbox(_))),
        "AppExit stops must not write to the chatbox"
    );
}

#[test]
fn tick_error_while_recording_enters_runtime_error() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.engine
        .queue_event(EngineEvent::Error("pipeline failed".into()));

    let effects = h.controller.handle(Command::Tick);
    let snapshot = h.controller.snapshot();
    let State::Error(error) = &snapshot.state else {
        panic!("expected a runtime error, got {:?}", snapshot.state);
    };
    assert_eq!(error.kind, ErrorKind::Runtime);
    assert!(error.detail.contains("pipeline failed"));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert!(effects.contains(&SideEffect::SnapshotChanged));
}

#[test]
fn invalid_config_is_rejected_and_the_old_config_remains() {
    let mut h = TestHarness::new();

    let mut invalid = Config::default();
    invalid.system.language = Language::Ja;
    invalid.osc.listen_port = invalid.osc.vrchat_input_port;
    let effects = h.controller.handle(Command::SaveConfig(invalid));
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert_eq!(h.controller.snapshot().language, Language::Auto);

    let mut valid = Config::default();
    valid.system.language = Language::Ja;
    let effects = h.controller.handle(Command::SaveConfig(valid));
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert_eq!(h.controller.snapshot().language, Language::Ja);
}

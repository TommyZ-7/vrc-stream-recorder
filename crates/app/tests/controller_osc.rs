// SPDX-License-Identifier: GPL-3.0-or-later

//! Controller behavior for OSC commands, without a real OSC socket.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use vrc_app::commands::{Command, StartOrigin, StopOrigin};
use vrc_app::controller::{Controller, ControllerDeps, SideEffect};
use vrc_core::config::{Config, EncoderId, Language};
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::plan::AudioPlan;
use vrc_core::state::{RecordingSession, ResolvedPath, State, StopReason};
use vrc_gstpipe::engine::{EngineEvent, FinalizeResult, RecordingEngine, SplitError, StartRequest};
use vrc_osc::OscEvent;
use vrc_test_support::fake::{
    FakeAudioInput, FakeClock, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};

#[derive(Debug, Default)]
struct FakeEngineState {
    start_calls: usize,
    stop_calls: usize,
    last_stop_reason: Option<StopReason>,
    last_audio: Option<AudioPlan>,
    events: Vec<EngineEvent>,
}

/// Recording engine fake shared with the harness so the test can inspect what
/// the controller requested after ownership moved into the controller.
#[derive(Debug, Clone, Default)]
struct FakeEngine {
    state: Arc<Mutex<FakeEngineState>>,
}

impl FakeEngine {
    fn start_calls(&self) -> usize {
        self.state.lock().unwrap().start_calls
    }

    fn stop_calls(&self) -> usize {
        self.state.lock().unwrap().stop_calls
    }

    fn last_stop_reason(&self) -> Option<StopReason> {
        self.state.lock().unwrap().last_stop_reason
    }

    fn last_audio(&self) -> Option<AudioPlan> {
        self.state.lock().unwrap().last_audio.clone()
    }
}

impl RecordingEngine for FakeEngine {
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError> {
        let mut state = self.state.lock().unwrap();
        state.start_calls += 1;
        state.last_audio = Some(req.plan.audio.clone());

        let path = req.plan.output_dir.join("fake-recording.mp4");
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

    fn stop(&mut self, reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        let mut state = self.state.lock().unwrap();
        state.stop_calls += 1;
        state.last_stop_reason = Some(reason);
        Ok(FinalizeResult {
            path: PathBuf::from("fake-recording.mp4"),
            bytes: 1024,
        })
    }

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, SplitError> {
        Err(SplitError::Start(StartError::Other(
            "FakeEngine does not implement split".into(),
        )))
    }

    fn poll_events(&mut self) -> Vec<EngineEvent> {
        std::mem::take(&mut self.state.lock().unwrap().events)
    }

    fn is_recording(&self) -> bool {
        true
    }
}

struct TestHarness {
    controller: Controller,
    video: FakeVideoInput,
    vrchat_audio: FakeAudioInput,
    engine: FakeEngine,
    config_path: PathBuf,
    _temp: tempfile::TempDir,
}

impl TestHarness {
    fn new() -> Self {
        vrc_gstpipe::init().unwrap();

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let config_path = root.join("config").join("config.toml");
        let video = FakeVideoInput::new();
        let vrchat_audio = FakeAudioInput::new("vrchat");
        let engine = FakeEngine::default();
        let clock = FakeClock::new(Instant::now());
        let disk = FakeDisk::with_gb(10.0);
        let paths = FakePaths::new(root);

        let mut config = Config::default();
        config.output.encoder = EncoderId::X264;
        config.system.disk_threshold_gb = 1;
        config.system.language = Language::Ja;

        let deps = ControllerDeps {
            config,
            paths: Box::new(paths),
            video: Arc::new(video.clone()),
            vrchat_audio: Box::new(vrchat_audio.clone()),
            mic_audio: Box::new(FakeAudioInput::new("mic")),
            engine: Box::new(engine.clone()),
            notifier: Box::new(FakeNotifier::default()),
            osc: Box::new(FakeOsc::default()),
            clock: Box::new(clock),
            disk: Box::new(disk),
            update: None,
        };

        Self {
            controller: Controller::new(deps),
            video,
            vrchat_audio,
            engine,
            config_path,
            _temp: temp,
        }
    }

    fn handle(&mut self, command: Command) -> Vec<SideEffect> {
        self.controller.handle(command)
    }

    fn recording_plan(&self) -> vrc_core::plan::RecordingPlan {
        match &self.controller.snapshot().state {
            State::Recording(session) => session.plan.clone(),
            other => panic!("expected recording, got {other:?}"),
        }
    }
}

fn count_osc_record(effects: &[SideEffect], expected: bool) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, SideEffect::OscRecord(value) if *value == expected))
        .count()
}

#[test]
fn osc_record_starts_and_stops_with_a_single_write_back() {
    let mut h = TestHarness::new();

    let effects = h.handle(Command::Osc(OscEvent::Record(true)));
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(
        effects,
        vec![SideEffect::OscRecord(true), SideEffect::SnapshotChanged]
    );
    assert_eq!(count_osc_record(&effects, true), 1);
    assert_eq!(count_osc_record(&effects, false), 0);

    let effects = h.handle(Command::Osc(OscEvent::Record(true)));
    assert_eq!(
        h.engine.start_calls(),
        1,
        "a duplicate true must not start another recording"
    );
    assert!(effects.is_empty(), "duplicate true must be silent");

    let effects = h.handle(Command::Osc(OscEvent::Record(false)));
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::Osc));
    assert_eq!(
        effects,
        vec![SideEffect::OscRecord(false), SideEffect::SnapshotChanged]
    );
    assert_eq!(count_osc_record(&effects, false), 1);

    let effects = h.handle(Command::Osc(OscEvent::Record(false)));
    assert!(effects.is_empty(), "duplicate false must be silent");
    assert_eq!(h.engine.stop_calls(), 1);
}

#[test]
fn osc_immediate_mode_enable_starts_with_a_present_signal_and_saves() {
    let mut h = TestHarness::new();

    let effects = h.handle(Command::ImmediateSignal { present: true });
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert!(matches!(h.controller.snapshot().state, State::Idle));

    let effects = h.handle(Command::Osc(OscEvent::ImmediateMode(true)));

    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(h.engine.stop_calls(), 0);
    assert!(effects.contains(&SideEffect::ConfigSaved));
    assert_eq!(count_osc_record(&effects, true), 1);
    assert_eq!(
        effects
            .iter()
            .filter(|effect| **effect == SideEffect::SnapshotChanged)
            .count(),
        1,
        "a mode-enable start must publish one snapshot change: {effects:?}"
    );
    assert!(h.controller.snapshot().immediate_mode);
    assert!(
        Config::load(&h.config_path)
            .expect("the OSC mode change must be persisted")
            .system
            .immediate_mode
    );
}

#[test]
fn osc_immediate_mode_waits_for_a_signal_before_starting() {
    let mut h = TestHarness::new();

    let effects = h.handle(Command::Osc(OscEvent::ImmediateMode(true)));

    assert_eq!(
        effects,
        vec![SideEffect::ConfigSaved, SideEffect::SnapshotChanged]
    );
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.start_calls(), 0);
    assert!(h.controller.snapshot().immediate_mode);
    assert!(
        Config::load(&h.config_path)
            .expect("the OSC mode change must be persisted")
            .system
            .immediate_mode
    );

    let effects = h.handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(count_osc_record(&effects, true), 1);
}

#[test]
fn osc_immediate_mode_off_keeps_the_file_and_enables_manual_stop() {
    let mut h = TestHarness::new();
    h.handle(Command::ImmediateSignal { present: true });
    h.handle(Command::Osc(OscEvent::ImmediateMode(true)));
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    let effects = h.handle(Command::Osc(OscEvent::ImmediateMode(false)));

    assert!(
        matches!(h.controller.snapshot().state, State::Recording(_)),
        "turning immediate mode off must not stop the active recording"
    );
    assert_eq!(h.engine.stop_calls(), 0);
    assert_eq!(h.engine.start_calls(), 1);
    assert!(!h.controller.snapshot().immediate_mode);
    assert!(effects.contains(&SideEffect::ConfigSaved));
    assert_eq!(count_osc_record(&effects, false), 0);
    assert!(
        !Config::load(&h.config_path)
            .expect("the OSC mode change must be persisted")
            .system
            .immediate_mode
    );

    let effects = h.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(count_osc_record(&effects, false), 1);
}

#[test]
fn osc_immediate_mode_enabled_while_recording_does_not_start_another() {
    let mut h = TestHarness::new();
    h.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    let State::Recording(session) = h.controller.snapshot().state else {
        unreachable!();
    };
    let path = session.path;

    h.handle(Command::ImmediateSignal { present: true });
    let effects = h.handle(Command::Osc(OscEvent::ImmediateMode(true)));

    let State::Recording(current) = h.controller.snapshot().state else {
        panic!("enabling immediate mode stopped the recording");
    };
    assert_eq!(current.path, path);
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(h.engine.stop_calls(), 0);
    assert!(effects.contains(&SideEffect::ConfigSaved));
    assert_eq!(count_osc_record(&effects, true), 0);
    assert!(h.controller.snapshot().immediate_mode);
}

#[test]
fn osc_audio_toggles_apply_to_the_next_recording_only() {
    let mut h = TestHarness::new();
    h.handle(Command::Osc(OscEvent::Record(true)));
    let active_plan = h.recording_plan();
    assert!(active_plan.audio.mic_enabled);
    assert!(active_plan.audio.vrchat_enabled);

    let effects = h.handle(Command::Osc(OscEvent::Mic(false)));
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert!(!h.controller.snapshot().audio_mic_enabled);
    let effects = h.handle(Command::Osc(OscEvent::VrchatAudio(false)));
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    let snapshot = h.controller.snapshot();
    assert!(!snapshot.audio_vrchat_enabled);
    assert!(!snapshot.audio_mic_enabled);

    assert_eq!(
        h.recording_plan().audio,
        active_plan.audio,
        "the active recording plan must not change"
    );

    h.handle(Command::Osc(OscEvent::Record(false)));
    h.handle(Command::Osc(OscEvent::Record(true)));

    let next_audio = h.engine.last_audio().expect("the engine received a plan");
    assert!(!next_audio.mic_enabled);
    assert!(!next_audio.vrchat_enabled);
    assert_eq!(next_audio.mic_source, active_plan.audio.mic_source);
    assert_eq!(next_audio.vrchat_source, active_plan.audio.vrchat_source);
}

#[test]
fn osc_audio_source_switch_persists_and_applies_to_the_next_recording_only() {
    let mut h = TestHarness::new();
    h.handle(Command::Osc(OscEvent::Record(true)));
    let active_plan = h.recording_plan();
    assert!(!active_plan.audio.vrchat_system_audio);
    assert_eq!(h.vrchat_audio.last_system_audio(), Some(false));

    let effects = h.handle(Command::Osc(OscEvent::VrchatAudioSource(true)));
    assert_eq!(
        effects,
        vec![SideEffect::ConfigSaved, SideEffect::SnapshotChanged]
    );
    assert!(
        !h.recording_plan().audio.vrchat_system_audio,
        "the active recording plan must not change"
    );
    assert_eq!(
        h.vrchat_audio.last_system_audio(),
        Some(false),
        "the active audio source must not be rebuilt"
    );
    assert!(h.controller.snapshot().audio_vrchat_system_audio);
    assert!(
        Config::load(&h.config_path)
            .expect("the OSC change must be persisted")
            .audio
            .vrchat_system_audio
    );

    h.handle(Command::Osc(OscEvent::Record(false)));
    h.handle(Command::Osc(OscEvent::Record(true)));

    let next_audio = h.engine.last_audio().expect("the engine received a plan");
    assert!(next_audio.vrchat_system_audio);
    assert_eq!(h.vrchat_audio.last_system_audio(), Some(true));

    // Switching back to app-only is also stored for the next recording.
    h.handle(Command::Osc(OscEvent::VrchatAudioSource(false)));
    assert!(
        !Config::load(&h.config_path)
            .expect("the app-only change must be persisted")
            .audio
            .vrchat_system_audio
    );
    h.handle(Command::Osc(OscEvent::Record(false)));
    h.handle(Command::Osc(OscEvent::Record(true)));

    let next_audio = h.engine.last_audio().expect("the engine received a plan");
    assert!(!next_audio.vrchat_system_audio);
    assert_eq!(h.vrchat_audio.last_system_audio(), Some(false));
}

#[test]
fn osc_record_restarts_from_an_error_state() {
    let mut h = TestHarness::new();
    h.video.set_missing(true);

    let effects = h.handle(Command::Osc(OscEvent::Record(true)));
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));
    assert_eq!(count_osc_record(&effects, false), 1);
    assert_eq!(h.engine.start_calls(), 0);

    h.video.set_missing(false);
    let effects = h.handle(Command::Osc(OscEvent::Record(true)));
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(count_osc_record(&effects, true), 1);
}

#[test]
fn regular_start_commands_still_work() {
    let mut h = TestHarness::new();
    let effects = h.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(count_osc_record(&effects, true), 1);
}

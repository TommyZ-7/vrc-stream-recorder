// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use vrc_app::commands::{Command, StartOrigin, StopOrigin};
use vrc_app::controller::{Controller, ControllerDeps, SideEffect};
use vrc_core::config::{Config, EncoderId, Language};
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::state::{ErrorKind, RecordingSession, ResolvedPath, StartStep, State, StopReason};
use vrc_diagnostics::{Diagnostics, init_logging};
use vrc_gstpipe::engine::{EngineEvent, FinalizeResult, RecordingEngine, SplitError, StartRequest};
use vrc_osc::OscEvent;
use vrc_platform::AppPaths;
use vrc_platform::audio::Notification;
use vrc_test_support::fake::{
    FakeAudioInput, FakeClock, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};

/// Shared diagnostics buffer installed once per test binary.
static DIAGNOSTICS: OnceLock<Arc<Diagnostics>> = OnceLock::new();

fn test_diagnostics() -> Arc<Diagnostics> {
    DIAGNOSTICS
        .get_or_init(|| {
            let diagnostics = Arc::new(Diagnostics::new(10_000));
            let _ = init_logging(diagnostics.clone(), false);
            diagnostics
        })
        .clone()
}

#[derive(Debug, Default)]
struct FakeEngineState {
    start_calls: usize,
    stop_calls: usize,
    active: bool,
    last_path: Option<PathBuf>,
    last_stop_reason: Option<StopReason>,
    start_error: Option<StartError>,
    split_error: Option<SplitError>,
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

    fn last_stop_reason(&self) -> Option<StopReason> {
        self.state.lock().unwrap().last_stop_reason
    }

    fn queue_event(&self, event: EngineEvent) {
        self.state.lock().unwrap().events.push(event);
    }

    fn set_active(&self, active: bool) {
        self.state.lock().unwrap().active = active;
    }

    fn fail_next_start(&self, error: StartError) {
        self.state.lock().unwrap().start_error = Some(error);
    }

    fn fail_split_with(&self, error: SplitError) {
        self.state.lock().unwrap().split_error = Some(error);
    }
}

impl RecordingEngine for FakeEngine {
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError> {
        let mut state = self.state.lock().unwrap();
        state.start_calls += 1;
        state.active = true;

        if let Some(error) = state.start_error.take() {
            return Err(error);
        }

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

    fn stop(&mut self, reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        let mut state = self.state.lock().unwrap();
        state.stop_calls += 1;
        state.active = false;
        state.last_stop_reason = Some(reason);
        Ok(FinalizeResult {
            path: state.last_path.clone().unwrap_or_default(),
            bytes: 1024,
        })
    }

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, SplitError> {
        self.state.lock().unwrap().active = false;
        Err(SplitError::Start(StartError::Other(
            "FakeEngine does not implement split".into(),
        )))
    }

    fn split_deferred(
        &mut self,
        build: &mut dyn FnMut() -> Result<StartRequest, StartError>,
    ) -> Result<RecordingSession, SplitError> {
        let mut state = self.state.lock().unwrap();
        if let Some(error) = state.split_error.take() {
            state.active = false;
            return Err(error);
        }
        drop(state);

        // Preserve the default split-deferred shape for tests that use it.
        let req = build().map_err(SplitError::Start)?;
        self.split(req)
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
    vrchat_audio: FakeAudioInput,
    mic_audio: FakeAudioInput,
    engine: FakeEngine,
    disk: FakeDisk,
    clock: FakeClock,
    output_dir: PathBuf,
    config_file: PathBuf,
    _temp: tempfile::TempDir,
}

impl TestHarness {
    fn new() -> Self {
        Self::with_language(Language::Auto)
    }

    fn with_language(language: Language) -> Self {
        let mut config = Config::default();
        config.system.language = language;
        Self::with_config(config)
    }

    fn with_config(mut config: Config) -> Self {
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
        let config_file = paths.config_dir().join("config.toml");

        config.output.encoder = EncoderId::X264;
        config.system.disk_threshold_gb = 1;

        let deps = ControllerDeps {
            config,
            paths: Box::new(paths),
            video: Arc::new(video.clone()),
            vrchat_audio: Box::new(vrchat_audio.clone()),
            mic_audio: Box::new(mic_audio.clone()),
            engine: Box::new(engine.clone()),
            notifier: Box::new(notifier),
            osc: Box::new(osc),
            clock: Box::new(clock.clone()),
            disk: Box::new(disk.clone()),
            update: None,
        };

        Self {
            controller: Controller::new(deps),
            video,
            vrchat_audio,
            mic_audio,
            engine,
            disk,
            clock,
            output_dir,
            config_file,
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

    fn with_immediate_mode() -> Self {
        let mut config = Config::default();
        config.system.immediate_mode = true;
        Self::with_config(config)
    }
}

fn count_osc_record(effects: &[SideEffect], expected: bool) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, SideEffect::OscRecord(value) if *value == expected))
        .count()
}

fn notification_count(effects: &[SideEffect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, SideEffect::Notify(_)))
        .count()
}

fn config_with_immediate_mode(enabled: bool) -> Config {
    let mut config = Config::default();
    config.output.encoder = EncoderId::X264;
    config.system.disk_threshold_gb = 1;
    config.system.immediate_mode = enabled;
    config
}

#[test]
fn osc_record_edges_publish_provisional_states() {
    let mut h = TestHarness::new();

    let start = h
        .controller
        .provisional_snapshot(&Command::Osc(OscEvent::Record(true)))
        .expect("an OSC record edge from Idle must publish Starting");
    assert_eq!(start.state, State::Starting(StartStep::CheckVideo));

    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    let stop = h
        .controller
        .provisional_snapshot(&Command::Osc(OscEvent::Record(false)))
        .expect("an OSC stop edge while recording must publish Stopping");
    assert_eq!(stop.state, State::Stopping(StopReason::Osc));

    assert!(
        h.controller.provisional_snapshot(&Command::Tick).is_none(),
        "ticks must not fake a provisional state"
    );
}

#[test]
fn start_success_enters_recording_and_writes_osc_true() {
    let mut h = TestHarness::new();
    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(
        effects,
        vec![SideEffect::OscRecord(true), SideEffect::SnapshotChanged]
    );
}

#[test]
fn vrchat_audio_source_follows_the_capture_mode_for_every_recording() {
    let mut system = Config::default();
    system.audio.vrchat_system_audio = true;
    system.audio.vrchat_source = "custom-app".into();
    let mut h = TestHarness::with_config(system);

    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert_eq!(h.vrchat_audio.last_system_audio(), Some(true));
    assert_eq!(h.vrchat_audio.last_source().as_deref(), Some("custom-app"));
    let State::Recording(session) = h.controller.snapshot().state else {
        panic!("start did not reach Recording");
    };
    assert!(session.plan.audio.vrchat_system_audio);
    assert_eq!(session.plan.audio.vrchat_source, "custom-app");

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert_eq!(
        h.vrchat_audio.last_system_audio(),
        Some(true),
        "the next recording must keep system-wide capture"
    );
    assert_eq!(h.vrchat_audio.last_source().as_deref(), Some("custom-app"));

    let mut app_only = TestHarness::new();
    app_only.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert_eq!(app_only.vrchat_audio.last_system_audio(), Some(false));
    assert_eq!(app_only.vrchat_audio.last_source().as_deref(), Some("auto"));
    let State::Recording(session) = app_only.controller.snapshot().state else {
        panic!("start did not reach Recording");
    };
    assert!(!session.plan.audio.vrchat_system_audio);
    assert_eq!(session.plan.audio.vrchat_source, "auto");

    let mut app_only_named_system = Config::default();
    app_only_named_system.audio.vrchat_source = "system".into();
    let mut named = TestHarness::with_config(app_only_named_system);
    named.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert_eq!(
        named.vrchat_audio.last_system_audio(),
        Some(false),
        "a source string named `system` must stay app-only"
    );
    assert_eq!(named.vrchat_audio.last_source().as_deref(), Some("system"));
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
fn start_with_unavailable_audio_fails_before_the_engine_starts() {
    let mut h = TestHarness::new();
    h.vrchat_audio.set_available(false);

    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });

    let snapshot = h.controller.snapshot();
    let State::Error(error) = &snapshot.state else {
        panic!("expected an audio start error, got {:?}", snapshot.state);
    };
    assert_eq!(error.kind, ErrorKind::Start);
    assert_eq!(error.message_key, "error.audio_unavailable");
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert_eq!(h.engine.start_calls(), 0);
    assert!(!h.output_dir_has_mp4());

    // The microphone path is checked independently: recovery from the error
    // state must still fail before the engine when only the mic is missing.
    h.vrchat_audio.set_available(true);
    h.mic_audio.set_available(false);
    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    let snapshot = h.controller.snapshot();
    let State::Error(error) = &snapshot.state else {
        panic!("expected a mic start error, got {:?}", snapshot.state);
    };
    assert_eq!(error.kind, ErrorKind::Start);
    assert_eq!(error.message_key, "error.audio_unavailable");
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert_eq!(h.engine.start_calls(), 0);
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
    assert_eq!(
        effects,
        vec![SideEffect::OscRecord(false), SideEffect::SnapshotChanged]
    );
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
    assert_eq!(
        effects,
        vec![
            SideEffect::OscRecord(false),
            SideEffect::SnapshotChanged,
            SideEffect::Quit,
        ]
    );
}

#[test]
fn quit_stops_an_active_engine_even_when_the_state_is_idle() {
    let mut h = TestHarness::new();
    h.engine.set_active(true);

    let effects = h.controller.handle(Command::Quit);

    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::AppExit));
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert!(effects.contains(&SideEffect::Quit));
}

#[test]
fn failed_start_stops_an_engine_that_became_active() {
    let mut h = TestHarness::new();
    h.engine
        .fail_next_start(StartError::Other("start failed after activation".into()));

    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });

    assert_eq!(h.engine.stop_calls(), 1);
    assert!(!h.engine.state.lock().unwrap().active);
    let snapshot = h.controller.snapshot();
    let State::Error(error) = &snapshot.state else {
        panic!("expected a start error, got {:?}", snapshot.state);
    };
    assert_eq!(error.kind, ErrorKind::Start);
    assert!(snapshot.resolved.is_none());
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, SideEffect::Notify(Notification::StartFailed(_))))
    );
}

#[test]
fn split_finalize_failure_reports_finalize_and_keeps_the_old_path() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    let State::Recording(session) = h.controller.snapshot().state else {
        panic!("start did not reach Recording");
    };
    let old_path = session.path;

    h.engine
        .fail_split_with(SplitError::Finalize(FinalizeError::PipelineError(
            "the muxer failed".into(),
        )));
    h.engine.queue_event(EngineEvent::ResolutionChanged {
        width: 1280,
        height: 720,
    });
    let effects = h.controller.handle(Command::Tick);

    let snapshot = h.controller.snapshot();
    let State::Error(error) = &snapshot.state else {
        panic!("expected a finalize error, got {:?}", snapshot.state);
    };
    assert_eq!(error.kind, ErrorKind::Finalize);
    assert_eq!(error.message_key, "error.finalize_failed");
    assert!(
        error.detail.contains(&old_path.display().to_string()),
        "the old file path must be preserved: {}",
        error.detail
    );
    assert!(effects.iter().any(|e| matches!(
        e,
        SideEffect::Notify(Notification::FinalizeFailed(detail))
            if detail.contains(&old_path.display().to_string())
    )));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, SideEffect::Notify(Notification::StartFailed(_)))),
        "a finalize failure must not be reported as a start failure"
    );
    assert_eq!(
        h.engine.start_calls(),
        1,
        "the failed split must not start a new file"
    );
}

#[test]
fn immediate_split_finalize_failure_latches_until_the_signal_clears() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    // A recording that started manually keeps the immediate latch clear even
    // after the mode is enabled while the signal is present.
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    h.controller
        .handle(Command::SaveConfig(config_with_immediate_mode(true)));
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    h.engine
        .fail_split_with(SplitError::Finalize(FinalizeError::PipelineError(
            "the muxer failed".into(),
        )));
    h.engine.queue_event(EngineEvent::ResolutionChanged {
        width: 1280,
        height: 720,
    });
    let effects = h.controller.handle(Command::Tick);

    assert!(matches!(h.controller.snapshot().state, State::Error(_)));
    assert_eq!(h.engine.start_calls(), 1);
    assert!(effects.contains(&SideEffect::OscRecord(false)));

    // The signal is still present, so a failed split must stay latched.
    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));
    assert_eq!(h.engine.start_calls(), 1);

    // Clearing the signal re-arms the next presence edge.
    h.controller
        .handle(Command::ImmediateSignal { present: false });
    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 2);
    assert_eq!(count_osc_record(&effects, true), 1);
}

#[test]
fn immediate_split_start_failure_after_engine_stop_latches() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    // Keep the latch clear by starting manually, then enabling the mode while
    // the signal is already present.
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    h.controller
        .handle(Command::SaveConfig(config_with_immediate_mode(true)));
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    // FakeEngine deactivates before returning this error, so the controller
    // takes the direct fail_start path rather than stopping an active engine.
    h.engine
        .fail_split_with(SplitError::Start(StartError::Other(
            "split source failed".into(),
        )));
    h.engine.queue_event(EngineEvent::ResolutionChanged {
        width: 1280,
        height: 720,
    });
    let effects = h.controller.handle(Command::Tick);

    let snapshot = h.controller.snapshot();
    let State::Error(error) = &snapshot.state else {
        panic!("expected a start error, got {:?}", snapshot.state);
    };
    assert_eq!(error.kind, ErrorKind::Start);
    assert_eq!(h.engine.start_calls(), 1);
    assert!(effects.contains(&SideEffect::OscRecord(false)));

    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));
    assert_eq!(h.engine.start_calls(), 1);

    h.controller
        .handle(Command::ImmediateSignal { present: false });
    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 2);
    assert_eq!(count_osc_record(&effects, true), 1);
}

#[test]
fn tick_error_while_recording_stops_the_engine() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.engine
        .queue_event(EngineEvent::Error("pipeline failed".into()));

    let effects = h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::PipelineError));
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert_eq!(
        effects,
        vec![
            SideEffect::Notify(Notification::Other("pipeline failed".into())),
            SideEffect::OscRecord(false),
            SideEffect::SnapshotChanged,
        ]
    );
}

#[test]
fn start_stop_and_engine_warning_produce_diagnostics() {
    let diagnostics = test_diagnostics();
    let mut h = TestHarness::new();

    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    let State::Recording(session) = h.controller.snapshot().state else {
        panic!("start did not reach Recording");
    };
    let output = session.path.display().to_string();
    assert!(
        diagnostics.snapshot().contains(&output),
        "the start diagnostic must name the output file"
    );

    h.engine
        .queue_event(EngineEvent::Warning("test warning from fake engine".into()));
    h.controller.handle(Command::Tick);
    assert!(
        diagnostics
            .snapshot()
            .contains("test warning from fake engine"),
        "engine warnings must be logged instead of discarded"
    );

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert!(
        diagnostics.snapshot().contains("recording stopped"),
        "the stop diagnostic must be recorded"
    );
}

#[test]
fn save_config_persists_to_the_config_file() {
    let mut h = TestHarness::new();
    let mut config = Config::default();
    config.system.language = Language::Ja;

    let effects = h.controller.handle(Command::SaveConfig(config.clone()));
    assert_eq!(
        effects,
        vec![SideEffect::ConfigSaved, SideEffect::SnapshotChanged]
    );
    assert_eq!(h.controller.snapshot().language, Language::Ja);

    let loaded = Config::load(&h.config_file).unwrap();
    assert_eq!(loaded, config);
}

#[test]
fn japanese_config_localizes_controller_notifications() {
    let mut h = TestHarness::with_language(Language::Ja);
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });

    let effects = h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(effects.contains(&SideEffect::Notify(Notification::Other(
        "録画はすでに開始中または実行中です".into()
    ))));
}

#[test]
fn input_loss_after_five_seconds_stops_and_writes_osc_false() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.video.set_last_frame(h.clock.now());
    h.clock.advance(Duration::from_millis(4_900));
    h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    h.clock.advance(Duration::from_millis(200));
    let effects = h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert!(effects.contains(&SideEffect::Notify(Notification::InputLost)));
    assert_eq!(
        effects,
        vec![
            SideEffect::Notify(Notification::InputLost),
            SideEffect::OscRecord(false),
            SideEffect::SnapshotChanged,
        ]
    );
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::InputLost));

    h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert!(h.controller.snapshot().last_error.is_none());
}

#[test]
fn input_recovery_within_five_seconds_does_not_stop() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.video.set_last_frame(h.clock.now());
    h.clock.advance(Duration::from_millis(4_000));
    h.controller.handle(Command::Tick);

    h.video.set_last_frame(h.clock.now());
    h.clock.advance(Duration::from_millis(4_000));
    h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
}

#[test]
fn disk_below_threshold_stops_and_notifies() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.disk.set_gb(0.5);
    h.clock.advance(Duration::from_secs(2));
    let effects = h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, SideEffect::Notify(Notification::DiskLow { .. })))
    );
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::DiskLow));
}

#[test]
fn disk_probe_failure_keeps_recording_and_notifies_in_japanese() {
    let mut h = TestHarness::with_language(Language::Ja);
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    h.disk.set_failure(true);
    h.clock.advance(Duration::from_secs(2));
    let effects = h.controller.handle(Command::Tick);

    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.stop_calls(), 0);
    let messages: Vec<_> = effects
        .iter()
        .filter_map(|e| match e {
            SideEffect::Notify(Notification::Other(message)) => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0].contains("空き容量を確認できませんでした"),
        "expected localized disk-check failure, got {:?}",
        messages[0]
    );
}

#[test]
fn invalid_config_is_rejected_and_the_old_config_remains() {
    let mut h = TestHarness::new();

    let mut invalid = Config::default();
    invalid.system.language = Language::Ja;
    invalid.osc.listen_port = invalid.osc.vrchat_input_port;
    let effects = h.controller.handle(Command::SaveConfig(invalid));
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert!(
        !effects.contains(&SideEffect::ConfigSaved),
        "a rejected save must not acknowledge the file write"
    );
    assert_eq!(h.controller.snapshot().language, Language::Auto);

    let mut valid = Config::default();
    valid.system.language = Language::Ja;
    let effects = h.controller.handle(Command::SaveConfig(valid));
    assert_eq!(
        effects,
        vec![SideEffect::ConfigSaved, SideEffect::SnapshotChanged]
    );
    assert_eq!(h.controller.snapshot().language, Language::Ja);
}

#[test]
fn signal_present_while_mode_off_does_not_start() {
    let mut h = TestHarness::new();

    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });

    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert!(h.controller.snapshot().immediate_signal);
    assert!(!h.controller.snapshot().immediate_mode);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.start_calls(), 0);
}

#[test]
fn immediate_mode_ignores_manual_start_and_osc_record() {
    let mut h = TestHarness::with_immediate_mode();

    assert!(
        h.controller
            .handle(Command::Start {
                origin: StartOrigin::Tray,
            })
            .is_empty()
    );
    assert!(
        h.controller
            .handle(Command::Osc(OscEvent::Record(true)))
            .is_empty()
    );

    let snapshot = h.controller.snapshot();
    assert!(snapshot.immediate_mode);
    assert!(!snapshot.immediate_signal);
    assert_eq!(snapshot.state, State::Idle);
    assert_eq!(h.engine.start_calls(), 0);
}

#[test]
fn immediate_signal_starts_once() {
    let mut h = TestHarness::with_immediate_mode();

    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert!(h.controller.snapshot().immediate_signal);
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(count_osc_record(&effects, true), 1);

    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(count_osc_record(&effects, true), 0);
}

#[test]
fn immediate_signal_latches_failure_until_absence() {
    let mut h = TestHarness::with_immediate_mode();
    h.video.set_missing(true);

    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));
    assert_eq!(notification_count(&effects), 1);
    assert_eq!(h.engine.start_calls(), 0);

    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert_eq!(notification_count(&effects), 0);
    assert_eq!(h.engine.start_calls(), 0);

    h.video.set_missing(false);
    assert_eq!(
        h.controller
            .handle(Command::ImmediateSignal { present: false }),
        vec![SideEffect::SnapshotChanged]
    );
    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(count_osc_record(&effects, true), 1);
}

#[test]
fn mode_off_on_rearms_latch() {
    let mut h = TestHarness::with_immediate_mode();
    h.video.set_missing(true);
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));

    h.controller
        .handle(Command::SaveConfig(config_with_immediate_mode(false)));
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));
    h.video.set_missing(false);

    let effects = h
        .controller
        .handle(Command::SaveConfig(config_with_immediate_mode(true)));
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(count_osc_record(&effects, true), 1);
}

#[test]
fn mode_off_while_recording_keeps_file_and_enables_manual_stop() {
    let mut h = TestHarness::with_immediate_mode();
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    let State::Recording(session) = h.controller.snapshot().state else {
        panic!("immediate signal did not reach Recording");
    };
    let path = session.path;

    let effects = h
        .controller
        .handle(Command::SaveConfig(config_with_immediate_mode(false)));
    assert!(effects.contains(&SideEffect::ConfigSaved));
    assert_eq!(count_osc_record(&effects, false), 0);
    let State::Recording(current) = h.controller.snapshot().state else {
        panic!("saving the config stopped the recording");
    };
    assert_eq!(current.path, path);
    assert_eq!(h.engine.stop_calls(), 0);
    assert!(!h.controller.snapshot().immediate_mode);

    let effects = h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(count_osc_record(&effects, false), 1);
}

#[test]
fn mode_on_while_recording_does_not_split() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    let State::Recording(session) = h.controller.snapshot().state else {
        panic!("manual start did not reach Recording");
    };
    let path = session.path;

    // The signal is already present when the mode turns on. Only the
    // Recording state guard can prevent a second start here.
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(h.controller.snapshot().immediate_signal);
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    let effects = h
        .controller
        .handle(Command::SaveConfig(config_with_immediate_mode(true)));
    assert!(effects.contains(&SideEffect::ConfigSaved));
    assert_eq!(count_osc_record(&effects, true), 0);
    assert_eq!(h.engine.start_calls(), 1);
    assert_eq!(h.engine.stop_calls(), 0);
    let State::Recording(current) = h.controller.snapshot().state else {
        panic!("enabling immediate mode stopped the recording");
    };
    assert_eq!(current.path, path);
    assert!(h.controller.snapshot().immediate_mode);
}

#[test]
fn signal_loss_auto_stops_and_reappearance_restarts() {
    let mut h = TestHarness::with_immediate_mode();
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    h.video.set_last_frame(h.clock.now());
    h.controller
        .handle(Command::ImmediateSignal { present: false });
    assert!(
        matches!(h.controller.snapshot().state, State::Recording(_)),
        "signal loss must wait for the five-second input watchdog"
    );
    h.clock.advance(Duration::from_millis(5_100));
    let effects = h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::InputLost));
    assert_eq!(count_osc_record(&effects, false), 1);

    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 2);
    assert_eq!(count_osc_record(&effects, true), 1);
}

#[test]
fn manual_stop_ignored_while_on_but_auto_stop_works() {
    let mut h = TestHarness::with_immediate_mode();
    h.controller
        .handle(Command::ImmediateSignal { present: true });

    let effects = h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert!(effects.is_empty());
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert_eq!(h.engine.stop_calls(), 0);

    let effects = h.controller.handle(Command::Osc(OscEvent::Record(false)));
    assert!(effects.is_empty());
    assert_eq!(h.engine.stop_calls(), 0);

    h.engine
        .queue_event(EngineEvent::Error("pipeline failed".into()));
    let effects = h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::PipelineError));
    assert_eq!(notification_count(&effects), 1);
    assert_eq!(count_osc_record(&effects, false), 1);

    // The automatic stop latches while the signal stays present.
    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert_eq!(h.engine.start_calls(), 1);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
}

#[test]
fn immediate_mode_enable_publishes_starting_snapshot() {
    let mut h = TestHarness::new();
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Idle));

    for command in [
        Command::Osc(OscEvent::ImmediateMode(true)),
        Command::SaveConfig(config_with_immediate_mode(true)),
    ] {
        let start = h
            .controller
            .provisional_snapshot(&command)
            .unwrap_or_else(|| panic!("{command:?} must predict an immediate start"));
        assert_eq!(start.state, State::Starting(StartStep::CheckVideo));
        assert!(
            start.immediate_mode,
            "{command:?} must carry the post-command immediate mode"
        );
    }

    assert!(
        h.controller
            .provisional_snapshot(&Command::SaveConfig(config_with_immediate_mode(false)))
            .is_none(),
        "saving immediate mode off must not predict a start"
    );
}

#[test]
fn immediate_mode_change_provisional_reports_the_new_mode() {
    let h = TestHarness::with_immediate_mode();
    let snapshot = h
        .controller
        .provisional_snapshot(&Command::Osc(OscEvent::ImmediateMode(false)))
        .expect("disabling immediate mode must publish the new mode");
    assert!(!snapshot.immediate_mode);
    assert_eq!(snapshot.state, State::Idle);

    let mut h = TestHarness::with_immediate_mode();
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    let snapshot = h
        .controller
        .provisional_snapshot(&Command::Osc(OscEvent::ImmediateMode(false)))
        .expect("disabling immediate mode while recording must publish the new mode");
    assert!(!snapshot.immediate_mode);
    assert!(matches!(snapshot.state, State::Recording(_)));

    let snapshot = h
        .controller
        .provisional_snapshot(&Command::SaveConfig(config_with_immediate_mode(false)))
        .expect("saving immediate mode off while recording must publish the new mode");
    assert!(!snapshot.immediate_mode);
    assert!(matches!(snapshot.state, State::Recording(_)));

    let mut h = TestHarness::new();
    h.controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    let snapshot = h
        .controller
        .provisional_snapshot(&Command::Osc(OscEvent::ImmediateMode(true)))
        .expect("enabling immediate mode while recording must publish the new mode");
    assert!(snapshot.immediate_mode);
    assert!(matches!(snapshot.state, State::Recording(_)));

    let snapshot = h
        .controller
        .provisional_snapshot(&Command::SaveConfig(config_with_immediate_mode(true)))
        .expect("saving immediate mode on while recording must publish the new mode");
    assert!(snapshot.immediate_mode);
    assert!(matches!(snapshot.state, State::Recording(_)));
}

#[test]
fn latched_immediate_error_has_no_provisional_start() {
    let mut h = TestHarness::with_immediate_mode();
    h.video.set_missing(true);
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));

    assert!(
        h.controller
            .provisional_snapshot(&Command::ImmediateSignal { present: true })
            .is_none(),
        "a latched failure must not predict a signal-driven start"
    );
    assert!(
        h.controller
            .provisional_snapshot(&Command::SaveConfig(config_with_immediate_mode(true)))
            .is_none(),
        "a save that keeps the latched mode does not change the snapshot"
    );

    let snapshot = h
        .controller
        .provisional_snapshot(&Command::Osc(OscEvent::ImmediateMode(true)))
        .expect("an OSC mode event must publish the new mode");
    assert!(
        matches!(snapshot.state, State::Error(_)),
        "an OSC mode event must not predict a start while latched: {:?}",
        snapshot.state
    );
    assert!(snapshot.immediate_mode);

    let snapshot = h
        .controller
        .provisional_snapshot(&Command::SaveConfig(config_with_immediate_mode(false)))
        .expect("a mode-changing save must publish the new mode");
    assert!(
        matches!(snapshot.state, State::Error(_)),
        "a mode-changing save must not predict a start while latched: {:?}",
        snapshot.state
    );
    assert!(!snapshot.immediate_mode);
}

#[test]
fn quit_while_immediate_recording_stops_with_app_exit() {
    let mut h = TestHarness::with_immediate_mode();
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    let effects = h.controller.handle(Command::Quit);

    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::AppExit));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert!(effects.contains(&SideEffect::Quit));
}

#[test]
fn disk_low_auto_stops_under_immediate_mode_and_latches() {
    let mut h = TestHarness::with_immediate_mode();
    h.controller
        .handle(Command::ImmediateSignal { present: true });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    h.disk.set_gb(0.5);
    h.video.set_last_frame(h.clock.now());
    h.clock.advance(Duration::from_secs(2));
    let effects = h.controller.handle(Command::Tick);

    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::DiskLow));
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, SideEffect::Notify(Notification::DiskLow { .. })))
    );
    assert_eq!(count_osc_record(&effects, false), 1);

    // The automatic stop latches while the signal stays present.
    let effects = h
        .controller
        .handle(Command::ImmediateSignal { present: true });
    assert_eq!(effects, vec![SideEffect::SnapshotChanged]);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert_eq!(h.engine.start_calls(), 1);
}

#[test]
fn immediate_signal_publishes_starting_snapshot() {
    let h = TestHarness::with_immediate_mode();

    let start = h
        .controller
        .provisional_snapshot(&Command::ImmediateSignal { present: true })
        .expect("a present signal in immediate mode must predict a start");
    assert_eq!(start.state, State::Starting(StartStep::CheckVideo));
    assert!(start.immediate_mode);

    assert!(
        h.controller
            .provisional_snapshot(&Command::Start {
                origin: StartOrigin::Tray,
            })
            .is_none(),
        "a manual start is ignored in immediate mode"
    );
    assert!(
        h.controller
            .provisional_snapshot(&Command::ImmediateSignal { present: false })
            .is_none(),
        "an absent signal must not predict a start"
    );
}

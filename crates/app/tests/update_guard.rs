// SPDX-License-Identifier: GPL-3.0-or-later

//! Recording guard and update schedule tests. The update backend is a fake:
//! no network, download, package manager, or application restart is used.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use semver::Version;
use vrc_app::commands::{Command, StartOrigin, StopOrigin};
use vrc_app::controller::{Controller, ControllerDeps, SideEffect};
use vrc_app::update::UpdateBackend;
use vrc_core::config::{Config, EncoderId, Language};
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::state::{RecordingSession, ResolvedPath, State, StopReason};
use vrc_gstpipe::engine::{FinalizeResult, RecordingEngine, SplitError, StartRequest};
use vrc_platform::audio::Notification;
use vrc_test_support::fake::{
    FakeAudioInput, FakeClock, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};
use vrc_updater::{UpdateAsset, UpdateError, UpdateInfo};

fn update_info() -> UpdateInfo {
    UpdateInfo {
        version: Version::new(0, 2, 0),
        notes: BTreeMap::new(),
        asset: UpdateAsset {
            url: "https://example/update".to_owned(),
            sha256: "00".repeat(32),
            size: 1,
        },
        manifest_bytes: b"{}".to_vec(),
    }
}

#[derive(Debug, Default)]
struct BackendState {
    check_calls: usize,
    download_calls: usize,
    apply_calls: usize,
    update: Option<UpdateInfo>,
    apply_error: bool,
}

#[derive(Debug, Clone, Default)]
struct FakeBackend {
    state: Arc<Mutex<BackendState>>,
}

impl FakeBackend {
    fn with_update() -> Self {
        let backend = Self::default();
        backend.state.lock().unwrap().update = Some(update_info());
        backend
    }

    fn set_update(&self, update: Option<UpdateInfo>) {
        self.state.lock().unwrap().update = update;
    }

    fn check_calls(&self) -> usize {
        self.state.lock().unwrap().check_calls
    }

    fn download_calls(&self) -> usize {
        self.state.lock().unwrap().download_calls
    }

    fn apply_calls(&self) -> usize {
        self.state.lock().unwrap().apply_calls
    }

    fn set_apply_error(&self, error: bool) {
        self.state.lock().unwrap().apply_error = error;
    }
}

impl UpdateBackend for FakeBackend {
    fn check(&mut self) -> Result<Option<UpdateInfo>, UpdateError> {
        let mut state = self.state.lock().unwrap();
        state.check_calls += 1;
        Ok(state.update.clone())
    }

    fn download(&mut self, _info: &UpdateInfo) -> Result<PathBuf, UpdateError> {
        self.state.lock().unwrap().download_calls += 1;
        Ok(PathBuf::from("/tmp/vrc-fake-update"))
    }

    fn apply(&mut self, _info: &UpdateInfo, _installer: &Path) -> Result<(), UpdateError> {
        let mut state = self.state.lock().unwrap();
        state.apply_calls += 1;
        if state.apply_error {
            Err(UpdateError::CommandFailed("fake installer failed".into()))
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Default)]
struct EngineState {
    active: bool,
}

#[derive(Debug, Clone, Default)]
struct FakeEngine {
    state: Arc<Mutex<EngineState>>,
}

impl RecordingEngine for FakeEngine {
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError> {
        self.state.lock().unwrap().active = true;
        Ok(RecordingSession {
            path: req.plan.output_dir.join("fake-recording.mp4"),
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
        self.state.lock().unwrap().active = false;
        Ok(FinalizeResult {
            path: PathBuf::new(),
            bytes: 0,
        })
    }

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, SplitError> {
        Err(SplitError::Start(StartError::Other(
            "split is not implemented".into(),
        )))
    }

    fn poll_events(&mut self) -> Vec<vrc_gstpipe::engine::EngineEvent> {
        Vec::new()
    }

    fn is_recording(&self) -> bool {
        self.state.lock().unwrap().active
    }
}

struct TestHarness {
    controller: Controller,
    backend: FakeBackend,
    clock: FakeClock,
    _temp: tempfile::TempDir,
}

impl TestHarness {
    fn new(auto_update: bool) -> Self {
        Self::with_backend(auto_update, FakeBackend::with_update())
    }

    fn with_backend(auto_update: bool, backend: FakeBackend) -> Self {
        vrc_gstpipe::init().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let paths = FakePaths::new(temp.path().to_path_buf());
        let clock = FakeClock::new(Instant::now());

        let mut config = Config::default();
        config.output.encoder = EncoderId::X264;
        config.system.disk_threshold_gb = 1;
        config.system.language = Language::En;
        config.system.auto_update = auto_update;

        let deps = ControllerDeps {
            config,
            paths: Box::new(paths),
            video: Box::new(FakeVideoInput::new()),
            vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
            mic_audio: Box::new(FakeAudioInput::new("mic")),
            engine: Box::new(FakeEngine::default()),
            notifier: Box::new(FakeNotifier::default()),
            osc: Box::new(FakeOsc::default()),
            clock: Box::new(clock.clone()),
            disk: Box::new(FakeDisk::with_gb(10.0)),
            update: Some(Box::new(backend.clone())),
        };

        Self {
            controller: Controller::new(deps),
            backend,
            clock,
            _temp: temp,
        }
    }

    fn start(&mut self) {
        self.controller.handle(Command::Start {
            origin: StartOrigin::Tray,
        });
    }
}

fn notifications(effects: &[SideEffect]) -> Vec<&Notification> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            SideEffect::Notify(notification) => Some(notification),
            _ => None,
        })
        .collect()
}

#[test]
fn update_check_is_reported_and_not_downloaded_automatically() {
    let mut h = TestHarness::new(false);

    let effects = h.controller.handle(Command::CheckUpdate);

    assert!(notifications(&effects).iter().any(|notification| matches!(
        notification,
        Notification::Other(message) if message.contains("0.2.0")
    )));
    assert_eq!(
        h.controller.snapshot().pending_update.as_deref(),
        Some("0.2.0")
    );
    assert_eq!(h.backend.download_calls(), 0);
    assert_eq!(h.backend.apply_calls(), 0);
}

#[test]
fn apply_while_recording_queues_and_applies_after_stop() {
    let mut h = TestHarness::new(false);
    h.controller.handle(Command::CheckUpdate);
    h.start();

    let effects = h.controller.handle(Command::ApplyUpdate);
    assert!(notifications(&effects).iter().any(|notification| matches!(
        notification,
        Notification::Other(message) if message.contains("recording stops")
    )));
    assert_eq!(h.backend.apply_calls(), 0);
    assert_eq!(h.backend.download_calls(), 0);
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    let effects = h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert_eq!(h.backend.download_calls(), 1);
    assert_eq!(h.backend.apply_calls(), 1);
    assert!(effects.contains(&SideEffect::Quit));
    assert!(matches!(h.controller.snapshot().state, State::Idle));
}

#[test]
fn apply_during_recording_defers_the_check_until_stop() {
    let mut h = TestHarness::new(false);
    h.start();

    let effects = h.controller.handle(Command::ApplyUpdate);
    assert_eq!(h.backend.check_calls(), 0);
    assert_eq!(h.backend.apply_calls(), 0);
    assert!(notifications(&effects).iter().any(|notification| matches!(
        notification,
        Notification::Other(message) if message.contains("recording stops")
    )));

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Ui,
    });
    assert_eq!(h.backend.check_calls(), 1);
    assert_eq!(h.backend.apply_calls(), 1);
}

#[test]
fn apply_when_idle_downloads_applies_and_quits() {
    let mut h = TestHarness::new(false);
    h.controller.handle(Command::CheckUpdate);

    let effects = h.controller.handle(Command::ApplyUpdate);

    assert_eq!(h.backend.download_calls(), 1);
    assert_eq!(h.backend.apply_calls(), 1);
    assert!(effects.contains(&SideEffect::Quit));
    assert!(h.controller.snapshot().pending_update.is_none());
}

#[test]
fn auto_check_runs_ten_seconds_after_startup_then_every_24_hours() {
    let mut h = TestHarness::new(true);
    h.clock.advance(Duration::from_secs(9));
    h.controller.handle(Command::Tick);
    assert_eq!(h.backend.check_calls(), 0);

    h.clock.advance(Duration::from_secs(1));
    h.controller.handle(Command::Tick);
    assert_eq!(h.backend.check_calls(), 1);

    h.clock.advance(Duration::from_secs(23 * 60 * 60));
    h.controller.handle(Command::Tick);
    assert_eq!(h.backend.check_calls(), 1);

    h.clock.advance(Duration::from_secs(60 * 60));
    h.controller.handle(Command::Tick);
    assert_eq!(h.backend.check_calls(), 2);
}

#[test]
fn auto_check_is_deferred_while_recording() {
    let mut h = TestHarness::new(true);
    h.start();
    h.clock.advance(Duration::from_secs(11));
    h.controller.handle(Command::Tick);
    assert_eq!(h.backend.check_calls(), 0);

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    h.controller.handle(Command::Tick);
    assert_eq!(h.backend.check_calls(), 1);
}

#[test]
fn auto_check_is_disabled_by_configuration() {
    let mut h = TestHarness::new(false);
    h.clock.advance(Duration::from_secs(48 * 60 * 60));
    h.controller.handle(Command::Tick);
    assert_eq!(h.backend.check_calls(), 0);
}

#[test]
fn failed_apply_keeps_the_update_and_does_not_quit() {
    let mut h = TestHarness::new(false);
    h.controller.handle(Command::CheckUpdate);
    h.backend.set_apply_error(true);

    let effects = h.controller.handle(Command::ApplyUpdate);

    assert_eq!(h.backend.apply_calls(), 1);
    assert!(!effects.contains(&SideEffect::Quit));
    assert!(notifications(&effects).iter().any(|notification| matches!(
        notification,
        Notification::Other(message) if message.contains("fake installer failed")
    )));
    assert_eq!(
        h.controller.snapshot().pending_update.as_deref(),
        Some("0.2.0")
    );
}

#[test]
fn up_to_date_check_is_reported_for_a_manual_request() {
    let mut h = TestHarness::new(false);
    h.backend.set_update(None);

    let effects = h.controller.handle(Command::CheckUpdate);

    assert!(notifications(&effects).iter().any(|notification| matches!(
        notification,
        Notification::Other(message) if message.contains("latest version")
    )));
    assert!(h.controller.snapshot().pending_update.is_none());
}

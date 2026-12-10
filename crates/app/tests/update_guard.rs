// SPDX-License-Identifier: GPL-3.0-or-later

//! Recording guard and update schedule tests. The update backend is a fake:
//! no network, download, package manager, or application restart is used.
//!
//! Update checks and downloads run on a worker thread, so every test that
//! expects a result pumps `Command::Tick` until the worker outcome arrives.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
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
    check_error: bool,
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

    fn set_check_error(&self, error: bool) {
        self.state.lock().unwrap().check_error = error;
    }
}

impl UpdateBackend for FakeBackend {
    fn check(&mut self) -> Result<Option<UpdateInfo>, UpdateError> {
        let mut state = self.state.lock().unwrap();
        state.check_calls += 1;
        if state.check_error {
            Err(UpdateError::Network("fake network failure".into()))
        } else {
            Ok(state.update.clone())
        }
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

/// Backend whose `check` blocks until the test releases it.
struct DelayedBackend {
    started: mpsc::Sender<()>,
    release: Arc<Mutex<mpsc::Receiver<()>>>,
}

impl UpdateBackend for DelayedBackend {
    fn check(&mut self) -> Result<Option<UpdateInfo>, UpdateError> {
        let _ = self.started.send(());
        // A timeout keeps a broken test from leaking the worker forever.
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5));
        Ok(None)
    }

    fn download(&mut self, _info: &UpdateInfo) -> Result<PathBuf, UpdateError> {
        Ok(PathBuf::from("/tmp/vrc-delayed-update"))
    }

    fn apply(&mut self, _info: &UpdateInfo, _installer: &Path) -> Result<(), UpdateError> {
        Ok(())
    }
}

#[derive(Debug, Default)]
struct EngineState {
    active: bool,
    stop_calls: usize,
}

#[derive(Debug, Clone, Default)]
struct FakeEngine {
    state: Arc<Mutex<EngineState>>,
}

impl FakeEngine {
    fn stop_calls(&self) -> usize {
        self.state.lock().unwrap().stop_calls
    }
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
        let mut state = self.state.lock().unwrap();
        state.active = false;
        state.stop_calls += 1;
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
    engine: FakeEngine,
    clock: FakeClock,
    _temp: tempfile::TempDir,
}

impl TestHarness {
    fn new(auto_update: bool) -> Self {
        Self::with_backend(auto_update, FakeBackend::with_update())
    }

    fn with_backend(auto_update: bool, backend: FakeBackend) -> Self {
        let (controller, engine, clock, temp) =
            build_controller(auto_update, Box::new(backend.clone()));
        Self {
            controller,
            backend,
            engine,
            clock,
            _temp: temp,
        }
    }

    fn start(&mut self) {
        self.controller.handle(Command::Start {
            origin: StartOrigin::Tray,
        });
    }

    /// Pump `Tick` until `done` is true or the deadline expires.
    fn pump_until<F>(&mut self, mut done: F) -> Vec<SideEffect>
    where
        F: FnMut(&TestHarness, &[SideEffect]) -> bool,
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut effects = Vec::new();
        loop {
            effects.extend(self.controller.handle(Command::Tick));
            if done(self, &effects) {
                return effects;
            }
            assert!(
                Instant::now() < deadline,
                "the updater worker did not produce the expected result"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn pump_check(&mut self) {
        self.pump_until(|h, _| h.backend.check_calls() >= 1);
    }
}

fn build_controller(
    auto_update: bool,
    update: Box<dyn UpdateBackend>,
) -> (Controller, FakeEngine, FakeClock, tempfile::TempDir) {
    vrc_gstpipe::init().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let paths = FakePaths::new(temp.path().to_path_buf());
    let clock = FakeClock::new(Instant::now());
    let engine = FakeEngine::default();

    let mut config = Config::default();
    config.output.encoder = EncoderId::X264;
    config.system.disk_threshold_gb = 1;
    config.system.language = Language::En;
    config.system.auto_update = auto_update;

    let deps = ControllerDeps {
        config,
        paths: Box::new(paths),
        video: Arc::new(FakeVideoInput::new()),
        vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
        mic_audio: Box::new(FakeAudioInput::new("mic")),
        engine: Box::new(engine.clone()),
        notifier: Box::new(FakeNotifier::default()),
        osc: Box::new(FakeOsc::default()),
        clock: Box::new(clock.clone()),
        disk: Box::new(FakeDisk::with_gb(10.0)),
        update: Some(update),
    };

    (Controller::new(deps), engine, clock, temp)
}

fn delayed_controller(
    auto_update: bool,
) -> (
    Controller,
    FakeEngine,
    FakeClock,
    tempfile::TempDir,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
) {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let backend = DelayedBackend {
        started: started_tx,
        release: Arc::new(Mutex::new(release_rx)),
    };
    let (controller, engine, clock, temp) = build_controller(auto_update, Box::new(backend));
    (controller, engine, clock, temp, started_rx, release_tx)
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

    let effects = {
        h.controller.handle(Command::CheckUpdate);
        h.pump_until(|h, effects| {
            h.backend.check_calls() >= 1
                && notifications(effects).iter().any(|notification| {
                    matches!(
                        notification,
                        Notification::Other(message) if message.contains("0.2.0")
                    )
                })
        })
    };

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
    h.pump_check();
    h.start();

    let effects = h.controller.handle(Command::ApplyUpdate);
    assert!(notifications(&effects).iter().any(|notification| matches!(
        notification,
        Notification::Other(message) if message.contains("recording stops")
    )));
    assert_eq!(h.backend.apply_calls(), 0);
    assert_eq!(h.backend.download_calls(), 0);
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    let stop = h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert_eq!(h.engine.stop_calls(), 1);
    assert!(matches!(h.controller.snapshot().state, State::Idle));

    let effects = h.pump_until(|h, effects| {
        h.backend.apply_calls() == 1 && effects.iter().any(|e| matches!(e, SideEffect::Quit))
    });
    assert!(
        stop.iter()
            .chain(effects.iter())
            .any(|e| matches!(e, SideEffect::Quit)),
        "the queued update must eventually quit for the installer"
    );
    assert_eq!(h.backend.download_calls(), 1);
    assert_eq!(h.backend.apply_calls(), 1);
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
    h.pump_until(|h, _| h.backend.check_calls() == 1 && h.backend.apply_calls() == 1);
}

#[test]
fn apply_when_idle_downloads_applies_and_quits() {
    let mut h = TestHarness::new(false);
    h.controller.handle(Command::CheckUpdate);
    h.pump_check();

    h.controller.handle(Command::ApplyUpdate);
    let effects = h.pump_until(|h, effects| {
        h.backend.apply_calls() == 1 && effects.iter().any(|e| matches!(e, SideEffect::Quit))
    });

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
    h.pump_until(|h, _| h.backend.check_calls() == 1);

    h.clock.advance(Duration::from_secs(23 * 60 * 60));
    h.controller.handle(Command::Tick);
    h.pump_until(|h, _| h.backend.check_calls() == 1);

    h.clock.advance(Duration::from_secs(60 * 60));
    h.controller.handle(Command::Tick);
    h.pump_until(|h, _| h.backend.check_calls() == 2);
}

#[test]
fn auto_check_is_deferred_while_recording() {
    let mut h = TestHarness::new(true);
    h.start();
    h.clock.advance(Duration::from_secs(11));
    h.controller.handle(Command::Tick);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(h.backend.check_calls(), 0);

    h.controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    h.controller.handle(Command::Tick);
    h.pump_until(|h, _| h.backend.check_calls() == 1);
}

#[test]
fn auto_check_is_disabled_by_configuration() {
    let mut h = TestHarness::new(false);
    h.clock.advance(Duration::from_secs(48 * 60 * 60));
    h.controller.handle(Command::Tick);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(h.backend.check_calls(), 0);
}

#[test]
fn failed_apply_keeps_the_update_and_does_not_quit() {
    let mut h = TestHarness::new(false);
    h.controller.handle(Command::CheckUpdate);
    h.pump_check();
    h.backend.set_apply_error(true);

    h.controller.handle(Command::ApplyUpdate);
    let effects = h.pump_until(|h, effects| {
        h.backend.apply_calls() == 1
            && notifications(effects).iter().any(|notification| {
                matches!(
                    notification,
                    Notification::Other(message) if message.contains("fake installer failed")
                )
            })
    });

    assert_eq!(h.backend.apply_calls(), 1);
    assert!(!effects.contains(&SideEffect::Quit));
    assert_eq!(
        h.controller.snapshot().pending_update.as_deref(),
        Some("0.2.0")
    );
}

#[test]
fn up_to_date_check_is_reported_for_a_manual_request() {
    let mut h = TestHarness::new(false);
    h.backend.set_update(None);

    h.controller.handle(Command::CheckUpdate);
    let effects = h.pump_until(|h, effects| {
        h.backend.check_calls() >= 1
            && notifications(effects).iter().any(|notification| {
                matches!(
                    notification,
                    Notification::Other(message) if message.contains("latest version")
                )
            })
    });

    assert!(notifications(&effects).iter().any(|notification| matches!(
        notification,
        Notification::Other(message) if message.contains("latest version")
    )));
    assert!(h.controller.snapshot().pending_update.is_none());
}

#[test]
fn a_failed_check_clears_a_stale_pending_update() {
    let mut h = TestHarness::new(false);
    h.controller.handle(Command::CheckUpdate);
    h.pump_check();
    assert!(h.controller.snapshot().pending_update.is_some());

    h.backend.set_check_error(true);
    h.controller.handle(Command::CheckUpdate);
    h.pump_until(|h, _| {
        h.backend.check_calls() >= 2 && h.controller.snapshot().pending_update.is_none()
    });
}

#[test]
fn stop_is_handled_while_a_check_is_in_flight() {
    let (mut controller, engine, _clock, _temp, started, release) = delayed_controller(false);
    controller.handle(Command::Start {
        origin: StartOrigin::Tray,
    });
    controller.handle(Command::CheckUpdate);
    started
        .recv_timeout(Duration::from_secs(2))
        .expect("the delayed check must start");

    let began = Instant::now();
    let effects = controller.handle(Command::Stop {
        origin: StopOrigin::Tray,
    });
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "Stop must not wait for the network check"
    );
    assert!(matches!(controller.snapshot().state, State::Idle));
    assert_eq!(engine.stop_calls(), 1);
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, SideEffect::OscRecord(_)))
    );

    release.send(()).unwrap();
}

#[test]
fn quit_is_handled_while_a_check_is_in_flight() {
    let (mut controller, _engine, _clock, _temp, started, release) = delayed_controller(false);
    controller.handle(Command::CheckUpdate);
    started
        .recv_timeout(Duration::from_secs(2))
        .expect("the delayed check must start");

    let began = Instant::now();
    let effects = controller.handle(Command::Quit);
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "Quit must not wait for the network check"
    );
    assert!(effects.contains(&SideEffect::Quit));

    release.send(()).unwrap();
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! In-process daemon harness with fake platform services and real local IPC.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use semver::Version;
use vrc_app::daemon::settings_launcher::SettingsLauncher;
use vrc_app::daemon::{DaemonParts, placeholder_settings_launcher};
use vrc_app::update::{GuiRegistry, UpdateBackend};
use vrc_core::config::{Config, Language};
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::i18n::I18n;
use vrc_core::state::{RecordingSession, ResolvedPath, State, StopReason};
use vrc_diagnostics::Diagnostics;
use vrc_gstpipe::engine::{EngineEvent, FinalizeResult, RecordingEngine, SplitError, StartRequest};
use vrc_ipc::{
    ClientKind, ClientRequest, CommandError, CommandOutcome, DaemonCommand, FrameConnection,
    FrameListener, PROTOCOL_VERSION, ServerFrame, StateFrame, daemon_endpoint,
};
use vrc_osc::OscEvent;
use vrc_platform::audio::Notification;
use vrc_platform::tray::TrayCommand;
use vrc_test_support::fake::{
    FakeAudioInput, FakeClock, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};
use vrc_updater::{UpdateAsset, UpdateError, UpdateInfo};

#[derive(Clone, Default)]
struct TestUpdateBackend {
    inner: Arc<Mutex<TestUpdateState>>,
}

#[derive(Default)]
struct TestUpdateState {
    check_calls: usize,
    apply_calls: usize,
    available: bool,
}

fn available_update() -> UpdateInfo {
    UpdateInfo {
        version: Version::new(0, 9, 0),
        notes: std::collections::BTreeMap::new(),
        asset: UpdateAsset {
            url: "https://example/update".to_owned(),
            sha256: "00".repeat(32),
            size: 1,
        },
        manifest_bytes: b"{}".to_vec(),
    }
}

impl UpdateBackend for TestUpdateBackend {
    fn check(&mut self) -> Result<Option<UpdateInfo>, UpdateError> {
        let mut state = self.inner.lock().unwrap();
        state.check_calls += 1;
        Ok(state.available.then(available_update))
    }

    fn download(&mut self, _info: &UpdateInfo) -> Result<PathBuf, UpdateError> {
        Ok(PathBuf::from("/tmp/vrc-test-update"))
    }

    fn apply(&mut self, _info: &UpdateInfo, _installer: &Path) -> Result<(), UpdateError> {
        self.inner.lock().unwrap().apply_calls += 1;
        Ok(())
    }
}

#[derive(Debug, Default)]
struct EngineState {
    start_calls: usize,
    stop_calls: usize,
    last_stop_reason: Option<StopReason>,
    recording: bool,
}

#[derive(Debug, Clone, Default)]
struct FakeEngine {
    state: Arc<Mutex<EngineState>>,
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
}

impl RecordingEngine for FakeEngine {
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError> {
        let mut state = self.state.lock().unwrap();
        state.start_calls += 1;
        state.recording = true;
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

    fn stop(&mut self, reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        let mut state = self.state.lock().unwrap();
        state.stop_calls += 1;
        state.last_stop_reason = Some(reason);
        state.recording = false;
        Ok(FinalizeResult {
            path: PathBuf::from("fake-recording.mp4"),
            bytes: 4096,
        })
    }

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, SplitError> {
        Err(SplitError::Start(StartError::Other(
            "FakeEngine does not implement split".into(),
        )))
    }

    fn poll_events(&mut self) -> Vec<EngineEvent> {
        Vec::new()
    }

    fn is_recording(&self) -> bool {
        self.state.lock().unwrap().recording
    }
}

struct FailingLauncher {
    message: String,
    called: Arc<AtomicBool>,
}

impl SettingsLauncher for FailingLauncher {
    fn open_settings(&self) -> Result<(), String> {
        self.called.store(true, Ordering::SeqCst);
        Err(self.message.clone())
    }
}

struct BlockingLauncher {
    started: Arc<AtomicBool>,
    release: Receiver<()>,
}

impl SettingsLauncher for BlockingLauncher {
    fn open_settings(&self) -> Result<(), String> {
        self.started.store(true, Ordering::SeqCst);
        let _ = self.release.recv();
        Ok(())
    }
}

struct Harness {
    _temp: tempfile::TempDir,
    root: PathBuf,
    endpoint: PathBuf,
    join: Option<JoinHandle<ExitCode>>,
    tray_tx: Sender<TrayCommand>,
    osc_tx: Sender<OscEvent>,
    diagnostics: Arc<Diagnostics>,
    notifier: FakeNotifier,
    engine: FakeEngine,
    i18n: Arc<RwLock<I18n>>,
    gui_registry: GuiRegistry,
    config: Config,
}

impl Harness {
    fn new() -> Self {
        Self::with_launcher(placeholder_settings_launcher(), true)
    }

    fn with_launcher(launcher: Arc<dyn SettingsLauncher>, write_config: bool) -> Self {
        Self::build(launcher, write_config, None)
    }

    fn with_update_backend(backend: Box<dyn UpdateBackend>) -> Self {
        Self::build(placeholder_settings_launcher(), true, Some(backend))
    }

    fn build(
        launcher: Arc<dyn SettingsLauncher>,
        write_config: bool,
        update: Option<Box<dyn UpdateBackend>>,
    ) -> Self {
        vrc_gstpipe::init().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let config = base_config(&root);
        let runtime_dir = root.join("runtime");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        if write_config {
            config
                .save_atomic(&root.join("config").join("config.toml"))
                .unwrap();
        }

        let endpoint = daemon_endpoint(&runtime_dir);
        let listener = FrameListener::bind(&endpoint).unwrap();
        let diagnostics = Arc::new(Diagnostics::new(10_000));
        let i18n = Arc::new(RwLock::new(I18n::new(Language::En)));
        let notifier = FakeNotifier::default();
        let engine = FakeEngine::default();
        let video = FakeVideoInput::new();

        let gui_registry = GuiRegistry::new();
        let deps = vrc_app::controller::ControllerDeps {
            config: config.clone(),
            paths: Box::new(FakePaths::new(root.clone())),
            video: Arc::new(video),
            vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
            mic_audio: Box::new(FakeAudioInput::new("mic")),
            engine: Box::new(engine.clone()),
            notifier: Box::new(FakeNotifier::default()),
            osc: Box::new(FakeOsc::default()),
            clock: Box::new(FakeClock::new(Instant::now())),
            disk: Box::new(FakeDisk::with_gb(10.0)),
            update,
        };

        let (tray_tx, tray_rx) = unbounded();
        let (osc_tx, osc_rx) = unbounded();
        let parts = DaemonParts {
            controller_deps: deps,
            paths: Box::new(FakePaths::new(root.clone())),
            diagnostics: diagnostics.clone(),
            i18n: i18n.clone(),
            tray: None,
            tray_rx,
            notifier: Some(Arc::new(notifier.clone())),
            autostart: None,
            settings_launcher: launcher,
            listener: Some(listener),
            osc_service: None,
            osc_tx: osc_tx.clone(),
            osc_rx,
            osc_startup_error: None,
            install_signal_handlers: false,
            gui_registry: gui_registry.clone(),
        };

        let join = thread::Builder::new()
            .name("daemon-runtime-test".to_owned())
            .spawn(move || vrc_app::daemon::run(parts))
            .unwrap();

        Self {
            _temp: temp,
            root,
            endpoint,
            join: Some(join),
            tray_tx,
            osc_tx,
            diagnostics,
            notifier,
            engine,
            i18n,
            gui_registry,
            config,
        }
    }

    fn config_path(&self) -> PathBuf {
        self.root.join("config").join("config.toml")
    }

    fn connect(&self, pid: u32) -> Client {
        Client::connect(&self.endpoint, pid)
    }

    fn wait_finished(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while let Some(join) = &self.join {
            if join.is_finished() {
                let join = self.join.take().unwrap();
                let _ = join.join();
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
        true
    }

    fn shutdown(mut self) {
        if let Some(client) = try_connect_client(&self.endpoint, 1) {
            let mut client = client;
            client.send_command(999, DaemonCommand::Quit);
        }
        if !self.wait_finished(Duration::from_secs(3)) {
            panic!("daemon runtime did not stop during test cleanup");
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(join) = &self.join {
            if !join.is_finished() {
                if let Some(mut client) = try_connect_any(&self.endpoint) {
                    client.send_command(998, DaemonCommand::Quit);
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                while !join.is_finished() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
            }
            if join.is_finished() {
                if let Some(join) = self.join.take() {
                    let _ = join.join();
                }
            }
        }
    }
}

fn base_config(root: &Path) -> Config {
    let mut config = Config::default();
    config.output.dir = root.join("out").display().to_string();
    config.output.encoder = vrc_core::config::EncoderId::X264;
    config.system.disk_threshold_gb = 1;
    config.system.auto_update = false;
    config.system.autostart = false;
    config.osc.enabled = false;
    config.system.language = Language::En;
    config
}

struct Client {
    connection: FrameConnection,
}

impl Client {
    fn connect(endpoint: &Path, pid: u32) -> Self {
        let mut connection = FrameConnection::connect(endpoint, Duration::from_secs(2)).unwrap();
        connection
            .send(
                &serde_json::to_vec(&ClientRequest::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    kind: ClientKind::SettingsGui,
                    pid,
                })
                .unwrap(),
            )
            .unwrap();
        match recv_frame(&mut connection, Duration::from_secs(2)) {
            ServerFrame::Hello {
                protocol_version, ..
            } => assert_eq!(protocol_version, PROTOCOL_VERSION),
            other => panic!("expected Hello, got {other:?}"),
        }
        Self { connection }
    }

    fn send_request(&mut self, request: &ClientRequest) {
        self.connection
            .send(&serde_json::to_vec(request).unwrap())
            .unwrap();
    }

    fn send_command(&mut self, request_id: u64, command: DaemonCommand) {
        self.send_request(&ClientRequest::Command {
            request_id,
            command,
        });
    }

    fn recv(&mut self, timeout: Duration) -> ServerFrame {
        recv_frame(&mut self.connection, timeout)
    }

    fn recv_state_where(
        &mut self,
        timeout: Duration,
        predicate: impl Fn(&StateFrame) -> bool,
    ) -> StateFrame {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for matching State");
            match self.recv(remaining) {
                ServerFrame::State(state) if predicate(&state) => return *state,
                _ => {}
            }
        }
    }

    fn recv_initial_state(&mut self) -> StateFrame {
        match self.recv(Duration::from_secs(2)) {
            ServerFrame::State(state) => *state,
            other => panic!("expected initial State, got {other:?}"),
        }
    }
}

fn recv_frame(connection: &mut FrameConnection, timeout: Duration) -> ServerFrame {
    let payload = connection.recv(timeout).unwrap();
    serde_json::from_slice(&payload).unwrap()
}

fn try_connect_client(endpoint: &Path, pid: u32) -> Option<Client> {
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if let Ok(mut connection) = FrameConnection::connect(endpoint, Duration::from_millis(100)) {
            let hello = serde_json::to_vec(&ClientRequest::Hello {
                protocol_version: PROTOCOL_VERSION,
                kind: ClientKind::SettingsGui,
                pid,
            })
            .unwrap();
            if connection.send(&hello).is_ok() {
                if let Ok(payload) = connection.recv(Duration::from_millis(500)) {
                    if let Ok(ServerFrame::Hello { .. }) = serde_json::from_slice(&payload) {
                        return Some(Client { connection });
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

fn try_connect_any(endpoint: &Path) -> Option<Client> {
    try_connect_client(endpoint, 997)
}

fn wait_for_notification(
    notifier: &FakeNotifier,
    timeout: Duration,
    predicate: impl Fn(&Notification) -> bool,
) -> Notification {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = notifier.notifications().into_iter().find(|n| predicate(n)) {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for notification"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn daemon_publishes_initial_state_and_handles_start_stop_over_ipc() {
    let h = Harness::new();
    let mut client = h.connect(101);
    let initial = client.recv_initial_state();
    assert_eq!(initial.snapshot.state, State::Idle);
    assert_eq!(initial.config, h.config);
    assert_eq!(initial.config_revision, 0);

    client.send_command(1, DaemonCommand::Start);
    let recording = client.recv_state_where(Duration::from_secs(2), |state| {
        state.snapshot.state.is_recording()
    });
    assert!(matches!(recording.snapshot.state, State::Recording(_)));
    assert_eq!(h.engine.start_calls(), 1);

    client.send_command(2, DaemonCommand::Stop);
    let idle = client.recv_state_where(Duration::from_secs(2), |state| {
        matches!(state.snapshot.state, State::Idle)
    });
    assert!(!idle.snapshot.state.is_recording());
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::User));
    h.shutdown();
}

#[test]
fn client_save_succeeds_only_after_reload_and_revision_publish() {
    let h = Harness::new();
    let mut first = h.connect(201);
    let _ = first.recv_initial_state();
    let mut second = h.connect(202);
    let _ = second.recv_initial_state();

    let mut saved = h.config.clone();
    saved.output.dir = h.root.join("out-saved").display().to_string();
    saved.system.language = Language::Ja;
    first.send_command(
        10,
        DaemonCommand::SaveConfig {
            config: saved.clone(),
        },
    );

    let mut saw_state_before_response = false;
    let response = loop {
        let frame = first.recv(Duration::from_secs(2));
        match frame {
            ServerFrame::State(state) => {
                if state.config_revision == 1 {
                    assert_eq!(state.config.output.dir, saved.output.dir);
                    assert_eq!(state.config.system.language, Language::Ja);
                    saw_state_before_response = true;
                }
            }
            ServerFrame::Response {
                request_id: 10,
                result,
            } => {
                break result;
            }
            _ => {}
        }
    };
    assert!(
        saw_state_before_response,
        "the new state must be broadcast before the save acknowledgement"
    );
    assert_eq!(response, Ok(CommandOutcome::ConfigSaved { revision: 1 }));

    let second_state = second.recv_state_where(Duration::from_secs(2), |state| {
        state.config_revision == 1 && state.config == saved
    });
    assert_eq!(second_state.config, saved);
    assert_eq!(h.i18n.read().unwrap().language(), Language::Ja);
    let persisted = Config::load(&h.config_path()).unwrap();
    assert_eq!(persisted, saved);
    h.shutdown();
}

#[test]
fn client_save_rejected_or_write_failed_leaves_config_and_revision_unchanged() {
    let h = Harness::new();
    let mut client = h.connect(203);
    let initial = client.recv_initial_state();

    let mut invalid = h.config.clone();
    invalid.osc.listen_port = 0;
    client.send_command(11, DaemonCommand::SaveConfig { config: invalid });
    let response = loop {
        if let ServerFrame::Response {
            request_id: 11,
            result,
        } = client.recv(Duration::from_secs(2))
        {
            break result;
        }
    };
    match response {
        Err(CommandError::InvalidConfig(errors)) => {
            assert!(errors.iter().any(|e| e.field == "osc.listen_port"));
        }
        other => panic!("expected validation rejection, got {other:?}"),
    }

    let mut valid = h.config.clone();
    valid.system.language = Language::Ja;
    let config_file = h.config_path();
    #[cfg(unix)]
    let config_dir = config_file.parent().unwrap().to_path_buf();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    #[cfg(windows)]
    {
        let mut perms = std::fs::metadata(&config_file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&config_file, perms).unwrap();
    }
    client.send_command(12, DaemonCommand::SaveConfig { config: valid });
    let response = loop {
        if let ServerFrame::Response {
            request_id: 12,
            result,
        } = client.recv(Duration::from_secs(2))
        {
            break result;
        }
    };
    match response {
        Err(CommandError::SaveFailed(message)) => assert!(!message.is_empty()),
        other => panic!("expected save failure, got {other:?}"),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    {
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut perms = std::fs::metadata(&config_file).unwrap().permissions();
            perms.set_readonly(false);
            std::fs::set_permissions(&config_file, perms).unwrap();
        }
    }

    // The daemon state was never advanced by either failed save.
    let state = client.recv_state_where(Duration::from_secs(2), |state| {
        state.config_revision == initial.config_revision
    });
    assert_eq!(state.config, initial.config);
    assert_eq!(state.config_revision, 0);
    h.shutdown();
}

#[test]
fn osc_config_change_increments_revision_and_broadcasts_to_clients() {
    let h = Harness::new();
    let mut client = h.connect(204);
    let initial = client.recv_initial_state();
    assert_eq!(initial.config_revision, 0);

    h.osc_tx
        .send(OscEvent::ImmediateMode(true))
        .expect("OSC bridge is running");

    let changed =
        client.recv_state_where(Duration::from_secs(2), |state| state.config_revision == 1);
    assert!(changed.config.system.immediate_mode);
    assert_eq!(changed.config_revision, 1);
    assert!(
        Config::load(&h.config_path())
            .unwrap()
            .system
            .immediate_mode
    );
    h.shutdown();
}

#[test]
fn first_settings_gui_connection_writes_defaults_once_if_config_missing() {
    let h = Harness::with_launcher(placeholder_settings_launcher(), false);
    assert!(!h.config_path().exists());
    let mut first = h.connect(205);
    let initial = first.recv_initial_state();
    assert_eq!(initial.config_revision, 1);
    assert_eq!(initial.config.output.dir, h.config.output.dir);
    assert!(h.config_path().exists());
    let written = Config::load(&h.config_path()).unwrap();
    assert_eq!(written.output.dir, h.config.output.dir);

    let mut custom = h.config.clone();
    custom.output.dir = h.root.join("out-custom").display().to_string();
    first.send_command(
        20,
        DaemonCommand::SaveConfig {
            config: custom.clone(),
        },
    );
    let response = loop {
        if let ServerFrame::Response {
            request_id: 20,
            result,
        } = first.recv(Duration::from_secs(2))
        {
            break result;
        }
    };
    assert_eq!(response, Ok(CommandOutcome::ConfigSaved { revision: 2 }));
    drop(first);

    let mut second = h.connect(206);
    let state = second.recv_initial_state();
    assert_eq!(state.config_revision, 2);
    assert_eq!(state.config.output.dir, custom.output.dir);
    assert_eq!(
        Config::load(&h.config_path()).unwrap().output.dir,
        custom.output.dir
    );
    h.shutdown();
}

#[test]
fn first_run_config_write_failure_notifies_without_blocking_connection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let config = base_config(&root);
    let runtime_dir = root.join("runtime");
    std::fs::create_dir_all(&runtime_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // A regular file at the config directory path makes create_dir_all fail.
    std::fs::write(root.join("config"), b"not a directory").unwrap();

    let endpoint = daemon_endpoint(&runtime_dir);
    let listener = FrameListener::bind(&endpoint).unwrap();
    let diagnostics = Arc::new(Diagnostics::new(100));
    let i18n = Arc::new(RwLock::new(I18n::new(Language::En)));
    let notifier = FakeNotifier::default();
    let engine = FakeEngine::default();
    let deps = vrc_app::controller::ControllerDeps {
        config,
        paths: Box::new(FakePaths::new(root.clone())),
        video: Arc::new(FakeVideoInput::new()),
        vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
        mic_audio: Box::new(FakeAudioInput::new("mic")),
        engine: Box::new(engine.clone()),
        notifier: Box::new(FakeNotifier::default()),
        osc: Box::new(FakeOsc::default()),
        clock: Box::new(FakeClock::new(Instant::now())),
        disk: Box::new(FakeDisk::with_gb(10.0)),
        update: None,
    };
    let (tray_tx, tray_rx) = unbounded();
    let (osc_tx, osc_rx) = unbounded();
    let parts = DaemonParts {
        controller_deps: deps,
        paths: Box::new(FakePaths::new(root)),
        diagnostics,
        i18n,
        tray: None,
        tray_rx,
        notifier: Some(Arc::new(notifier.clone())),
        autostart: None,
        settings_launcher: placeholder_settings_launcher(),
        listener: Some(listener),
        osc_service: None,
        osc_tx,
        osc_rx,
        osc_startup_error: None,
        install_signal_handlers: false,
        gui_registry: vrc_app::update::GuiRegistry::default(),
    };
    let join = thread::spawn(move || vrc_app::daemon::run(parts));
    let mut client = Client::connect(&endpoint, 207);
    let state = client.recv_initial_state();
    assert_eq!(state.config_revision, 0);
    wait_for_notification(
        &notifier,
        Duration::from_secs(2),
        |notification| matches!(notification, Notification::Other(message) if message.contains("initial config")),
    );
    client.send_command(99, DaemonCommand::Quit);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !join.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(join.is_finished(), "daemon exited after write failure");
    let _ = join.join();
    let _ = tray_tx;
}

#[test]
fn diagnostics_request_is_chunked_through_ipc_and_reassembles() {
    let h = Harness::new();
    let mut client = h.connect(208);
    let _ = client.recv_initial_state();
    for index in 0..8000 {
        h.diagnostics.push(
            log::Level::Info,
            "ipc-test",
            format!("日本語の診断行 {index} 🙂 {}", "x".repeat(120)),
        );
    }
    let expected = h.diagnostics.snapshot();
    assert!(expected.len() > 600 * 1024);

    client.send_request(&ClientRequest::GetDiagnostics { request_id: 44 });
    let mut assembled = String::new();
    let mut chunks = 0usize;
    let mut last_seq = None;
    loop {
        if let ServerFrame::DiagnosticsChunk {
            request_id: 44,
            seq,
            final_chunk,
            text,
        } = client.recv(Duration::from_secs(5))
        {
            if let Some(previous) = last_seq {
                assert_eq!(seq, previous + 1);
            }
            last_seq = Some(seq);
            chunks += 1;
            assembled.push_str(&text);
            if final_chunk {
                break;
            }
        }
    }
    assert!(chunks >= 2, "large diagnostics must be split into chunks");
    assert_eq!(assembled, expected);
    h.shutdown();
}

#[test]
fn tray_settings_launch_failure_or_hang_does_not_block_recording() {
    let called = Arc::new(AtomicBool::new(false));
    let failing = Arc::new(FailingLauncher {
        message: "no display".to_owned(),
        called: called.clone(),
    });
    let h = Harness::with_launcher(failing, true);
    let mut client = h.connect(209);
    let _ = client.recv_initial_state();

    h.tray_tx.send(TrayCommand::OpenSettings).unwrap();
    wait_for_notification(
        &h.notifier,
        Duration::from_secs(2),
        |notification| matches!(notification, Notification::Other(message) if message.contains("no display")),
    );
    assert!(called.load(Ordering::SeqCst));

    client.send_command(1, DaemonCommand::Start);
    let _ = client.recv_state_where(Duration::from_secs(2), |state| {
        state.snapshot.state.is_recording()
    });
    client.send_command(2, DaemonCommand::Stop);
    let _ = client.recv_state_where(Duration::from_secs(2), |state| {
        matches!(state.snapshot.state, State::Idle)
    });
    assert_eq!(h.engine.stop_calls(), 1);
    h.shutdown();

    let started = Arc::new(AtomicBool::new(false));
    let (release_tx, release_rx) = unbounded();
    let blocking = Arc::new(BlockingLauncher {
        started: started.clone(),
        release: release_rx,
    });
    let h2 = Harness::with_launcher(blocking, true);
    let mut client2 = h2.connect(210);
    let _ = client2.recv_initial_state();
    h2.tray_tx.send(TrayCommand::OpenSettings).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !started.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(started.load(Ordering::SeqCst), "launcher was not invoked");

    client2.send_command(3, DaemonCommand::Start);
    let _ = client2.recv_state_where(Duration::from_secs(2), |state| {
        state.snapshot.state.is_recording()
    });
    client2.send_command(4, DaemonCommand::Stop);
    let _ = client2.recv_state_where(Duration::from_secs(2), |state| {
        matches!(state.snapshot.state, State::Idle)
    });
    let _ = release_tx.send(());
    h2.shutdown();
}

#[test]
fn quit_while_stalled_client_connected_finalizes_and_exits_within_bound() {
    let mut h = Harness::new();
    let mut stalled = h.connect(300);
    let _ = stalled.recv_initial_state();
    // `stalled` intentionally stops reading now.

    let mut control = h.connect(301);
    let _ = control.recv_initial_state();
    control.send_command(1, DaemonCommand::Start);
    let _ = control.recv_state_where(Duration::from_secs(2), |state| {
        state.snapshot.state.is_recording()
    });

    let started = Instant::now();
    control.send_command(2, DaemonCommand::Quit);
    assert!(
        h.wait_finished(Duration::from_secs(2)),
        "daemon did not exit within bound with a stalled GUI client"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::AppExit));
    drop(stalled);
    drop(control);
}

#[test]
fn protocol_mismatch_and_malformed_client_do_not_affect_recording() {
    let h = Harness::new();
    let mut good = h.connect(302);
    let _ = good.recv_initial_state();
    good.send_command(1, DaemonCommand::Start);
    let _ = good.recv_state_where(Duration::from_secs(2), |state| {
        state.snapshot.state.is_recording()
    });

    let mut wrong = FrameConnection::connect(&h.endpoint, Duration::from_secs(2)).unwrap();
    wrong
        .send(
            &serde_json::to_vec(&ClientRequest::Hello {
                protocol_version: PROTOCOL_VERSION + 1,
                kind: ClientKind::SettingsGui,
                pid: 303,
            })
            .unwrap(),
        )
        .unwrap();
    match recv_frame(&mut wrong, Duration::from_secs(2)) {
        ServerFrame::HelloRejected { reason } => assert!(reason.contains("version")),
        other => panic!("expected HelloRejected, got {other:?}"),
    }

    // A malformed client sends a zero-length frame and is closed without
    // affecting the active recording.
    #[cfg(unix)]
    let malformed = {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        let mut stream = UnixStream::connect(&h.endpoint).unwrap();
        stream.write_all(&[0, 0, 0, 0]).unwrap();
        stream
    };
    #[cfg(windows)]
    let malformed = {
        use std::fs::OpenOptions;
        use std::io::Write;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&h.endpoint)
            .unwrap();
        file.write_all(&[0, 0, 0, 0]).unwrap();
        file
    };

    good.send_command(2, DaemonCommand::Stop);
    let _ = good.recv_state_where(Duration::from_secs(2), |state| {
        matches!(state.snapshot.state, State::Idle)
    });
    assert_eq!(h.engine.stop_calls(), 1);
    drop(malformed);
    drop(wrong);
    h.shutdown();
}

#[test]
fn tray_quit_requests_controller_quit_once_and_no_window_close_is_needed() {
    let mut h = Harness::new();
    let mut client = h.connect(304);
    let _ = client.recv_initial_state();
    client.send_command(1, DaemonCommand::Start);
    let _ = client.recv_state_where(Duration::from_secs(2), |state| {
        state.snapshot.state.is_recording()
    });

    h.tray_tx.send(TrayCommand::Quit).unwrap();
    assert!(h.wait_finished(Duration::from_secs(2)));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::AppExit));
    drop(client);
}

#[test]
fn gui_registry_tracks_accepted_and_disconnected_gui_pids() {
    let h = Harness::new();
    let client = h.connect(400);
    let deadline = Instant::now() + Duration::from_secs(2);
    while h.gui_registry.snapshot() != vec![400] && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(h.gui_registry.snapshot(), vec![400]);
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !h.gui_registry.snapshot().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(h.gui_registry.snapshot().is_empty());
    h.shutdown();
}

#[test]
fn update_apply_success_shutdowns_gui_and_exits_daemon() {
    let backend = TestUpdateBackend::default();
    backend.inner.lock().unwrap().available = true;
    let backend_handle = backend.clone();
    let mut h = Harness::with_update_backend(Box::new(backend));
    let mut client = h.connect(401);
    let _ = client.recv_initial_state();
    client.send_command(1, DaemonCommand::CheckUpdate);
    let _ = client.recv_state_where(Duration::from_secs(2), |state| {
        state.snapshot.pending_update.as_deref() == Some("0.9.0")
    });
    assert_eq!(backend_handle.inner.lock().unwrap().check_calls, 1);

    client.send_command(2, DaemonCommand::ApplyUpdate);
    let mut saw_shutdown = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if client.recv(remaining) == ServerFrame::Shutdown {
            saw_shutdown = true;
            break;
        }
    }
    assert!(
        saw_shutdown,
        "GUI must receive Shutdown after an applied update"
    );
    assert!(h.wait_finished(Duration::from_secs(3)));
    assert_eq!(backend_handle.inner.lock().unwrap().apply_calls, 1);
}

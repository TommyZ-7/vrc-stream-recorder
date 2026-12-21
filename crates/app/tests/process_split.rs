// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(feature = "test-source")]

//! Real-process daemon/GUI isolation tests, gated on the test-source build.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use vrc_core::config::{Config, EncoderId, Fps, Language, ResolutionCap};
use vrc_core::state::State;
use vrc_ipc::{
    ClientKind, ClientRequest, CommandOutcome, DaemonCommand, FrameConnection, PROTOCOL_VERSION,
    ServerFrame, StateFrame, daemon_endpoint_with_scope,
};

const BIN: &str = env!("CARGO_BIN_EXE_vrc-stream-recorder");
const STUB: &str = env!("CARGO_BIN_EXE_vrc-gui-stub");

static SCOPE_COUNTER: AtomicU64 = AtomicU64::new(1);

struct IsolatedEnv {
    _temp: tempfile::TempDir,
    root: PathBuf,
    runtime_dir: PathBuf,
    endpoint: PathBuf,
    scope: String,
    config_file: PathBuf,
    output_dir: PathBuf,
}

impl IsolatedEnv {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let runtime_dir = root.join("run");
        let config_home = root.join("config");
        let cache_home = root.join("cache");
        let videos_home = root.join("videos");
        let home = root.join("home");
        let output_dir = root.join("out");
        for dir in [&runtime_dir, &home, &output_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        #[cfg(windows)]
        let config_file = config_home.join("VRCStreamRecorder").join("config.toml");
        #[cfg(not(windows))]
        let config_file = config_home.join("vrc-stream-recorder").join("config.toml");
        let mut config = Config::default();
        config.output.dir = output_dir.display().to_string();
        config.output.encoder = EncoderId::X264;
        config.output.fps = Fps::Fps30;
        config.output.resolution_cap = ResolutionCap::P720;
        config.system.disk_threshold_gb = 1;
        config.system.autostart = false;
        config.system.auto_update = false;
        config.system.language = Language::En;
        config.osc.enabled = false;
        config.save_atomic(&config_file).unwrap();
        let _ = (config_home, cache_home, videos_home, home);
        let scope = format!(
            "{}:{}:{}:{}",
            std::process::id(),
            SCOPE_COUNTER.fetch_add(1, Ordering::SeqCst),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            output_dir.display()
        );
        let endpoint = daemon_endpoint_with_scope(&runtime_dir, &scope);
        Self {
            _temp: temp,
            root,
            runtime_dir,
            endpoint,
            scope,
            config_file,
            output_dir,
        }
    }

    fn configure(&self, command: &mut Command) {
        let root = &self.root;
        command
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_VIDEOS_DIR", root.join("videos"))
            .env("HOME", root.join("home"))
            .env("VRC_IPC_TEST_ENDPOINT_SCOPE", &self.scope)
            .env("VRC_TEST_SKIP_WINDOWS_GATE", "1")
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        #[cfg(windows)]
        {
            command
                .env("APPDATA", root.join("config"))
                .env("LOCALAPPDATA", root.join("cache"))
                .env("USERPROFILE", root.join("home"));
        }
    }

    fn daemon_endpoint(&self) -> PathBuf {
        self.endpoint.clone()
    }

    fn spawn_daemon(&self) -> RunningDaemon {
        let mut command = Command::new(BIN);
        command
            .args(["--daemon", "--test-source"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        self.configure(&mut command);
        let child = command.spawn().expect("failed to spawn daemon binary");
        RunningDaemon { child }
    }

    fn output_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(&self.output_dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "mp4"))
            .collect();
        files.sort();
        files
    }
}

struct RunningDaemon {
    child: Child,
}

impl RunningDaemon {
    fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct ChildGuard(Child);

impl ChildGuard {
    fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct DClient {
    conn: FrameConnection,
    next_id: u64,
}

impl DClient {
    fn connect(endpoint: &Path) -> Self {
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            match FrameConnection::connect(endpoint, Duration::from_millis(100)) {
                Ok(mut conn) => {
                    let hello = ClientRequest::Hello {
                        protocol_version: PROTOCOL_VERSION,
                        kind: ClientKind::SettingsGui,
                        pid: std::process::id(),
                    };
                    conn.send(&serde_json::to_vec(&hello).unwrap()).unwrap();
                    let payload = conn.recv(Duration::from_secs(3)).unwrap();
                    match serde_json::from_slice::<ServerFrame>(&payload).unwrap() {
                        ServerFrame::Hello { .. } => {
                            return Self { conn, next_id: 1 };
                        }
                        other => panic!("unexpected handshake frame {other:?}"),
                    }
                }
                Err(_) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(err) => panic!("daemon endpoint not ready: {err}"),
            }
        }
    }

    fn send_command(&mut self, command: DaemonCommand) -> u64 {
        let request_id = self.next_id;
        self.next_id += 1;
        let request = ClientRequest::Command {
            request_id,
            command,
        };
        self.conn
            .send(&serde_json::to_vec(&request).unwrap())
            .unwrap();
        request_id
    }

    fn recv(&mut self, timeout: Duration) -> ServerFrame {
        let payload = self.conn.recv(timeout).unwrap();
        serde_json::from_slice(&payload).unwrap()
    }

    fn wait_state(
        &mut self,
        timeout: Duration,
        predicate: impl Fn(&StateFrame) -> bool,
    ) -> StateFrame {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for daemon state");
            match self.recv(remaining) {
                ServerFrame::State(state) if predicate(&state) => return *state,
                _ => {}
            }
        }
    }

    fn wait_response(
        &mut self,
        request_id: u64,
        timeout: Duration,
    ) -> Result<CommandOutcome, vrc_ipc::CommandError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for command response"
            );
            if let ServerFrame::Response {
                request_id: got,
                result,
            } = self.recv(remaining)
            {
                if got == request_id {
                    return result;
                }
            }
        }
    }

    fn wait_initial_state(&mut self) -> StateFrame {
        self.wait_state(Duration::from_secs(3), |_| true)
    }

    fn start_recording(&mut self) {
        self.send_command(DaemonCommand::Start);
        let state = self.wait_state(Duration::from_secs(15), |state| {
            state.snapshot.state.is_recording()
        });
        assert!(matches!(state.snapshot.state, State::Recording(_)));
    }

    fn stop_recording(&mut self) {
        self.send_command(DaemonCommand::Stop);
        let state = self.wait_state(Duration::from_secs(15), |state| {
            matches!(state.snapshot.state, State::Idle)
        });
        assert_eq!(state.snapshot.state, State::Idle);
    }

    fn quit(&mut self) {
        let _ = self.send_command(DaemonCommand::Quit);
    }
}

fn spawn_stub(env: &IsolatedEnv, mode: &str, ready: Option<&Path>) -> ChildGuard {
    let mut command = Command::new(STUB);
    command
        .arg("--endpoint")
        .arg(env.daemon_endpoint())
        .arg(mode)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(ready) = ready {
        command.arg("--ready").arg(ready);
    }
    ChildGuard(command.spawn().expect("failed to spawn GUI stub"))
}

fn wait_ready_file(child: &mut ChildGuard, path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !path.exists() {
        if let Some(status) = child.0.try_wait().unwrap() {
            panic!("GUI stub exited before becoming ready: {status}");
        }
        assert!(Instant::now() < deadline, "timed out waiting for GUI stub");
        thread::sleep(Duration::from_millis(20));
    }
}

fn assert_valid_mp4(path: &Path) {
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() > 1024, "MP4 too small: {} bytes", bytes.len());
    assert!(
        bytes.windows(4).take(256).any(|window| window == b"ftyp"),
        "MP4 header missing ftyp box: {}",
        path.display()
    );
    #[cfg(target_os = "linux")]
    {
        let probe = vrc_test_support::ffprobe_json(path);
        let format = probe["format"]["format_name"].as_str().unwrap_or_default();
        assert!(format.contains("mp4"), "ffprobe format was {format}");
    }
}

#[cfg(unix)]
#[test]
fn daemon_bind_failure_exits_nonzero_instead_of_running_headless() {
    let env = IsolatedEnv::new();
    fs::create_dir_all(env.daemon_endpoint()).unwrap();
    let mut daemon = env.spawn_daemon();
    let status = daemon
        .wait_exit(Duration::from_secs(10))
        .expect("daemon kept running after IPC bind failure");
    assert!(
        !status.success(),
        "daemon bind failure must exit nonzero, not run headless"
    );
    assert!(env.output_files().is_empty());
}

#[test]
fn daemon_records_and_finalizes_through_ipc_without_any_gui() {
    let env = IsolatedEnv::new();
    let daemon = env.spawn_daemon();
    let mut client = DClient::connect(&env.daemon_endpoint());
    let initial = client.wait_initial_state();
    assert_eq!(initial.snapshot.state, State::Idle);
    client.start_recording();
    thread::sleep(Duration::from_millis(400));
    client.stop_recording();
    let files = env.output_files();
    assert_eq!(files.len(), 1, "expected one finalized MP4: {files:?}");
    assert_valid_mp4(&files[0]);
    client.quit();
    let mut daemon = daemon;
    assert!(daemon.wait_exit(Duration::from_secs(5)).is_some());
}

#[test]
fn gui_process_exit_and_kill_do_not_affect_daemon_recording() {
    let env = IsolatedEnv::new();
    let mut daemon = env.spawn_daemon();
    let mut client = DClient::connect(&env.daemon_endpoint());
    let _ = client.wait_initial_state();
    client.start_recording();
    let ready = env.root.join("stub-ready");
    let mut stub = spawn_stub(&env, "hold", Some(&ready));
    wait_ready_file(&mut stub, &ready, Duration::from_secs(5));

    stub.0.kill().unwrap();
    let _ = stub.0.wait();
    thread::sleep(Duration::from_millis(100));

    // Daemon is still recording and accepts a stop over another connection.
    client.stop_recording();
    let files = env.output_files();
    assert_eq!(files.len(), 1);
    assert_valid_mp4(&files[0]);
    client.quit();
    assert!(daemon.wait_exit(Duration::from_secs(5)).is_some());
}

#[test]
fn stalled_gui_process_does_not_block_daemon_recording_or_quit() {
    let env = IsolatedEnv::new();
    let mut daemon = env.spawn_daemon();
    let mut client = DClient::connect(&env.daemon_endpoint());
    let _ = client.wait_initial_state();
    client.start_recording();
    let ready = env.root.join("stall-ready");
    let mut stall = spawn_stub(&env, "stall", Some(&ready));
    wait_ready_file(&mut stall, &ready, Duration::from_secs(5));

    let started = Instant::now();
    client.stop_recording();
    assert!(started.elapsed() < Duration::from_secs(15));
    let files = env.output_files();
    assert_eq!(files.len(), 1);
    assert_valid_mp4(&files[0]);

    // A second recording must also finalize on Quit despite the stalled GUI.
    client.start_recording();
    let quit_started = Instant::now();
    client.quit();
    assert!(
        daemon.wait_exit(Duration::from_secs(12)).is_some(),
        "daemon waited for stalled GUI client on Quit"
    );
    assert!(quit_started.elapsed() < Duration::from_secs(12));
    let files = env.output_files();
    assert!(
        files.len() >= 2,
        "expected second finalized file: {files:?}"
    );
    for file in files {
        assert_valid_mp4(&file);
    }
    drop(stall);
}

#[cfg(target_os = "linux")]
#[test]
fn gui_launch_failure_does_not_affect_recording() {
    let env = IsolatedEnv::new();
    let mut daemon = env.spawn_daemon();
    let mut client = DClient::connect(&env.daemon_endpoint());
    let _ = client.wait_initial_state();
    client.start_recording();

    let mut gui = Command::new(BIN);
    gui.arg("--settings")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    env.configure(&mut gui);
    gui.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    let mut gui = ChildGuard(gui.spawn().expect("failed to spawn GUI process"));
    assert!(
        gui.wait_exit(Duration::from_secs(8)).is_some(),
        "headless GUI launch did not exit"
    );

    client.stop_recording();
    let files = env.output_files();
    assert_eq!(files.len(), 1);
    assert_valid_mp4(&files[0]);
    client.quit();
    assert!(daemon.wait_exit(Duration::from_secs(5)).is_some());
}

#[test]
fn closing_gui_connection_does_not_send_quit_or_stop() {
    let env = IsolatedEnv::new();
    let mut daemon = env.spawn_daemon();
    let mut client = DClient::connect(&env.daemon_endpoint());
    let _ = client.wait_initial_state();
    client.start_recording();
    let ready = env.root.join("exit-ready");
    let mut stub = spawn_stub(&env, "exit", Some(&ready));
    wait_ready_file(&mut stub, &ready, Duration::from_secs(5));
    let status = stub
        .wait_exit(Duration::from_secs(5))
        .expect("stub did not exit");
    assert!(status.success());
    thread::sleep(Duration::from_millis(150));

    // Stop explicitly; if closing the GUI had sent Stop/Quit, this would be
    // too late or the recording would already be gone.
    client.stop_recording();
    let files = env.output_files();
    assert_eq!(files.len(), 1);
    assert_valid_mp4(&files[0]);
    client.quit();
    assert!(daemon.wait_exit(Duration::from_secs(5)).is_some());
}

#[test]
fn duplicate_daemon_launch_does_not_replace_recorder_or_lose_recording() {
    let env = IsolatedEnv::new();
    let mut daemon = env.spawn_daemon();
    let mut client = DClient::connect(&env.daemon_endpoint());
    let _ = client.wait_initial_state();
    client.start_recording();

    let mut second = Command::new(BIN);
    second
        .args(["--daemon", "--test-source"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    env.configure(&mut second);
    let mut second = ChildGuard(second.spawn().unwrap());
    let status = second
        .wait_exit(Duration::from_secs(10))
        .expect("second daemon did not exit");
    assert!(
        status.success(),
        "duplicate daemon should exit successfully"
    );

    client.stop_recording();
    let files = env.output_files();
    assert_eq!(files.len(), 1);
    assert_valid_mp4(&files[0]);
    client.quit();
    assert!(daemon.wait_exit(Duration::from_secs(5)).is_some());
}

#[test]
fn config_save_from_ipc_survives_gui_exit() {
    let env = IsolatedEnv::new();
    let mut daemon = env.spawn_daemon();
    let mut client = DClient::connect(&env.daemon_endpoint());
    let initial = client.wait_initial_state();

    let mut saved = initial.config.clone();
    saved.system.language = Language::Ja;
    saved.osc.listen_port = 9101;
    let request_id = client.send_command(DaemonCommand::SaveConfig {
        config: saved.clone(),
    });
    let result = client.wait_response(request_id, Duration::from_secs(5));
    assert_eq!(result, Ok(CommandOutcome::ConfigSaved { revision: 1 }));
    drop(client);

    let on_disk = Config::load(&env.config_file).unwrap();
    assert_eq!(on_disk, saved);

    // A fresh connection reads the saved config back from the daemon.
    let mut second = DClient::connect(&env.daemon_endpoint());
    let state = second.wait_state(Duration::from_secs(3), |state| {
        state.config == saved && state.config_revision == 1
    });
    assert_eq!(state.config, saved);
    second.quit();
    assert!(daemon.wait_exit(Duration::from_secs(5)).is_some());
}

#[allow(dead_code)]
fn _keep(env: &IsolatedEnv) -> usize {
    env.output_files().len()
}

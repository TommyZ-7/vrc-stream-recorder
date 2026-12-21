// SPDX-License-Identifier: GPL-3.0-or-later

//! App shell tests that run without a window, tray, D-Bus, or GStreamer
//! pipeline.
//!
//! The shell surface is exercised through pure helpers and `Shell::for_test`,
//! so the default test run never needs a display server or a session bus.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::{Local, TimeDelta};
use vrc_app::commands::{Command, StartOrigin, StopOrigin};
use vrc_app::controller::{Controller, ControllerDeps, SideEffect};
use vrc_app::shell::{
    AppArgs, AppArgsError, Shell, ShellEvent, format_elapsed, map_tray_command,
    should_forward_show, spawn_controller, spawn_controller_with_remote, tray_model,
};
use vrc_core::config::{Config, EncoderId, Language};
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::i18n::I18n;
use vrc_core::plan::RecordingPlan;
use vrc_core::state::{
    AppSnapshot, ErrorKind, ErrorState, RecordingSession, ResolvedPath, StartStep, State,
    StopReason,
};
use vrc_gstpipe::engine::{EngineEvent, FinalizeResult, RecordingEngine, SplitError, StartRequest};
use vrc_platform::audio::Notification;
use vrc_platform::tray::{TrayCommand, TrayState};
#[cfg(target_os = "linux")]
use vrc_platform_linux::LinuxPaths;
use vrc_test_support::fake::{
    FakeAudioInput, FakeClock, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};

#[test]
fn parses_autostart_flag() {
    let args = AppArgs::parse_from(["vrc-stream-recorder", "--autostart"]).unwrap();
    assert!(args.autostart);
    assert!(!args.check);
    assert!(!args.show_settings);
    assert!(!args.test_source);
    assert!(!args.debug);
}

#[test]
fn parses_every_flag_together() {
    let args = AppArgs::parse_from([
        "vrc-stream-recorder",
        "--autostart",
        "--check",
        "--show-settings",
        "--test-source",
        "--debug",
    ])
    .unwrap();
    assert!(args.autostart);
    assert!(args.check);
    assert!(args.show_settings);
    assert!(args.test_source);
    assert!(args.debug);
}

#[test]
fn missing_flags_default_to_false() {
    let args = AppArgs::parse_from(["vrc-stream-recorder"]).unwrap();
    assert_eq!(args, AppArgs::default());
}

#[test]
fn rejects_unknown_arguments() {
    let error = AppArgs::parse_from(["vrc-stream-recorder", "--bogus"]).unwrap_err();
    assert_eq!(error, AppArgsError::UnknownArgument("--bogus".to_owned()));
}

#[test]
fn help_is_reported_separately_from_invalid_arguments() {
    assert_eq!(
        AppArgs::parse_from(["vrc-stream-recorder", "--help"]).unwrap_err(),
        AppArgsError::Help
    );
}

#[test]
fn parses_the_portable_update_helper_arguments() {
    let args = AppArgs::parse_from([
        "vrc-stream-recorder",
        "--apply-update",
        "/tmp/update.tar.gz",
        "--target",
        "/opt/VRCStreamRecorder",
        "--wait-pid",
        "4242",
    ])
    .unwrap();

    let update = args.apply_update.expect("helper arguments");
    assert_eq!(
        update.archive,
        std::path::PathBuf::from("/tmp/update.tar.gz")
    );
    assert_eq!(
        update.target,
        std::path::PathBuf::from("/opt/VRCStreamRecorder")
    );
    assert_eq!(update.wait_pids, vec![4242]);
}

#[test]
fn incomplete_portable_update_helper_arguments_are_rejected() {
    assert_eq!(
        AppArgs::parse_from([
            "vrc-stream-recorder",
            "--apply-update",
            "/tmp/update.tar.gz"
        ])
        .unwrap_err(),
        AppArgsError::MissingOption("--target".to_owned())
    );
    assert_eq!(
        AppArgs::parse_from([
            "vrc-stream-recorder",
            "--apply-update",
            "/tmp/update.tar.gz",
            "--target",
            "/opt/VRCStreamRecorder",
            "--wait-pid",
            "not-a-pid",
        ])
        .unwrap_err(),
        AppArgsError::InvalidValue("--wait-pid".to_owned(), "not-a-pid".to_owned())
    );
}

#[test]
fn first_run_without_config_opens_settings() {
    let dir = tempfile::tempdir().unwrap();
    let shell = Shell::for_test(dir.path(), false);
    assert!(shell.should_open_settings_on_start());
}

#[test]
fn autostart_never_opens_settings_on_first_run() {
    let dir = tempfile::tempdir().unwrap();
    let shell = Shell::for_test(dir.path(), true);
    assert!(!shell.should_open_settings_on_start());
}

#[test]
fn the_autostart_launch_flag_also_suppresses_first_run_settings() {
    let dir = tempfile::tempdir().unwrap();
    let shell = Shell::for_test(dir.path(), false).with_launched_by_autostart(true);
    assert!(!shell.should_open_settings_on_start());
}

#[test]
fn an_explicit_show_settings_request_opens_even_with_autostart() {
    let dir = tempfile::tempdir().unwrap();
    let shell = Shell::for_test(dir.path(), true)
        .with_launched_by_autostart(true)
        .with_show_settings(true);
    assert!(shell.should_open_settings_on_start());
}

#[cfg(target_os = "linux")]
#[test]
fn an_existing_config_does_not_open_settings() {
    let dir = tempfile::tempdir().unwrap();
    let paths = LinuxPaths::for_test(dir.path());
    Config::default().save_atomic(&paths.config_file()).unwrap();

    let shell = Shell::for_test(dir.path(), false);
    assert!(!shell.should_open_settings_on_start());

    let shell = Shell::for_test(dir.path(), false).with_show_settings(true);
    assert!(shell.should_open_settings_on_start());
}

#[test]
fn ipc_show_settings_is_coalesced_within_five_hundred_milliseconds() {
    let now = Instant::now();

    assert!(should_forward_show(None, now));
    assert!(!should_forward_show(Some(now), now));
    assert!(!should_forward_show(
        Some(now),
        now + Duration::from_millis(499)
    ));
    assert!(should_forward_show(
        Some(now),
        now + Duration::from_millis(500)
    ));
    assert!(should_forward_show(Some(now), now + Duration::from_secs(1)));
}

#[test]
fn tray_commands_map_to_controller_commands_with_tray_origin() {
    assert_eq!(
        map_tray_command(TrayCommand::Start),
        Command::Start {
            origin: StartOrigin::Tray
        }
    );
    assert_eq!(
        map_tray_command(TrayCommand::Stop),
        Command::Stop {
            origin: StopOrigin::Tray
        }
    );
    assert_eq!(
        map_tray_command(TrayCommand::OpenSettings),
        Command::ShowSettings
    );
    assert_eq!(
        map_tray_command(TrayCommand::OpenFolder),
        Command::OpenOutputFolder
    );
    assert_eq!(
        map_tray_command(TrayCommand::CheckUpdate),
        Command::CheckUpdate
    );
    assert_eq!(map_tray_command(TrayCommand::Quit), Command::Quit);
}

#[test]
fn tray_model_localizes_idle_recording_and_error_states() {
    let i18n = I18n::new(Language::Ja);

    let idle = tray_model(&AppSnapshot::default(), &i18n);
    assert_eq!(idle.state, TrayState::Idle);
    assert_eq!(idle.state_label, "待機中");
    assert!(idle.can_start);
    assert!(!idle.can_stop);
    assert_eq!(idle.labels.start, "録画を開始");
    assert!(idle.recording_time.is_none());

    let recording = tray_model(&recording_snapshot(), &i18n);
    assert_eq!(recording.state, TrayState::Recording);
    assert_eq!(recording.state_label, "録画中");
    assert!(!recording.can_start);
    assert!(recording.can_stop);
    assert!(recording.recording_time.is_some());

    let error = tray_model(
        &AppSnapshot {
            state: State::Error(ErrorState {
                kind: ErrorKind::Start,
                message_key: "error.other".to_string(),
                detail: "boom".to_owned(),
            }),
            ..AppSnapshot::default()
        },
        &i18n,
    );
    assert_eq!(error.state, TrayState::Error);
    assert_eq!(error.state_label, "エラー");
    assert!(error.can_start);
    assert!(!error.can_stop);
}

#[test]
fn tray_model_shows_immediate_mode_status_and_disables_manual_controls() {
    let i18n = I18n::new(Language::En);

    let waiting = tray_model(
        &AppSnapshot {
            immediate_mode: true,
            ..AppSnapshot::default()
        },
        &i18n,
    );
    assert_eq!(waiting.state, TrayState::Idle);
    assert_eq!(waiting.state_label, "Waiting for Spout Signal");
    assert!(
        !waiting.can_start,
        "manual start must be disabled in immediate mode"
    );
    assert!(
        !waiting.can_stop,
        "manual stop must be disabled in immediate mode"
    );

    let mut immediate_recording = recording_snapshot();
    immediate_recording.immediate_mode = true;
    let recording = tray_model(&immediate_recording, &i18n);
    assert_eq!(recording.state, TrayState::Recording);
    assert_eq!(recording.state_label, "Immediate Recording");
    assert!(recording.recording_time.is_some());
    assert!(!recording.can_start);
    assert!(!recording.can_stop);

    let failed = tray_model(
        &AppSnapshot {
            immediate_mode: true,
            state: State::Error(ErrorState {
                kind: ErrorKind::Start,
                message_key: "error.other".to_string(),
                detail: "boom".to_owned(),
            }),
            ..AppSnapshot::default()
        },
        &i18n,
    );
    assert_eq!(failed.state, TrayState::Error);
    assert_eq!(failed.state_label, "Immediate Start Failed");
    assert!(!failed.can_start);
    assert!(!failed.can_stop);
}

#[test]
fn tray_model_uses_the_pending_update_label() {
    let i18n = I18n::new(Language::En);
    let snapshot = AppSnapshot {
        pending_update: Some("0.2.0".to_owned()),
        ..AppSnapshot::default()
    };

    let model = tray_model(&snapshot, &i18n);
    assert_eq!(model.update_label.as_deref(), Some("Update Available"));
}

#[test]
fn elapsed_time_is_zero_padded_hours_minutes_seconds() {
    assert_eq!(format_elapsed(0), "00:00:00");
    assert_eq!(format_elapsed(59), "00:00:59");
    assert_eq!(format_elapsed(61), "00:01:01");
    assert_eq!(format_elapsed(3_661), "01:01:01");
    assert_eq!(format_elapsed(-5), "00:00:00");
}

#[test]
fn controller_thread_publishes_effects_then_snapshot_and_stops_after_quit() {
    let (command_tx, command_rx) = crossbeam_channel::unbounded();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));

    let handle = spawn_controller(test_controller(), command_rx, event_tx, snapshot.clone());

    command_tx.send(Command::ShowSettings).unwrap();
    match event_rx.recv_timeout(Duration::from_secs(1)).unwrap() {
        ShellEvent::Effects(effects) => assert_eq!(effects, vec![SideEffect::ShowSettings]),
        ShellEvent::Snapshot(snapshot) => {
            panic!("effects must arrive before the snapshot: {snapshot:?}")
        }
    }
    match event_rx.recv_timeout(Duration::from_secs(1)).unwrap() {
        ShellEvent::Snapshot(snapshot) => assert_eq!(snapshot.state, State::Idle),
        ShellEvent::Effects(effects) => {
            panic!("expected the updated snapshot, got effects {effects:?}")
        }
    }
    assert_eq!(
        snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .state,
        State::Idle
    );

    command_tx.send(Command::Quit).unwrap();
    match event_rx.recv_timeout(Duration::from_secs(1)).unwrap() {
        ShellEvent::Effects(effects) => assert!(effects.contains(&SideEffect::Quit)),
        ShellEvent::Snapshot(snapshot) => {
            panic!("expected quit effects, got snapshot {snapshot:?}")
        }
    }
    let _ = event_rx.recv_timeout(Duration::from_secs(1));

    handle.join().unwrap();
    assert!(
        event_rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "the controller thread must stop after Quit"
    );
}

#[test]
fn remote_partition_keeps_osc_and_notifications_off_the_shell_channel() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let video = FakeVideoInput::new();
    video.set_missing(true);
    let controller = startable_controller(Box::new(TinyEngine), Arc::new(video), dir.path());
    let (command_tx, command_rx) = crossbeam_channel::unbounded();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (remote_tx, remote_rx) = crossbeam_channel::unbounded();
    let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));
    let handle = spawn_controller_with_remote(
        controller,
        command_rx,
        event_tx,
        snapshot,
        remote_tx,
        vrc_ui::new_context_handle(),
    );

    command_tx
        .send(Command::Start {
            origin: StartOrigin::Tray,
        })
        .unwrap();

    let remote = remote_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        remote
            .iter()
            .any(|effect| matches!(effect, SideEffect::Notify(Notification::StartFailed(_))))
    );
    assert!(remote.contains(&SideEffect::OscRecord(false)));

    let mut saw_local_effects = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match event_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ShellEvent::Effects(effects)) => {
                assert!(
                    !effects.iter().any(|effect| matches!(
                        effect,
                        SideEffect::Notify(_) | SideEffect::OscRecord(_)
                    )),
                    "remote effects must not reach the shell channel: {effects:?}"
                );
                saw_local_effects = true;
            }
            Ok(ShellEvent::Snapshot(snapshot)) => {
                if matches!(snapshot.state, State::Error(_)) {
                    break;
                }
            }
            Err(_) => {}
        }
    }
    assert!(
        saw_local_effects,
        "the shell must still receive local effects"
    );

    let _ = command_tx.send(Command::Quit);
    handle.join().unwrap();
}

#[test]
fn blocking_start_publishes_starting_before_completion() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (release_tx, release_rx) = mpsc::channel();
    let engine = BlockingEngine {
        release: Arc::new(Mutex::new(release_rx)),
    };
    let controller = startable_controller(
        Box::new(engine),
        Arc::new(FakeVideoInput::new()),
        dir.path(),
    );
    let (command_tx, command_rx) = crossbeam_channel::unbounded();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (remote_tx, _remote_rx) = crossbeam_channel::unbounded();
    let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));
    let handle = spawn_controller_with_remote(
        controller,
        command_rx,
        event_tx,
        snapshot,
        remote_tx,
        vrc_ui::new_context_handle(),
    );

    command_tx
        .send(Command::Start {
            origin: StartOrigin::Tray,
        })
        .unwrap();

    match event_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(ShellEvent::Snapshot(snapshot)) => assert_eq!(
            snapshot.state,
            State::Starting(StartStep::CheckVideo),
            "the worker must publish Starting before a blocking start"
        ),
        other => panic!("expected a provisional Starting snapshot, got {other:?}"),
    }

    release_tx.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < deadline,
            "the blocking start never reached Recording"
        );
        match event_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ShellEvent::Snapshot(snapshot)) => {
                if matches!(snapshot.state, State::Recording(_)) {
                    break;
                }
            }
            Ok(ShellEvent::Effects(_)) | Err(_) => {}
        }
    }

    let _ = command_tx.send(Command::Quit);
    handle.join().unwrap();
}

#[test]
fn normal_quit_requests_the_settings_window_to_close() {
    vrc_gstpipe::init().unwrap();
    let (command_tx, command_rx) = crossbeam_channel::unbounded();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (remote_tx, _remote_rx) = crossbeam_channel::unbounded();
    let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));
    let closed = Arc::new(AtomicBool::new(false));
    let ui_context = vrc_ui::new_context_handle();
    let egui_context = eframe::egui::Context::default();
    let repaint = closed.clone();
    egui_context.set_request_repaint_callback(move |_| {
        repaint.store(true, Ordering::SeqCst);
    });
    *ui_context.lock().unwrap() = Some(egui_context);
    let handle = spawn_controller_with_remote(
        test_controller(),
        command_rx,
        event_tx,
        snapshot,
        remote_tx,
        ui_context,
    );

    command_tx.send(Command::Quit).unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    while !closed.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "a normal Quit must close the settings window from the controller worker"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_quit = false;
    while Instant::now() < deadline {
        match event_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ShellEvent::Effects(effects)) if effects.contains(&SideEffect::Quit) => {
                saw_quit = true;
                break;
            }
            _ => {}
        }
    }
    assert!(saw_quit, "the shell still needs the Quit effect");
    handle.join().unwrap();
}

#[test]
fn idle_ticks_do_not_queue_snapshots() {
    let (command_tx, command_rx) = crossbeam_channel::unbounded();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));
    let handle = spawn_controller(test_controller(), command_rx, event_tx, snapshot);

    for _ in 0..250 {
        command_tx.send(Command::Tick).unwrap();
    }
    command_tx.send(Command::Quit).unwrap();
    drop(command_tx);
    handle.join().unwrap();

    let events: Vec<ShellEvent> = event_rx.try_iter().collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ShellEvent::Snapshot(_)))
            .count(),
        1,
        "idle ticks must not enqueue one snapshot each; only the final Quit snapshot remains"
    );
    assert!(
        events.iter().any(
            |event| matches!(event, ShellEvent::Effects(effects) if effects.contains(&SideEffect::Quit))
        ),
        "the Quit effect must not be dropped while coalescing snapshots"
    );
}

#[test]
fn controller_panic_notifies_osc_and_quits_without_hanging() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let controller = startable_controller(
        Box::new(PanicEngine),
        Arc::new(FakeVideoInput::new()),
        dir.path(),
    );
    let (command_tx, command_rx) = crossbeam_channel::unbounded();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (remote_tx, remote_rx) = crossbeam_channel::unbounded();
    let snapshot = Arc::new(RwLock::new(AppSnapshot::default()));
    let closed = Arc::new(AtomicBool::new(false));
    let ui_context = vrc_ui::new_context_handle();
    let egui_context = eframe::egui::Context::default();
    let repaint = closed.clone();
    egui_context.set_request_repaint_callback(move |_| {
        repaint.store(true, Ordering::SeqCst);
    });
    *ui_context.lock().unwrap() = Some(egui_context);
    let handle = spawn_controller_with_remote(
        controller, command_rx, event_tx, snapshot, remote_tx, ui_context,
    );

    command_tx
        .send(Command::Start {
            origin: StartOrigin::Tray,
        })
        .unwrap();

    let remote = remote_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(remote.contains(&SideEffect::Notify(Notification::Other(
        "controller worker panicked".to_owned()
    ))));
    assert!(remote.contains(&SideEffect::OscRecord(false)));
    assert!(
        closed.load(Ordering::SeqCst),
        "a controller panic must request the settings window to close"
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_quit = false;
    while Instant::now() < deadline {
        match event_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ShellEvent::Effects(effects)) if effects.contains(&SideEffect::Quit) => {
                saw_quit = true;
                break;
            }
            _ => {}
        }
    }
    assert!(saw_quit, "a controller panic must quit the shell");

    let deadline = Instant::now() + Duration::from_secs(5);
    while !handle.is_finished() {
        assert!(
            Instant::now() < deadline,
            "the controller worker hung after a panic"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    handle.join().unwrap();
}

fn startable_controller(
    engine: Box<dyn RecordingEngine>,
    video: Arc<dyn vrc_platform::VideoInput>,
    root: &Path,
) -> Controller {
    let mut config = Config::default();
    config.output.dir = root.join("out").display().to_string();
    config.output.encoder = EncoderId::X264;
    config.system.disk_threshold_gb = 1;

    Controller::new(ControllerDeps {
        config,
        paths: Box::new(FakePaths::new(root.to_path_buf())),
        video,
        vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
        mic_audio: Box::new(FakeAudioInput::new("mic")),
        engine,
        notifier: Box::new(FakeNotifier::default()),
        osc: Box::new(FakeOsc::default()),
        clock: Box::new(FakeClock::new(Instant::now())),
        disk: Box::new(FakeDisk::with_gb(10.0)),
        update: None,
    })
}

fn test_controller() -> Controller {
    Controller::new(ControllerDeps {
        config: Config::default(),
        paths: Box::new(FakePaths::new(std::path::PathBuf::from(
            "/tmp/vrc-app-shell-test",
        ))),
        video: Arc::new(FakeVideoInput::new()),
        vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
        mic_audio: Box::new(FakeAudioInput::new("mic")),
        engine: Box::new(TinyEngine),
        notifier: Box::new(FakeNotifier::default()),
        osc: Box::new(FakeOsc::default()),
        clock: Box::new(FakeClock::new(Instant::now())),
        disk: Box::new(FakeDisk::with_gb(10.0)),
        update: None,
    })
}

fn recording_snapshot() -> AppSnapshot {
    let plan = RecordingPlan::from_config(
        &Config::default(),
        Local::now(),
        Path::new("/tmp/vrc-app-shell-test"),
    );
    AppSnapshot {
        state: State::Recording(RecordingSession {
            path: Path::new("/tmp/vrc-app-shell-test/out.mp4").to_path_buf(),
            started_at: Local::now() - TimeDelta::seconds(61),
            plan,
            resolved: ResolvedPath {
                video: "pipewiresrc".to_owned(),
                convert: "vapostproc".to_owned(),
                encoder: "vah264enc".to_owned(),
                zero_copy: true,
                cpu_fallback: false,
            },
            split_index: 0,
        }),
        ..AppSnapshot::default()
    }
}

/// Engine stub: the shell tests only exercise commands that never touch it.
struct TinyEngine;

impl RecordingEngine for TinyEngine {
    fn start(&mut self, _req: StartRequest) -> Result<RecordingSession, StartError> {
        panic!("the shell test must not start a recording")
    }

    fn stop(&mut self, _reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        panic!("the shell test must not stop a recording")
    }

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, SplitError> {
        panic!("the shell test must not split a recording")
    }

    fn poll_events(&mut self) -> Vec<EngineEvent> {
        Vec::new()
    }

    fn is_recording(&self) -> bool {
        false
    }
}

/// Engine whose start blocks until the test releases it.
struct BlockingEngine {
    release: Arc<Mutex<mpsc::Receiver<()>>>,
}

impl RecordingEngine for BlockingEngine {
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError> {
        self.release
            .lock()
            .unwrap()
            .recv()
            .map_err(|_| StartError::Other("release channel closed".into()))?;
        Ok(fake_session(&req))
    }

    fn stop(&mut self, _reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        Ok(FinalizeResult {
            path: Path::new("/tmp/fake-stop.mp4").to_path_buf(),
            bytes: 1,
        })
    }

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, SplitError> {
        panic!("the blocking engine test must not split")
    }

    fn poll_events(&mut self) -> Vec<EngineEvent> {
        Vec::new()
    }

    fn is_recording(&self) -> bool {
        true
    }
}

/// Engine that panics on start to exercise worker recovery.
struct PanicEngine;

impl RecordingEngine for PanicEngine {
    fn start(&mut self, _req: StartRequest) -> Result<RecordingSession, StartError> {
        panic!("fake engine panic")
    }

    fn stop(&mut self, _reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        panic!("fake engine panic while stopping")
    }

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, SplitError> {
        panic!("fake engine panic while splitting")
    }

    fn poll_events(&mut self) -> Vec<EngineEvent> {
        Vec::new()
    }

    fn is_recording(&self) -> bool {
        false
    }
}

fn fake_session(req: &StartRequest) -> RecordingSession {
    let path = req.plan.output_dir.join("fake.mp4");
    RecordingSession {
        path,
        started_at: Local::now(),
        plan: req.plan.clone(),
        resolved: ResolvedPath {
            video: "fake".into(),
            convert: "fake".into(),
            encoder: "x264enc".into(),
            zero_copy: false,
            cpu_fallback: false,
        },
        split_index: 0,
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! App shell tests that run without a window, tray, D-Bus, or GStreamer
//! pipeline.
//!
//! The shell surface is exercised through pure helpers and `Shell::for_test`,
//! so the default test run never needs a display server or a session bus.

use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::{Local, TimeDelta};
use vrc_app::commands::{Command, StartOrigin, StopOrigin};
use vrc_app::controller::{Controller, ControllerDeps, SideEffect};
use vrc_app::shell::{
    AppArgs, AppArgsError, Shell, ShellEvent, format_elapsed, map_tray_command,
    should_forward_show, spawn_controller, tray_model,
};
use vrc_core::config::{Config, Language};
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::i18n::I18n;
use vrc_core::plan::RecordingPlan;
use vrc_core::state::{
    AppSnapshot, ErrorKind, ErrorState, RecordingSession, ResolvedPath, State, StopReason,
};
use vrc_gstpipe::engine::{EngineEvent, FinalizeResult, RecordingEngine, StartRequest};
use vrc_platform::tray::{TrayCommand, TrayState};
use vrc_platform_linux::LinuxPaths;
use vrc_test_support::fake::{
    FakeAudioInput, FakeClock, FakeDisk, FakeNotifier, FakeOsc, FakePaths, FakeVideoInput,
};

#[test]
fn parses_autostart_flag() {
    let args = AppArgs::parse_from(["vrc-stream-recorder", "--autostart"]).unwrap();
    assert!(args.autostart);
    assert!(!args.check);
    assert!(!args.test_source);
    assert!(!args.debug);
}

#[test]
fn parses_every_flag_together() {
    let args = AppArgs::parse_from([
        "vrc-stream-recorder",
        "--autostart",
        "--check",
        "--test-source",
        "--debug",
    ])
    .unwrap();
    assert!(args.autostart);
    assert!(args.check);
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
fn an_existing_config_does_not_open_settings() {
    let dir = tempfile::tempdir().unwrap();
    let paths = LinuxPaths::for_test(dir.path());
    Config::default().save_atomic(&paths.config_file()).unwrap();

    let shell = Shell::for_test(dir.path(), false);
    assert!(!shell.should_open_settings_on_start());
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
                message_key: "error.other",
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

fn test_controller() -> Controller {
    Controller::new(ControllerDeps {
        config: Config::default(),
        paths: Box::new(FakePaths::new(std::path::PathBuf::from(
            "/tmp/vrc-app-shell-test",
        ))),
        video: Box::new(FakeVideoInput::new()),
        vrchat_audio: Box::new(FakeAudioInput::new("vrchat")),
        mic_audio: Box::new(FakeAudioInput::new("mic")),
        engine: Box::new(TinyEngine),
        notifier: Box::new(FakeNotifier::default()),
        osc: Box::new(FakeOsc::default()),
        clock: Box::new(FakeClock::new(Instant::now())),
        disk: Box::new(FakeDisk::with_gb(10.0)),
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

    fn split(&mut self, _req: StartRequest) -> Result<RecordingSession, StartError> {
        panic!("the shell test must not split a recording")
    }

    fn poll_events(&mut self) -> Vec<EngineEvent> {
        Vec::new()
    }

    fn is_recording(&self) -> bool {
        false
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings GUI process client tests against a real local IPC endpoint.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::unbounded;
use vrc_app::gui::focus::FocusListener;
use vrc_app::gui::{ConnectionState, GuiState, SaveStatus, spawn_gui_session};
use vrc_core::config::{Config, ConfigFieldError, Language};
use vrc_core::state::{AppSnapshot, State};
use vrc_ipc::{
    ClientKind, ClientRequest, CommandError, CommandOutcome, DaemonCommand, FrameConnection,
    FrameListener, PROTOCOL_VERSION, ServerFrame, StateFrame, daemon_endpoint, gui_endpoint,
    send_focus_request,
};
use vrc_platform::AppPaths;
use vrc_test_support::fake::FakePaths;
use vrc_ui::UiAction;

fn test_endpoint() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let endpoint = daemon_endpoint(dir.path());
    (dir, endpoint)
}

fn paths_for(root: &Path) -> Arc<dyn AppPaths> {
    Arc::new(FakePaths::new(root.to_path_buf()))
}

fn recv_request(conn: &mut FrameConnection, timeout: Duration) -> ClientRequest {
    let payload = conn.recv(timeout).unwrap();
    serde_json::from_slice(&payload).unwrap()
}

fn send_frame(conn: &mut FrameConnection, frame: &ServerFrame) {
    conn.send(&serde_json::to_vec(frame).unwrap()).unwrap();
}

fn accept_gui(listener: &FrameListener, daemon_pid: u32) -> FrameConnection {
    let mut conn = listener.accept().unwrap();
    match recv_request(&mut conn, Duration::from_secs(2)) {
        ClientRequest::Hello {
            protocol_version,
            kind,
            ..
        } => {
            assert_eq!(protocol_version, PROTOCOL_VERSION);
            assert_eq!(kind, ClientKind::SettingsGui);
        }
        other => panic!("expected Hello, got {other:?}"),
    }
    send_frame(
        &mut conn,
        &ServerFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            daemon_pid,
        },
    );
    conn
}

fn state_frame(snapshot: AppSnapshot, config: Config, revision: u64) -> ServerFrame {
    ServerFrame::State(Box::new(StateFrame {
        snapshot,
        config,
        config_revision: revision,
    }))
}

fn next_command_ignoring_diagnostics(conn: &mut FrameConnection) -> (u64, DaemonCommand) {
    loop {
        match recv_request(conn, Duration::from_secs(3)) {
            ClientRequest::Command {
                request_id,
                command,
            } => return (request_id, command),
            ClientRequest::GetDiagnostics { request_id } => {
                send_frame(
                    conn,
                    &ServerFrame::DiagnosticsChunk {
                        request_id,
                        seq: 0,
                        final_chunk: true,
                        text: String::new(),
                    },
                );
            }
            ClientRequest::Hello { .. } => panic!("unexpected second Hello"),
        }
    }
}

fn wait_gui_state(
    state: &Arc<RwLock<GuiState>>,
    timeout: Duration,
    predicate: impl Fn(&GuiState) -> bool,
) -> GuiState {
    let deadline = Instant::now() + timeout;
    loop {
        let current = state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if predicate(&current) {
            return current;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for GUI state: {current:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn hello_state_and_command_roundtrip_update_cached_state() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (seen_tx, seen_rx) = unbounded::<DaemonCommand>();
    let (release_tx, release_rx) = unbounded::<()>();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 555);
        let mut config = Config::default();
        config.system.language = Language::Ja;
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), config.clone(), 3),
        );
        let (id, command) = next_command_ignoring_diagnostics(&mut conn);
        seen_tx.send(command).unwrap();
        send_frame(
            &mut conn,
            &ServerFrame::Response {
                request_id: id,
                result: Ok(CommandOutcome::Completed),
            },
        );
        let recording = AppSnapshot {
            state: recording_state(),
            ..AppSnapshot::default()
        };
        send_frame(&mut conn, &state_frame(recording, config.clone(), 3));

        let (id, command) = next_command_ignoring_diagnostics(&mut conn);
        seen_tx.send(command).unwrap();
        send_frame(
            &mut conn,
            &ServerFrame::Response {
                request_id: id,
                result: Ok(CommandOutcome::Completed),
            },
        );
        send_frame(&mut conn, &state_frame(AppSnapshot::default(), config, 3));
        let _ = release_rx.recv();
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    let connected = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(
            state.connection,
            ConnectionState::Connected { daemon_pid: 555 }
        ) && state.snapshot == AppSnapshot::default()
    });
    assert_eq!(connected.config.system.language, Language::Ja);
    assert_eq!(connected.config_revision, 3);
    assert_eq!(session.i18n.read().unwrap().language(), Language::Ja);

    session.actions.send(UiAction::Start).unwrap();
    let recording = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        state.snapshot.state.is_recording()
    });
    assert!(matches!(recording.snapshot.state, State::Recording(_)));

    session.actions.send(UiAction::Stop).unwrap();
    let idle = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        state.snapshot.state == State::Idle
    });
    assert_eq!(idle.snapshot.state, State::Idle);
    assert_eq!(
        seen_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        DaemonCommand::Start
    );
    assert_eq!(
        seen_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        DaemonCommand::Stop
    );

    let _ = release_tx.send(());
    drop(session);
    server.join().unwrap();
}

#[test]
fn save_response_success_rejected_and_failure_update_save_status() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (release_tx, release_rx) = unbounded::<()>();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 556);
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), Config::default(), 0),
        );

        let (id, command) = next_command_ignoring_diagnostics(&mut conn);
        let DaemonCommand::SaveConfig { config } = command else {
            panic!("expected SaveConfig, got {command:?}");
        };
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), config.clone(), 1),
        );
        send_frame(
            &mut conn,
            &ServerFrame::Response {
                request_id: id,
                result: Ok(CommandOutcome::ConfigSaved { revision: 1 }),
            },
        );

        let (id, command) = next_command_ignoring_diagnostics(&mut conn);
        let DaemonCommand::SaveConfig { .. } = command else {
            panic!("expected second SaveConfig, got {command:?}");
        };
        send_frame(
            &mut conn,
            &ServerFrame::Response {
                request_id: id,
                result: Err(CommandError::InvalidConfig(vec![ConfigFieldError {
                    field: "osc.listen_port".into(),
                    message: "send and listen ports must differ".into(),
                }])),
            },
        );

        let (id, command) = next_command_ignoring_diagnostics(&mut conn);
        let DaemonCommand::SaveConfig { .. } = command else {
            panic!("expected third SaveConfig, got {command:?}");
        };
        send_frame(
            &mut conn,
            &ServerFrame::Response {
                request_id: id,
                result: Err(CommandError::SaveFailed("disk full".into())),
            },
        );
        let _ = release_rx.recv();
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.connection, ConnectionState::Connected { .. })
    });

    let mut first = Config::default();
    first.output.dir = dir.path().join("saved").display().to_string();
    session
        .actions
        .send(UiAction::SaveConfig(first.clone()))
        .unwrap();
    let succeeded = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.save_status, SaveStatus::Succeeded { .. })
    });
    assert_eq!(
        succeeded.save_status,
        SaveStatus::Succeeded {
            config: first.clone(),
            revision: 1
        }
    );
    assert_eq!(succeeded.config, first);

    session
        .actions
        .send(UiAction::SaveConfig(first.clone()))
        .unwrap();
    let rejected = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.save_status, SaveStatus::Rejected { .. })
    });
    match rejected.save_status {
        SaveStatus::Rejected { errors } => {
            assert_eq!(errors[0].field, "osc.listen_port");
        }
        other => panic!("unexpected status {other:?}"),
    }

    session.actions.send(UiAction::SaveConfig(first)).unwrap();
    let failed = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.save_status, SaveStatus::Failed { .. })
    });
    assert_eq!(
        failed.save_status,
        SaveStatus::Failed {
            message: "disk full".into()
        }
    );

    let _ = release_tx.send(());
    drop(session);
    server.join().unwrap();
}

#[test]
fn diagnostics_chunks_are_reassembled_into_cached_text() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (release_tx, release_rx) = unbounded::<()>();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 557);
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), Config::default(), 0),
        );
        loop {
            if let ClientRequest::GetDiagnostics { request_id } =
                recv_request(&mut conn, Duration::from_secs(2))
            {
                send_frame(
                    &mut conn,
                    &ServerFrame::DiagnosticsChunk {
                        request_id,
                        seq: 0,
                        final_chunk: false,
                        text: "一行目: 日本語 ".into(),
                    },
                );
                send_frame(
                    &mut conn,
                    &ServerFrame::DiagnosticsChunk {
                        request_id,
                        seq: 1,
                        final_chunk: true,
                        text: "二行目".into(),
                    },
                );
                break;
            }
        }
        let _ = release_rx.recv();
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    let state = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        state.diagnostics_text == "一行目: 日本語 二行目"
    });
    assert_eq!(state.diagnostics_text, "一行目: 日本語 二行目");
    let _ = release_tx.send(());
    drop(session);
    server.join().unwrap();
}

#[test]
fn disconnect_marks_gui_disconnected_and_does_not_stop_daemon_or_auto_restart() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (release_tx, release_rx) = unbounded::<()>();
    let (drop_tx, drop_rx) = unbounded::<()>();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 558);
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), Config::default(), 0),
        );
        let _ = drop_rx.recv();
        drop(conn);

        // No automatic reconnect is expected. Wait for the explicit reconnect
        // action, then accept the second session.
        let mut second = accept_gui(&listener, 559);
        send_frame(
            &mut second,
            &state_frame(AppSnapshot::default(), Config::default(), 4),
        );
        let mut commands = Vec::new();
        loop {
            if release_rx.try_recv().is_ok() {
                break;
            }
            match second.recv(Duration::from_millis(50)) {
                Ok(payload) => match serde_json::from_slice::<ClientRequest>(&payload) {
                    Ok(ClientRequest::Command { command, .. }) => commands.push(command),
                    Ok(ClientRequest::GetDiagnostics { request_id }) => {
                        send_frame(
                            &mut second,
                            &ServerFrame::DiagnosticsChunk {
                                request_id,
                                seq: 0,
                                final_chunk: true,
                                text: String::new(),
                            },
                        );
                    }
                    _ => {}
                },
                Err(vrc_ipc::IpcError::Timeout) => {}
                Err(_) => break,
            }
        }
        commands
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(
            state.connection,
            ConnectionState::Connected { daemon_pid: 558 }
        )
    });
    let _ = drop_tx.send(());
    let disconnected = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.connection, ConnectionState::Disconnected { .. })
    });
    assert!(matches!(
        disconnected.connection,
        ConnectionState::Disconnected { .. }
    ));

    thread::sleep(Duration::from_millis(200));
    let still_disconnected = session.state.read().unwrap().clone();
    assert!(matches!(
        still_disconnected.connection,
        ConnectionState::Disconnected { .. }
    ));

    session.actions.send(UiAction::Reconnect).unwrap();
    let reconnected = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(
            state.connection,
            ConnectionState::Connected { daemon_pid: 559 }
        )
    });
    assert_eq!(
        reconnected.connection,
        ConnectionState::Connected { daemon_pid: 559 }
    );

    let _ = release_tx.send(());
    drop(session);
    let commands = server.join().unwrap();
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, DaemonCommand::Stop | DaemonCommand::Quit)),
        "disconnecting or reconnecting the GUI must not stop the daemon: {commands:?}"
    );
}

#[test]
fn shutdown_event_requests_window_close_without_sending_quit() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (seen_tx, seen_rx) = unbounded::<DaemonCommand>();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 560);
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), Config::default(), 0),
        );
        send_frame(&mut conn, &ServerFrame::Shutdown);
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            match conn.recv(Duration::from_millis(50)) {
                Ok(payload) => {
                    if let Ok(ClientRequest::Command { command, .. }) =
                        serde_json::from_slice::<ClientRequest>(&payload)
                    {
                        let _ = seen_tx.send(command);
                    }
                }
                Err(vrc_ipc::IpcError::Timeout) => {}
                Err(_) => break,
            }
        }
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    let state = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        state.closing
    });
    assert!(state.closing);
    drop(session);
    server.join().unwrap();
    assert!(
        seen_rx.try_recv().is_err(),
        "Shutdown must close the window without sending a command back"
    );
}

#[test]
fn invalid_protocol_response_does_not_panic_or_block_ui_state_reads() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (release_tx, release_rx) = unbounded::<()>();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 561);
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), Config::default(), 0),
        );
        send_frame(
            &mut conn,
            &ServerFrame::Response {
                request_id: 99_999,
                result: Ok(CommandOutcome::Completed),
            },
        );
        let _ = release_rx.recv();
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    let state = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.connection, ConnectionState::Disconnected { .. })
    });
    match state.connection {
        ConnectionState::Disconnected { reason } => assert!(reason.contains("unexpected")),
        other => panic!("unexpected connection state {other:?}"),
    }
    // The UI frame thread can still read the local cache immediately.
    let readable = session.state.read().unwrap().clone();
    assert_eq!(readable.config, Config::default());
    let _ = release_tx.send(());
    drop(session);
    server.join().unwrap();
}

#[test]
fn startup_daemon_start_timeout_becomes_disconnected_banner_not_hang() {
    let (dir, endpoint) = test_endpoint();
    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    let started = Instant::now();
    let state = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.connection, ConnectionState::Disconnected { .. })
    });
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        state.connection,
        ConnectionState::Disconnected { .. }
    ));
    let readable = session.state.read().unwrap().clone();
    assert_eq!(readable.connection, state.connection);
    assert!(!session.state.read().unwrap().closing);
}

#[test]
fn focus_listener_acks_and_sets_focus_flag_once() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let endpoint = gui_endpoint(dir.path());
    let focus_requested = Arc::new(AtomicBool::new(false));
    let listener = FocusListener::spawn(
        endpoint.clone(),
        focus_requested.clone(),
        vrc_ui::new_context_handle(),
    )
    .unwrap();

    let request_endpoint = endpoint.clone();
    let ack = thread::spawn(move || {
        send_focus_request(&request_endpoint, Duration::from_secs(2)).unwrap()
    });
    assert!(ack.join().unwrap());
    let deadline = Instant::now() + Duration::from_secs(2);
    while !focus_requested.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(focus_requested.load(Ordering::SeqCst));
    drop(listener);
    // The endpoint is released on drop and can be rebound.
    let _rebound = FrameListener::bind(&endpoint).unwrap();
}

#[test]
fn reconnect_after_daemon_restart_adopts_lower_revision_config() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (drop_tx, drop_rx) = unbounded::<()>();
    let (release_tx, release_rx) = unbounded::<()>();
    let server = thread::spawn(move || {
        let mut first = accept_gui(&listener, 570);
        let mut first_config = Config::default();
        first_config.output.dir = "/tmp/first-daemon".into();
        send_frame(
            &mut first,
            &state_frame(AppSnapshot::default(), first_config, 7),
        );
        let _ = drop_rx.recv();
        drop(first);

        let mut second = accept_gui(&listener, 571);
        let mut second_config = Config::default();
        second_config.output.dir = "/tmp/restarted-daemon".into();
        send_frame(
            &mut second,
            &state_frame(AppSnapshot::default(), second_config, 0),
        );
        let _ = release_rx.recv();
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    let before = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        state.config_received && state.config_revision == 7
    });
    assert_eq!(before.config.output.dir, "/tmp/first-daemon");
    let first_epoch = before.config_epoch;
    assert!(first_epoch >= 1);
    let _ = drop_tx.send(());

    let _ = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.connection, ConnectionState::Disconnected { .. })
    });
    session.actions.send(UiAction::Reconnect).unwrap();
    let after = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(
            state.connection,
            ConnectionState::Connected { daemon_pid: 571 }
        ) && state.config_received
            && state.config.output.dir == "/tmp/restarted-daemon"
    });
    assert_eq!(after.config_revision, 0);
    assert_eq!(after.config.output.dir, "/tmp/restarted-daemon");
    assert!(after.config_epoch > first_epoch);

    // A UI model applying this state must adopt the restarted daemon config
    // rather than ignoring revision 0.
    let mut model = vrc_ui::SettingsModel::new(Config::default(), false);
    model.apply_gui_state(&before);
    assert_eq!(model.draft.output.dir, "/tmp/first-daemon");
    model.apply_gui_state(&after);
    assert_eq!(model.draft.output.dir, "/tmp/restarted-daemon");
    assert!(!model.can_save());

    let _ = release_tx.send(());
    drop(session);
    server.join().unwrap();
}

#[test]
fn save_request_lost_on_disconnect_becomes_failed_not_pending() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 572);
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), Config::default(), 0),
        );
        let (_id, command) = next_command_ignoring_diagnostics(&mut conn);
        assert!(matches!(command, DaemonCommand::SaveConfig { .. }));
        drop(conn);
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        state.config_received
    });
    session
        .actions
        .send(UiAction::SaveConfig(Config::default()))
        .unwrap();
    let state = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.connection, ConnectionState::Disconnected { .. })
            && matches!(state.save_status, SaveStatus::Failed { .. })
    });
    assert!(matches!(state.save_status, SaveStatus::Failed { .. }));
    assert!(!matches!(state.save_status, SaveStatus::Pending { .. }));
    drop(session);
    server.join().unwrap();
}

#[test]
fn save_action_while_disconnected_becomes_failed_not_pending() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (drop_tx, drop_rx) = unbounded::<()>();
    let (release_tx, release_rx) = unbounded::<()>();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 573);
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), Config::default(), 0),
        );
        let _ = drop_rx.recv();
        drop(conn);
        let _ = release_rx.recv();
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        state.config_received
    });
    let _ = drop_tx.send(());
    // Server thread drops the connection after receiving drop signal.
    let _ = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.connection, ConnectionState::Disconnected { .. })
    });
    session
        .actions
        .send(UiAction::SaveConfig(Config::default()))
        .unwrap();
    let state = wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.save_status, SaveStatus::Failed { .. })
    });
    assert!(!matches!(state.save_status, SaveStatus::Pending { .. }));

    let _ = release_tx.send(());
    drop(session);
    server.join().unwrap();
}

#[test]
fn close_action_is_local_and_does_not_send_ipc_request() {
    let (dir, endpoint) = test_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (seen_tx, seen_rx) = unbounded::<DaemonCommand>();
    let (release_tx, release_rx) = unbounded::<()>();
    let server = thread::spawn(move || {
        let mut conn = accept_gui(&listener, 562);
        send_frame(
            &mut conn,
            &state_frame(AppSnapshot::default(), Config::default(), 0),
        );
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            match conn.recv(Duration::from_millis(50)) {
                Ok(payload) => {
                    if let Ok(ClientRequest::Command { command, .. }) =
                        serde_json::from_slice::<ClientRequest>(&payload)
                    {
                        let _ = seen_tx.send(command);
                    }
                }
                Err(vrc_ipc::IpcError::Timeout) => {}
                Err(_) => break,
            }
        }
        let _ = release_rx.recv();
    });

    let session = spawn_gui_session(endpoint, false, paths_for(dir.path()), Config::default());
    wait_gui_state(&session.state, Duration::from_secs(2), |state| {
        matches!(state.connection, ConnectionState::Connected { .. })
    });
    session.actions.send(UiAction::Close).unwrap();
    thread::sleep(Duration::from_millis(300));
    assert!(seen_rx.try_recv().is_err());
    let _ = release_tx.send(());
    drop(session);
    server.join().unwrap();
}

#[test]
fn gui_sources_do_not_initialize_gstreamer_or_controller() {
    for source in [
        include_str!("../src/gui/mod.rs"),
        include_str!("../src/gui/client.rs"),
        include_str!("../src/gui/actions.rs"),
        include_str!("../src/gui/focus.rs"),
        include_str!("../src/gui/state.rs"),
    ] {
        assert!(!source.contains("vrc_gstpipe::init("));
        assert!(!source.contains("Controller::new"));
        assert!(!source.contains("build_platform("));
    }
}

fn recording_state() -> State {
    use vrc_core::plan::RecordingPlan;
    use vrc_core::state::{RecordingSession, ResolvedPath};

    let config = Config::default();
    let plan = RecordingPlan::from_config(&config, chrono::Local::now(), Path::new("/tmp/gui"));
    State::Recording(RecordingSession {
        path: PathBuf::from("/tmp/gui/recording.mp4"),
        started_at: chrono::Local::now(),
        plan,
        resolved: ResolvedPath {
            video: "videotestsrc".into(),
            convert: "videoconvert".into(),
            encoder: "x264enc".into(),
            zero_copy: false,
            cpu_fallback: true,
        },
        split_index: 0,
    })
}

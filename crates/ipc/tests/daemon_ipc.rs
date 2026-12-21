// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, bounded};
use vrc_core::config::Config;
use vrc_core::state::{AppSnapshot, ErrorKind, ErrorState};
#[cfg(unix)]
use vrc_ipc::daemon_endpoint;
use vrc_ipc::{
    ClientRequest, CommandError, CommandOutcome, DaemonCommand, FrameConnection, FrameListener,
    IpcError, MAX_FRAME_BYTES, PROTOCOL_VERSION, ServerEvent, ServerFrame, StateFrame, serve,
};

fn fresh_endpoint(_label: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let endpoint = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        daemon_endpoint(dir.path())
    };
    #[cfg(windows)]
    let endpoint = {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let _ = _label;
        PathBuf::from(format!(
            r"\\.\pipe\vrc-stream-recorder-test-{}-{nanos}",
            std::process::id()
        ))
    };
    (dir, endpoint)
}

fn send_request(connection: &mut FrameConnection, request: &ClientRequest) {
    connection
        .send(&serde_json::to_vec(request).unwrap())
        .unwrap();
}

fn recv_server(connection: &mut FrameConnection, timeout: Duration) -> ServerFrame {
    let payload = connection.recv(timeout).unwrap();
    serde_json::from_slice(&payload).unwrap()
}

fn connect_good(endpoint: &Path) -> FrameConnection {
    connect_good_as(endpoint, 4242)
}

fn connect_good_as(endpoint: &Path, pid: u32) -> FrameConnection {
    let mut connection = FrameConnection::connect(endpoint, Duration::from_secs(2)).unwrap();
    send_request(
        &mut connection,
        &ClientRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            kind: vrc_ipc::ClientKind::SettingsGui,
            pid,
        },
    );
    match recv_server(&mut connection, Duration::from_secs(2)) {
        ServerFrame::Hello {
            protocol_version, ..
        } => assert_eq!(protocol_version, PROTOCOL_VERSION),
        other => panic!("expected Hello, got {other:?}"),
    }
    connection
}

fn next_event(events: &Receiver<ServerEvent>, timeout: Duration) -> ServerEvent {
    events
        .recv_timeout(timeout)
        .expect("timed out waiting for server event")
}

fn wait_for_command(events: &Receiver<ServerEvent>, expected: DaemonCommand) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "command event did not arrive");
        match next_event(events, remaining) {
            ServerEvent::Command {
                client,
                request_id,
                command,
            } if command == expected => return client.max(request_id),
            _ => {}
        }
    }
}

fn raw_connect(endpoint: &Path) -> Box<dyn RawPeer> {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        Box::new(UnixStream::connect(endpoint).unwrap())
    }
    #[cfg(windows)]
    {
        use std::fs::OpenOptions;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match OpenOptions::new().read(true).write(true).open(endpoint) {
                Ok(file) => break Box::new(file),
                Err(err) if err.raw_os_error() == Some(231) && Instant::now() < deadline => {
                    // ERROR_PIPE_BUSY: the single pending server instance is
                    // momentarily being handed to another client.
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("failed to open raw pipe: {err}"),
            }
        }
    }
}

trait RawPeer {
    fn write_bytes(&mut self, bytes: &[u8]);
}

#[cfg(unix)]
impl RawPeer for std::os::unix::net::UnixStream {
    fn write_bytes(&mut self, bytes: &[u8]) {
        use std::io::Write;
        self.write_all(bytes).unwrap();
        self.flush().unwrap();
    }
}

#[cfg(windows)]
impl RawPeer for std::fs::File {
    fn write_bytes(&mut self, bytes: &[u8]) {
        use std::io::Write;
        self.write_all(bytes).unwrap();
        self.flush().unwrap();
    }
}

#[test]
fn frame_roundtrip_handles_multiple_frames_and_payloads_larger_than_64k() {
    let (_dir, endpoint) = fresh_endpoint("roundtrip");
    let listener = FrameListener::bind(&endpoint).unwrap();
    let big = vec![b'x'; 200 * 1024];
    let big_reply = vec![b'y'; 180 * 1024];
    let client_endpoint = endpoint.clone();
    let client_big = big.clone();
    let client_reply = big_reply.clone();

    let client = std::thread::spawn(move || {
        let mut connection =
            FrameConnection::connect(&client_endpoint, Duration::from_secs(2)).unwrap();
        connection.send(&client_big).unwrap();
        connection.send(b"second").unwrap();
        assert_eq!(
            connection.recv(Duration::from_secs(2)).unwrap(),
            client_reply
        );
        assert_eq!(connection.recv(Duration::from_secs(2)).unwrap(), b"last");
    });

    let mut server = listener.accept().unwrap();
    assert_eq!(server.recv(Duration::from_secs(2)).unwrap(), big);
    assert_eq!(server.recv(Duration::from_secs(2)).unwrap(), b"second");
    server.send(&big_reply).unwrap();
    server.send(b"last").unwrap();
    client.join().unwrap();
}

#[test]
fn oversized_and_zero_length_frames_are_rejected_without_panicking() {
    let (_dir, endpoint) = fresh_endpoint("badframes");
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (events_tx, events_rx) = bounded(64);
    let _server = serve(listener, PROTOCOL_VERSION, events_tx).unwrap();

    let mut zero = raw_connect(&endpoint);
    zero.write_bytes(&[0, 0, 0, 0]);
    let mut oversized = raw_connect(&endpoint);
    let over = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
    oversized.write_bytes(&over);
    std::thread::sleep(Duration::from_millis(100));

    let mut good = connect_good(&endpoint);
    send_request(
        &mut good,
        &ClientRequest::Command {
            request_id: 1,
            command: DaemonCommand::Start,
        },
    );
    let mut saw_connected = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero());
        match next_event(&events_rx, remaining) {
            ServerEvent::Connected { .. } => saw_connected = true,
            ServerEvent::Command {
                command: DaemonCommand::Start,
                ..
            } => {
                assert!(saw_connected);
                break;
            }
            _ => {}
        }
    }
    drop(zero);
    drop(oversized);
}

#[test]
fn protocol_version_mismatch_is_rejected_and_other_clients_continue() {
    let (_dir, endpoint) = fresh_endpoint("version");
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (events_tx, events_rx) = bounded(64);
    let _server = serve(listener, PROTOCOL_VERSION, events_tx).unwrap();

    let mut wrong = FrameConnection::connect(&endpoint, Duration::from_secs(2)).unwrap();
    send_request(
        &mut wrong,
        &ClientRequest::Hello {
            protocol_version: PROTOCOL_VERSION + 1,
            kind: vrc_ipc::ClientKind::SettingsGui,
            pid: 1,
        },
    );
    match recv_server(&mut wrong, Duration::from_secs(2)) {
        ServerFrame::HelloRejected { reason } => assert!(reason.contains("version")),
        other => panic!("expected HelloRejected, got {other:?}"),
    }

    let mut good = connect_good(&endpoint);
    send_request(
        &mut good,
        &ClientRequest::Command {
            request_id: 9,
            command: DaemonCommand::Stop,
        },
    );
    let mut saw_connected = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match events_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(ServerEvent::Connected { pid, .. }) => {
                assert_eq!(pid, 4242);
                saw_connected = true;
            }
            Ok(ServerEvent::Command {
                command: DaemonCommand::Stop,
                ..
            }) => {
                assert!(saw_connected);
                return;
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    panic!("good client was not accepted after version mismatch");
}

#[test]
fn partial_or_silent_client_does_not_stall_server_events() {
    let (_dir, endpoint) = fresh_endpoint("partial");
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (events_tx, events_rx) = bounded(64);
    let _server = serve(listener, PROTOCOL_VERSION, events_tx).unwrap();

    let mut partial = raw_connect(&endpoint);
    partial.write_bytes(&[0, 0]);
    let _silent = raw_connect(&endpoint);
    let started = Instant::now();

    let mut good = connect_good(&endpoint);
    send_request(
        &mut good,
        &ClientRequest::Command {
            request_id: 21,
            command: DaemonCommand::Start,
        },
    );
    let mut saw_connected = false;
    let deadline = started + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "second client was stalled by partial client"
        );
        match next_event(&events_rx, remaining) {
            ServerEvent::Connected { .. } => saw_connected = true,
            ServerEvent::Command {
                request_id: 21,
                command: DaemonCommand::Start,
                ..
            } => {
                assert!(saw_connected);
                break;
            }
            _ => {}
        }
    }
    drop(partial);
}

#[test]
fn stalled_reader_is_disconnected_without_blocking_server_or_other_client() {
    let (_dir, endpoint) = fresh_endpoint("stalled");
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (events_tx, events_rx) = bounded(128);
    let server = serve(listener, PROTOCOL_VERSION, events_tx).unwrap();

    let stalled = connect_good_as(&endpoint, 1001);
    let stalled_id = match next_event(&events_rx, Duration::from_secs(2)) {
        ServerEvent::Connected { client, pid: 1001 } => client,
        other => panic!("unexpected event {other:?}"),
    };
    let mut healthy = connect_good_as(&endpoint, 1002);
    let healthy_id = match next_event(&events_rx, Duration::from_secs(2)) {
        ServerEvent::Connected { client, pid: 1002 } => client,
        other => panic!("unexpected event {other:?}"),
    };

    let mut huge = StateFrame {
        snapshot: AppSnapshot::default(),
        config: Config::default(),
        config_revision: 1,
    };
    huge.snapshot.last_error = Some(ErrorState {
        kind: ErrorKind::Start,
        message_key: "error.other".to_string(),
        detail: "z".repeat(512 * 1024),
    });

    server.send_state(stalled_id, huge.clone());
    std::thread::sleep(Duration::from_millis(50));

    let started = Instant::now();
    for revision in 2..200 {
        huge.config_revision = revision;
        server.send_state(stalled_id, huge.clone());
    }
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "state pushes blocked on a stalled client: {:?}",
        started.elapsed()
    );

    let small = StateFrame {
        snapshot: AppSnapshot::default(),
        config: Config::default(),
        config_revision: 999,
    };
    let healthy_started = Instant::now();
    server.send_state(healthy_id, small);
    let frame = recv_server(&mut healthy, Duration::from_secs(2));
    assert!(healthy_started.elapsed() < Duration::from_secs(1));
    match frame {
        ServerFrame::State(state) => assert_eq!(state.config_revision, 999),
        other => panic!("expected State, got {other:?}"),
    }

    let disconnected = next_event(&events_rx, Duration::from_secs(4));
    assert_eq!(disconnected, ServerEvent::Disconnected(stalled_id));
    drop(stalled);
    drop(server);
}

#[test]
fn diagnostics_chunks_reassemble_in_order_and_stay_under_frame_limit() {
    let (_dir, endpoint) = fresh_endpoint("diagnostics");
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (events_tx, events_rx) = bounded(64);
    let server = serve(listener, PROTOCOL_VERSION, events_tx).unwrap();
    let mut client = connect_good(&endpoint);

    send_request(
        &mut client,
        &ClientRequest::GetDiagnostics { request_id: 77 },
    );
    let request = loop {
        let event = next_event(&events_rx, Duration::from_secs(2));
        if let ServerEvent::Diagnostics {
            client,
            request_id: 77,
        } = event
        {
            break client;
        }
    };

    let text = "日本語の診断🙂 multi-byte line\n".repeat(60_000);
    server.send_diagnostics(request, 77, &text);

    let mut assembled = String::new();
    let mut last_seq = None;
    loop {
        let payload = client.recv(Duration::from_secs(2)).unwrap();
        assert!(payload.len() + 4 <= MAX_FRAME_BYTES);
        let frame: ServerFrame = serde_json::from_slice(&payload).unwrap();
        match frame {
            ServerFrame::DiagnosticsChunk {
                request_id,
                seq,
                final_chunk,
                text: chunk,
            } => {
                assert_eq!(request_id, 77);
                if let Some(previous) = last_seq {
                    assert_eq!(seq, previous + 1);
                }
                last_seq = Some(seq);
                assembled.push_str(&chunk);
                if final_chunk {
                    break;
                }
            }
            other => panic!("expected diagnostics chunk, got {other:?}"),
        }
    }
    assert_eq!(assembled, text);
}

#[test]
fn duplicate_listener_bind_reports_already_running_without_sending_frames() {
    let (_dir, endpoint) = fresh_endpoint("duplicate");
    let listener = FrameListener::bind(&endpoint).unwrap();
    assert!(matches!(
        FrameListener::bind(&endpoint),
        Err(IpcError::AlreadyRunning)
    ));

    #[cfg(unix)]
    {
        // On Unix the liveness probe made one bare connection with no bytes.
        // It must not carry an application frame.
        let mut probe = listener.accept().unwrap();
        assert!(matches!(
            probe.recv(Duration::from_millis(100)),
            Err(IpcError::Closed) | Err(IpcError::Timeout) | Err(IpcError::Io(_))
        ));
    }

    let connect_endpoint = endpoint.clone();
    let client = std::thread::spawn(move || {
        FrameConnection::connect(&connect_endpoint, Duration::from_secs(2)).unwrap()
    });
    let mut accepted = listener.accept().unwrap();
    let mut client = client.join().unwrap();
    accepted.send(b"server-frame").unwrap();
    assert_eq!(
        client.recv(Duration::from_secs(2)).unwrap(),
        b"server-frame"
    );
    client.send(b"client-frame").unwrap();
    assert_eq!(
        accepted.recv(Duration::from_secs(2)).unwrap(),
        b"client-frame"
    );
}

#[test]
fn command_and_save_response_roundtrip() {
    let (_dir, endpoint) = fresh_endpoint("responses");
    let listener = FrameListener::bind(&endpoint).unwrap();
    let (events_tx, events_rx) = bounded(64);
    let server = serve(listener, PROTOCOL_VERSION, events_tx).unwrap();
    let mut client = connect_good(&endpoint);

    send_request(
        &mut client,
        &ClientRequest::Command {
            request_id: 55,
            command: DaemonCommand::SaveConfig {
                config: Config::default(),
            },
        },
    );
    let _ = wait_for_command(
        &events_rx,
        DaemonCommand::SaveConfig {
            config: Config::default(),
        },
    );
    server.respond(1, 55, Err(CommandError::SaveFailed("disk full".to_owned())));
    match recv_server(&mut client, Duration::from_secs(2)) {
        ServerFrame::Response {
            request_id: 55,
            result: Err(CommandError::SaveFailed(message)),
        } => assert_eq!(message, "disk full"),
        other => panic!("unexpected response {other:?}"),
    }

    send_request(
        &mut client,
        &ClientRequest::Command {
            request_id: 56,
            command: DaemonCommand::Start,
        },
    );
    let _ = wait_for_command(&events_rx, DaemonCommand::Start);
    server.respond(1, 56, Ok(CommandOutcome::Completed));
    match recv_server(&mut client, Duration::from_secs(2)) {
        ServerFrame::Response {
            request_id: 56,
            result: Ok(CommandOutcome::Completed),
        } => {}
        other => panic!("unexpected response {other:?}"),
    }
}

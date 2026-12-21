// SPDX-License-Identifier: GPL-3.0-or-later

//! Test-only fake settings GUI process used by process isolation tests.
//! Built only with the `test-source` feature and never packaged.

use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use vrc_ipc::{
    ClientKind, ClientRequest, FrameConnection, PROTOCOL_VERSION, ServerFrame,
};

fn main() -> ExitCode {
    let mut endpoint: Option<PathBuf> = None;
    let mut ready: Option<PathBuf> = None;
    let mut mode = "hold".to_owned();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--endpoint" => endpoint = args.next().map(PathBuf::from),
            "--ready" => ready = args.next().map(PathBuf::from),
            "hold" | "stall" | "exit" => mode = arg,
            other => {
                eprintln!("vrc-gui-stub: unknown argument {other}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(endpoint) = endpoint else {
        eprintln!("vrc-gui-stub: --endpoint is required");
        return ExitCode::from(2);
    };

    let mut connection = match FrameConnection::connect(&endpoint, Duration::from_secs(3)) {
        Ok(connection) => connection,
        Err(err) => {
            eprintln!("vrc-gui-stub: connect failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let hello = ClientRequest::Hello {
        protocol_version: PROTOCOL_VERSION,
        kind: ClientKind::SettingsGui,
        pid: std::process::id(),
    };
    if let Err(err) = connection.send(&serde_json::to_vec(&hello).unwrap()) {
        eprintln!("vrc-gui-stub: hello send failed: {err}");
        return ExitCode::FAILURE;
    }
    match connection.recv(Duration::from_secs(3)) {
        Ok(payload) => match serde_json::from_slice::<ServerFrame>(&payload) {
            Ok(ServerFrame::Hello { .. }) => {}
            other => {
                eprintln!("vrc-gui-stub: handshake rejected: {other:?}");
                return ExitCode::FAILURE;
            }
        },
        Err(err) => {
            eprintln!("vrc-gui-stub: handshake failed: {err}");
            return ExitCode::FAILURE;
        }
    }
    if let Some(path) = ready {
        let _ = std::fs::write(path, b"connected");
    }

    match mode.as_str() {
        "exit" => ExitCode::SUCCESS,
        "stall" => loop {
            thread::sleep(Duration::from_secs(60));
        },
        _ => {
            let mut next_diagnostics = std::time::Instant::now();
            loop {
                if std::time::Instant::now() >= next_diagnostics {
                    let request = ClientRequest::GetDiagnostics { request_id: 1 };
                    if connection
                        .send(&serde_json::to_vec(&request).unwrap())
                        .is_err()
                    {
                        break;
                    }
                    next_diagnostics = std::time::Instant::now() + Duration::from_millis(500);
                }
                match connection.recv(Duration::from_millis(100)) {
                    Ok(payload) => {
                        if let Ok(ServerFrame::Shutdown) =
                            serde_json::from_slice::<ServerFrame>(&payload)
                        {
                            break;
                        }
                    }
                    Err(vrc_ipc::IpcError::Timeout) => {}
                    Err(_) => break,
                }
            }
            ExitCode::SUCCESS
        }
    }
}

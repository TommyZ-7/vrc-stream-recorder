// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::time::Duration;

#[cfg(unix)]
use vrc_ipc::gui_endpoint;
use vrc_ipc::{FrameListener, GuiFocusRequest, send_focus_request, serve_one_focus_request};

fn fresh_endpoint() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let endpoint = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        gui_endpoint(dir.path())
    };
    #[cfg(windows)]
    let endpoint = {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        PathBuf::from(format!(
            r"\\.\pipe\vrc-stream-recorder-gui-test-{}-{nanos}",
            std::process::id()
        ))
    };
    (dir, endpoint)
}

#[test]
fn focus_request_roundtrip_and_existing_gui_ack() {
    let (_dir, endpoint) = fresh_endpoint();
    let listener = FrameListener::bind(&endpoint).unwrap();
    let client_endpoint = endpoint.clone();
    let client = std::thread::spawn(move || {
        send_focus_request(&client_endpoint, Duration::from_secs(2)).unwrap()
    });

    let mut accepted = listener.accept().unwrap();
    let request = serve_one_focus_request(&mut accepted, Duration::from_secs(2)).unwrap();
    assert_eq!(request, GuiFocusRequest::ShowSettings);
    assert!(client.join().unwrap());
}

#[test]
fn focus_request_returns_false_when_no_gui_is_listening() {
    let (_dir, endpoint) = fresh_endpoint();
    assert!(!send_focus_request(&endpoint, Duration::from_millis(100)).unwrap());
}

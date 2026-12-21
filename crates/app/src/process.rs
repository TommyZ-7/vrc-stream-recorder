// SPDX-License-Identifier: GPL-3.0-or-later

//! Detached child spawning, daemon readiness, and GUI focus launching.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use vrc_ipc::{
    FrameConnection, GuiFocusReply, GuiFocusRequest, IpcError, daemon_endpoint, gui_endpoint,
};

const READY_POLL: Duration = Duration::from_millis(25);
const FOCUS_CONNECT_TIMEOUT: Duration = Duration::from_millis(100);
const FOCUS_ACK_TIMEOUT: Duration = Duration::from_secs(1);
const ENDPOINT_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// A spawned detached child. Dropping it never kills the child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetachedChild {
    pub pid: u32,
}

/// Failure launching or focusing a detached process.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("failed to spawn detached process: {0}")]
    Spawn(#[from] io::Error),
    #[error("timed out waiting for the recording daemon endpoint")]
    Timeout,
    #[error("settings GUI is unresponsive: {0}")]
    Unresponsive(String),
}

/// Spawn a detached child with no inherited stdio and no shell.
///
/// The child is reaped by a small background thread; dropping the returned
/// handle does not terminate it.
pub fn spawn_detached(exe: &Path, args: &[OsString]) -> io::Result<DetachedChild> {
    let (child, _exit_rx) = spawn_detached_watched(exe, args)?;
    Ok(child)
}

fn spawn_detached_watched(
    exe: &Path,
    args: &[OsString],
) -> io::Result<(DetachedChild, Receiver<ExitStatus>)> {
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and has no preconditions in the
        // post-fork child. A failure is reported through `io::Error`.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    let mut child = command.spawn()?;
    let pid = child.id();
    let (exit_tx, exit_rx) = mpsc::channel();
    thread::Builder::new()
        .name("detached-reaper".to_owned())
        .spawn(move || {
            if let Ok(status) = child.wait() {
                let _ = exit_tx.send(status);
            }
        })
        .map_err(io::Error::other)?;
    Ok((DetachedChild { pid }, exit_rx))
}

/// Ensure the daemon/GUI runtime directory exists and is private.
pub fn ensure_runtime_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Whether a daemon endpoint currently accepts a local connection.
pub fn daemon_running(runtime_dir: &Path) -> bool {
    endpoint_reachable(&daemon_endpoint(runtime_dir))
}

fn endpoint_reachable(endpoint: &Path) -> bool {
    match FrameConnection::connect(endpoint, ENDPOINT_PROBE_TIMEOUT) {
        Ok(connection) => {
            drop(connection);
            true
        }
        Err(_) => false,
    }
}

/// Ensure a recording daemon is running and its endpoint is ready.
///
/// If a daemon already owns the endpoint it is reused. Otherwise a detached
/// `--daemon` process is spawned (forwarding only `--test-source`) and the
/// endpoint is polled until `timeout` expires or the child exits.
pub fn ensure_daemon(
    exe: &Path,
    runtime_dir: &Path,
    test_source: bool,
    timeout: Duration,
) -> Result<(), LaunchError> {
    let endpoint = daemon_endpoint(runtime_dir);
    if endpoint_reachable(&endpoint) {
        return Ok(());
    }

    let mut args = vec![OsString::from("--daemon")];
    if test_source {
        args.push(OsString::from("--test-source"));
    }
    let (_child, exit_rx) = spawn_detached_watched(exe, &args)?;
    let deadline = Instant::now() + timeout;
    loop {
        if endpoint_reachable(&endpoint) {
            return Ok(());
        }
        match exit_rx.try_recv() {
            Ok(_) | Err(TryRecvError::Disconnected) => return Err(LaunchError::Timeout),
            Err(TryRecvError::Empty) => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(LaunchError::Timeout);
        }
        thread::sleep(remaining.min(READY_POLL));
    }
}

/// Focus an existing settings GUI or spawn a detached `--settings` process.
///
/// A live but unresponsive GUI is reported as `Unresponsive` without spawning
/// a duplicate window.
pub fn launch_or_focus_settings(exe: &Path, runtime_dir: &Path) -> Result<(), LaunchError> {
    let endpoint = gui_endpoint(runtime_dir);
    match FrameConnection::connect(&endpoint, FOCUS_CONNECT_TIMEOUT) {
        Ok(mut connection) => {
            let payload = serde_json::to_vec(&GuiFocusRequest::ShowSettings)
                .map_err(|err| LaunchError::Unresponsive(err.to_string()))?;
            connection.send(&payload).map_err(|err| {
                LaunchError::Unresponsive(format!("failed to send focus request: {err}"))
            })?;
            match connection.recv(FOCUS_ACK_TIMEOUT) {
                Ok(reply) => match serde_json::from_slice::<GuiFocusReply>(&reply) {
                    Ok(GuiFocusReply::Ack) => Ok(()),
                    Err(err) => Err(LaunchError::Unresponsive(format!(
                        "invalid focus reply: {err}"
                    ))),
                },
                Err(IpcError::Timeout) => Err(LaunchError::Unresponsive(
                    "existing settings GUI did not acknowledge the focus request".to_owned(),
                )),
                Err(err) => Err(LaunchError::Unresponsive(format!(
                    "existing settings GUI did not reply: {err}"
                ))),
            }
        }
        Err(IpcError::Io(err))
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            let _child = spawn_detached(exe, &[OsString::from("--settings")])?;
            Ok(())
        }
        Err(err) => Err(LaunchError::Unresponsive(format!(
            "settings GUI endpoint is unavailable: {err}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrc_ipc::FrameListener;

    fn runtime_dir() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        (dir, runtime)
    }

    #[test]
    fn unresponsive_existing_gui_returns_bounded_without_spawning() {
        let (_dir, runtime) = runtime_dir();
        let endpoint = gui_endpoint(&runtime);
        let listener = FrameListener::bind(&endpoint).unwrap();
        let server = thread::spawn(move || {
            let mut connection = listener.accept().unwrap();
            let _ = connection.recv(Duration::from_secs(2));
        });
        let started = Instant::now();
        let result = launch_or_focus_settings(Path::new("/nonexistent/exe"), &runtime);
        assert!(matches!(result, Err(LaunchError::Unresponsive(_))));
        assert!(started.elapsed() < Duration::from_millis(1600));
        server.join().unwrap();
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn detached_child_has_no_inherited_stdio_and_survives_drop() {
        let dir = tempfile::tempdir().unwrap();
        let marker: std::path::PathBuf = dir.path().join("stdio.txt");
        let script = format!(
            "readlink /proc/$$/fd/0 > '{0}'; readlink /proc/$$/fd/1 >> '{0}'; readlink /proc/$$/fd/2 >> '{0}'; sleep 30",
            marker.display()
        );
        let child = spawn_detached(
            Path::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from(script)],
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let contents = loop {
            if let Ok(text) = std::fs::read_to_string(&marker) {
                if text.lines().count() == 3 {
                    break text;
                }
            }
            assert!(Instant::now() < deadline, "detached child did not start");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(contents.lines().collect::<Vec<_>>(), ["/dev/null"; 3]);
        let proc_path = std::path::PathBuf::from(format!("/proc/{}", child.pid));
        assert!(proc_path.exists());
        let _ = child;
        thread::sleep(Duration::from_millis(50));
        assert!(
            proc_path.exists(),
            "dropping DetachedChild must not kill it"
        );
        let _ = Command::new("kill")
            .args(["-9", &proc_path.file_name().unwrap().to_string_lossy()])
            .status();
    }
}

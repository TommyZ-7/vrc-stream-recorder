// SPDX-License-Identifier: GPL-3.0-or-later

//! Update applier tests. Every command is captured by a fake runner; nothing
//! is installed, no network is used, and no application is restarted.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use semver::Version;
#[cfg(unix)]
use vrc_updater::AppImageApplier;
use vrc_updater::{
    ArchApplier, CommandRunner, DebApplier, TarApplier, UpdateApplier, UpdateAsset, UpdateError,
    UpdateInfo, WindowsInstallerApplier,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

fn info() -> UpdateInfo {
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

fn status(code: i32) -> ExitStatus {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        ExitStatus::from_raw(code << 8)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt as _;
        ExitStatus::from_raw(code as u32)
    }
}

#[derive(Default)]
struct FakeRunner {
    calls: Vec<(String, Vec<String>)>,
    spawns: Vec<(String, Vec<String>)>,
    after_exits: Vec<(String, Vec<String>, Vec<u32>, Duration)>,
    statuses: VecDeque<ExitStatus>,
    fail_spawn: bool,
    fail_after_exit: bool,
}

impl FakeRunner {
    fn with_statuses(statuses: impl IntoIterator<Item = i32>) -> Self {
        Self {
            statuses: statuses.into_iter().map(status).collect(),
            ..Self::default()
        }
    }
}

impl CommandRunner for FakeRunner {
    fn run(&mut self, program: &str, args: &[String]) -> Result<ExitStatus, UpdateError> {
        self.calls.push((program.to_owned(), args.to_vec()));
        Ok(self.statuses.pop_front().unwrap_or_else(|| status(0)))
    }

    fn spawn(&mut self, program: &str, args: &[String]) -> Result<(), UpdateError> {
        self.spawns.push((program.to_owned(), args.to_vec()));
        if self.fail_spawn {
            return Err(UpdateError::Io(std::io::Error::other(
                "simulated spawn failure",
            )));
        }
        Ok(())
    }

    fn spawn_after_exit(
        &mut self,
        program: &str,
        args: &[String],
        wait_pids: &[u32],
        timeout: Duration,
    ) -> Result<(), UpdateError> {
        self.after_exits.push((
            program.to_owned(),
            args.to_vec(),
            wait_pids.to_vec(),
            timeout,
        ));
        if self.fail_after_exit {
            return Err(UpdateError::Io(std::io::Error::other(
                "simulated relaunch failure",
            )));
        }
        Ok(())
    }
}

fn temp_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn windows_applier_uses_silent_installer_args() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "setup.exe", b"installer");
    let mut runner = FakeRunner::default();

    WindowsInstallerApplier
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap();

    assert_eq!(
        runner.calls.len(),
        0,
        "Windows apply must not block on setup"
    );
    assert_eq!(runner.spawns.len(), 1);
    assert_eq!(runner.spawns[0].0, installer.to_string_lossy());
    for expected in [
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/CLOSEAPPLICATIONS",
    ] {
        assert!(
            runner.spawns[0].1.iter().any(|arg| arg == expected),
            "missing {expected}: {:?}",
            runner.spawns[0].1
        );
    }
}

#[test]
fn windows_spawn_failure_keeps_the_installer_for_retry() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "setup.exe", b"installer");
    let mut runner = FakeRunner {
        fail_spawn: true,
        ..FakeRunner::default()
    };

    let error = WindowsInstallerApplier
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap_err();

    assert!(matches!(error, UpdateError::Io(_)));
    assert!(
        installer.exists(),
        "a setup that could not be started must be kept for a manual retry"
    );
}

#[test]
fn windows_applier_does_not_force_close_applications() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "setup.exe", b"installer");
    let mut runner = FakeRunner::default();

    WindowsInstallerApplier
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap();

    assert!(
        runner.spawns[0]
            .1
            .iter()
            .any(|arg| arg == "/CLOSEAPPLICATIONS"),
        "the old instance must close so setup can replace the executable"
    );
    assert!(
        !runner.spawns[0]
            .1
            .iter()
            .any(|arg| arg == "/FORCECLOSEAPPLICATIONS"),
        "setup must not force-kill the updater or unrelated applications"
    );
}

#[test]
fn deb_applier_stages_the_package_for_root_and_restarts() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "update.deb", b"deb");
    let executable = temp.path().join("vrc-stream-recorder");
    let mut runner = FakeRunner::default();

    DebApplier::new(&executable)
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap();

    assert_eq!(runner.calls.len(), 1);
    assert_eq!(runner.calls[0].0, "pkexec");
    let args = &runner.calls[0].1;
    assert_eq!(args[0], "/bin/sh");
    assert_eq!(args[1], "-c");
    assert!(args[2].contains("sha256sum"));
    assert!(args[2].contains("apt-get install -y"));
    assert!(args[2].contains("dpkg -i"));
    assert_eq!(args[3], "vrc-update");
    assert_eq!(args[4], installer.to_string_lossy());
    assert_eq!(args[5], info().asset.sha256);
    assert_eq!(args[6], "/var/tmp");

    assert_eq!(runner.after_exits.len(), 1);
    assert_eq!(runner.after_exits[0].0, executable.to_string_lossy());
    assert_eq!(
        runner.after_exits[0].2,
        vec![1001, 1002],
        "relaunch must wait for daemon and GUI PIDs"
    );
    assert_eq!(runner.after_exits[0].3, Duration::from_secs(120));
}

#[test]
fn deb_failure_after_staged_install_keeps_the_package() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "update.deb", b"deb");
    let executable = temp.path().join("vrc-stream-recorder");
    let mut runner = FakeRunner::with_statuses([1]);

    let error = DebApplier::new(&executable)
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap_err();

    assert!(matches!(error, UpdateError::CommandFailed(_)));
    assert!(installer.exists());
    assert!(runner.after_exits.is_empty());
}

#[test]
fn arch_applier_stages_the_package_for_root_and_restarts() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "update.pkg.tar.zst", b"arch");
    let executable = temp.path().join("vrc-stream-recorder");
    let mut runner = FakeRunner::default();

    ArchApplier::new(&executable)
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap();

    assert_eq!(runner.calls.len(), 1);
    assert_eq!(runner.calls[0].0, "pkexec");
    let args = &runner.calls[0].1;
    assert_eq!(args[0], "/bin/sh");
    assert_eq!(args[1], "-c");
    assert!(args[2].contains("sha256sum"));
    assert!(args[2].contains("pacman -U --noconfirm"));
    assert_eq!(args[3], "vrc-update");
    assert_eq!(args[4], installer.to_string_lossy());
    assert_eq!(args[5], info().asset.sha256);
    assert_eq!(args[6], "/var/tmp");

    assert_eq!(runner.after_exits[0].0, executable.to_string_lossy());
    assert_eq!(runner.after_exits[0].2, vec![1001, 1002]);
}

#[cfg(unix)]
#[test]
fn appimage_replaces_the_executable_restarts_and_removes_the_backup() {
    let temp = tempfile::tempdir().unwrap();
    let executable = temp_file(temp.path(), "VRCStreamRecorder.AppImage", b"old");
    let installer = temp_file(temp.path(), "download.AppImage", b"new");
    let backup = executable.with_extension("old");
    std::fs::write(&backup, b"stale backup").unwrap();
    let mut runner = FakeRunner::default();

    AppImageApplier::new(&executable)
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap();

    assert_eq!(std::fs::read(&executable).unwrap(), b"new");
    let mode = std::fs::metadata(&executable).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert!(
        !backup.exists(),
        "a successful apply must remove the stale .old backup"
    );
    assert!(runner.spawns.is_empty());
    assert_eq!(runner.after_exits[0].0, executable.to_string_lossy());
    assert_eq!(runner.after_exits[0].2, vec![1001, 1002]);
}

#[cfg(unix)]
#[test]
fn appimage_restores_the_backup_when_relaunch_cannot_be_scheduled() {
    let temp = tempfile::tempdir().unwrap();
    let executable = temp_file(temp.path(), "VRCStreamRecorder.AppImage", b"old");
    let installer = temp_file(temp.path(), "download.AppImage", b"new");
    let mut runner = FakeRunner {
        fail_after_exit: true,
        ..FakeRunner::default()
    };

    let error = AppImageApplier::new(&executable)
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap_err();

    assert!(matches!(error, UpdateError::Io(_)));
    assert_eq!(
        std::fs::read(&executable).unwrap(),
        b"old",
        "a relaunch scheduling failure must restore the previous AppImage"
    );
}

#[test]
fn tar_applier_runs_the_helper_with_all_wait_pids() {
    let temp = tempfile::tempdir().unwrap();
    let executable = temp
        .path()
        .join("VRCStreamRecorder/usr/bin/vrc-stream-recorder");
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    std::fs::write(&executable, b"app").unwrap();
    let install_dir = temp.path().join("VRCStreamRecorder");
    let installer = temp_file(temp.path(), "update.tar.gz", b"archive");
    let mut runner = FakeRunner::default();

    TarApplier::new(&executable, &install_dir)
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap();

    assert_eq!(runner.spawns.len(), 1);
    assert_eq!(runner.spawns[0].0, executable.to_string_lossy());
    let args = &runner.spawns[0].1;
    assert_eq!(args[0], "--apply-update");
    assert_eq!(args[1], installer.to_string_lossy());
    assert_eq!(args[2], "--target");
    assert_eq!(args[3], install_dir.to_string_lossy());
    assert_eq!(args[4], "--wait-pid");
    assert_eq!(args[5], "1001");
    assert_eq!(args[6], "--wait-pid");
    assert_eq!(args[7], "1002");
    assert_eq!(args.len(), 8, "all wait PIDs must be forwarded: {args:?}");
}

#[test]
fn tar_applier_keeps_the_archive_when_the_helper_cannot_start() {
    let temp = tempfile::tempdir().unwrap();
    let executable = temp
        .path()
        .join("VRCStreamRecorder/usr/bin/vrc-stream-recorder");
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    std::fs::write(&executable, b"app").unwrap();
    let install_dir = temp.path().join("VRCStreamRecorder");
    let installer = temp_file(temp.path(), "update.tar.gz", b"archive");
    let preserved = installer.with_file_name("update.tar.gz.manual");
    let mut runner = FakeRunner {
        fail_spawn: true,
        ..FakeRunner::default()
    };

    let error = TarApplier::new(&executable, &install_dir)
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap_err();

    let UpdateError::CommandFailed(detail) = error else {
        panic!("expected CommandFailed, got {error:?}");
    };
    assert!(
        detail.contains(&preserved.display().to_string()),
        "{detail}"
    );
    assert!(
        preserved.exists(),
        "the downloaded archive must survive a failed helper launch"
    );
}

#[test]
fn tar_applier_reports_an_unwritable_install_directory() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "update.tar.gz", b"archive");
    let preserved = installer.with_file_name("update.tar.gz.manual");
    let missing = temp.path().join("missing-install");
    let executable = missing.join("vrc-stream-recorder");
    let mut runner = FakeRunner::default();

    let error = TarApplier::new(&executable, &missing)
        .apply(&info(), &installer, &mut runner, &[1001, 1002])
        .unwrap_err();

    let UpdateError::NotWritable(detail) = error else {
        panic!("expected NotWritable, got {error:?}");
    };
    assert!(detail.contains("tar -xzf"), "{detail}");
    assert!(
        detail.contains(&preserved.display().to_string()),
        "{detail}"
    );
    assert!(runner.spawns.is_empty());
    assert!(
        preserved.exists(),
        "the archive named in the manual command must still exist"
    );
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Update applier tests. Every command is captured by a fake runner; nothing
//! is installed, no network is used, and no application is restarted.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use semver::Version;
use vrc_updater::{
    AppImageApplier, ArchApplier, CommandRunner, DebApplier, TarApplier, UpdateApplier,
    UpdateAsset, UpdateError, UpdateInfo, WindowsInstallerApplier,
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
    statuses: VecDeque<ExitStatus>,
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
        .apply(&info(), &installer, &mut runner)
        .unwrap();

    assert_eq!(runner.calls[0].0, installer.to_string_lossy());
    for expected in [
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/CLOSEAPPLICATIONS",
    ] {
        assert!(
            runner.calls[0].1.iter().any(|arg| arg == expected),
            "missing {expected}: {:?}",
            runner.calls[0].1
        );
    }
}

#[test]
fn windows_failure_removes_the_installer() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "setup.exe", b"installer");
    let mut runner = FakeRunner::with_statuses([1]);

    let error = WindowsInstallerApplier
        .apply(&info(), &installer, &mut runner)
        .unwrap_err();

    assert!(matches!(error, UpdateError::CommandFailed(_)));
    assert!(!installer.exists(), "failed installer must be deleted");
}

#[test]
fn deb_applier_falls_back_to_dpkg_and_restarts() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "update.deb", b"deb");
    let executable = temp.path().join("vrc-stream-recorder");
    let mut runner = FakeRunner::with_statuses([1, 0]);

    DebApplier::new(&executable)
        .apply(&info(), &installer, &mut runner)
        .unwrap();

    assert_eq!(runner.calls[0].0, "pkexec");
    assert_eq!(
        runner.calls[0].1,
        [
            "apt-get",
            "install",
            "-y",
            installer.to_string_lossy().as_ref()
        ]
    );
    assert_eq!(runner.calls[1].0, "pkexec");
    assert_eq!(
        runner.calls[1].1,
        ["dpkg", "-i", installer.to_string_lossy().as_ref()]
    );
    assert_eq!(runner.spawns[0].0, executable.to_string_lossy());
}

#[test]
fn deb_failure_after_both_commands_cleans_up() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "update.deb", b"deb");
    let executable = temp.path().join("vrc-stream-recorder");
    let mut runner = FakeRunner::with_statuses([1, 1]);

    let error = DebApplier::new(&executable)
        .apply(&info(), &installer, &mut runner)
        .unwrap_err();

    assert!(matches!(error, UpdateError::CommandFailed(_)));
    assert!(!installer.exists());
    assert!(runner.spawns.is_empty());
}

#[test]
fn arch_applier_uses_pacman_and_restarts() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "update.pkg.tar.zst", b"arch");
    let executable = temp.path().join("vrc-stream-recorder");
    let mut runner = FakeRunner::default();

    ArchApplier::new(&executable)
        .apply(&info(), &installer, &mut runner)
        .unwrap();

    assert_eq!(runner.calls[0].0, "pkexec");
    assert_eq!(
        runner.calls[0].1,
        [
            "pacman",
            "-U",
            "--noconfirm",
            installer.to_string_lossy().as_ref()
        ]
    );
    assert_eq!(runner.spawns[0].0, executable.to_string_lossy());
}

#[cfg(unix)]
#[test]
fn appimage_replaces_the_executable_and_restarts_it() {
    let temp = tempfile::tempdir().unwrap();
    let executable = temp_file(temp.path(), "VRCStreamRecorder.AppImage", b"old");
    let installer = temp_file(temp.path(), "download.AppImage", b"new");
    let mut runner = FakeRunner::default();

    AppImageApplier::new(&executable)
        .apply(&info(), &installer, &mut runner)
        .unwrap();

    assert_eq!(std::fs::read(&executable).unwrap(), b"new");
    let mode = std::fs::metadata(&executable).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert!(executable.with_extension("old").exists());
    assert_eq!(runner.spawns[0].0, executable.to_string_lossy());
}

#[test]
fn tar_applier_runs_the_helper_with_the_wait_pid() {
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
        .apply(&info(), &installer, &mut runner)
        .unwrap();

    assert_eq!(runner.spawns.len(), 1);
    assert_eq!(runner.spawns[0].0, executable.to_string_lossy());
    let args = &runner.spawns[0].1;
    assert_eq!(args[0], "--apply-update");
    assert_eq!(args[1], installer.to_string_lossy());
    assert_eq!(args[2], "--target");
    assert_eq!(args[3], install_dir.to_string_lossy());
    assert_eq!(args[4], "--wait-pid");
    assert_eq!(args[5], std::process::id().to_string());
}

#[test]
fn tar_applier_reports_an_unwritable_install_directory() {
    let temp = tempfile::tempdir().unwrap();
    let installer = temp_file(temp.path(), "update.tar.gz", b"archive");
    let missing = temp.path().join("missing-install");
    let executable = missing.join("vrc-stream-recorder");
    let mut runner = FakeRunner::default();

    let error = TarApplier::new(&executable, &missing)
        .apply(&info(), &installer, &mut runner)
        .unwrap_err();

    let UpdateError::NotWritable(detail) = error else {
        panic!("expected NotWritable, got {error:?}");
    };
    assert!(detail.contains("tar -xzf"), "{detail}");
    assert!(runner.spawns.is_empty());
}

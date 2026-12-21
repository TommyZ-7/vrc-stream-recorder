// SPDX-License-Identifier: GPL-3.0-or-later

//! Applying downloaded updates with the platform's package format.
//!
//! Every applier receives an already verified artifact. Commands are run
//! through [`CommandRunner`] so tests can assert the exact installer arguments
//! without starting a package manager, installing anything, or restarting the
//! application.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::Duration;

use crate::UpdateError;
use crate::client::UpdateInfo;

/// Maximum time a detached restart helper waits for the old process to exit.
///
/// The old process normally exits within a few seconds after the updater
/// returns. The bound keeps a wedged shutdown from leaving a helper behind
/// forever.
const RELAUNCH_WAIT_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs package-manager and helper commands for an update.
pub trait CommandRunner: Send {
    /// Run `program` with `args` and wait for it to exit.
    ///
    /// A non-zero exit status is returned as `Ok(status)`; the applier decides
    /// whether a different command should be tried. Only a failure to start
    /// the program is an error.
    fn run(&mut self, program: &str, args: &[String]) -> Result<ExitStatus, UpdateError>;

    /// Start `program` and return without waiting for it to exit.
    ///
    /// The default implementation is used by the application. Tests override
    /// it so a simulated update never restarts the test binary.
    fn spawn(&mut self, program: &str, args: &[String]) -> Result<(), UpdateError> {
        Command::new(program)
            .args(args)
            .spawn()
            .map(|_child| ())
            .map_err(UpdateError::Io)
    }

    /// Start `program` after all `wait_pids` exit, waiting at most `timeout`
    /// overall, and return without waiting for the new process.
    ///
    /// The restart must not race the old daemon or settings GUI processes:
    /// waiting for a single daemon PID is not enough when a GUI is still
    /// shutting down. On Unix the relaunch runs in a small detached shell
    /// helper so it survives the old processes. Other platforms never use this
    /// path (Windows relaunches from the installer).
    #[cfg(unix)]
    fn spawn_after_exit(
        &mut self,
        program: &str,
        args: &[String],
        wait_pids: &[u32],
        timeout: Duration,
    ) -> Result<(), UpdateError> {
        spawn_after_pids_exit(program, args, wait_pids, timeout)
    }

    /// Fallback for platforms that do not use the detached Unix relauncher.
    #[cfg(not(unix))]
    fn spawn_after_exit(
        &mut self,
        program: &str,
        args: &[String],
        _wait_pids: &[u32],
        _timeout: Duration,
    ) -> Result<(), UpdateError> {
        self.spawn(program, args)
    }
}

/// [`CommandRunner`] backed by [`std::process::Command`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&mut self, program: &str, args: &[String]) -> Result<ExitStatus, UpdateError> {
        Command::new(program)
            .args(args)
            .status()
            .map_err(UpdateError::Io)
    }
}

/// Applies one downloaded update artifact.
pub trait UpdateApplier: Send + Sync {
    /// Replace the running installation with `installer`.
    fn apply(
        &self,
        info: &UpdateInfo,
        installer: &Path,
        runner: &mut dyn CommandRunner,
        wait_pids: &[u32],
    ) -> Result<(), UpdateError>;
}

/// Windows per-user Inno Setup installer.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsInstallerApplier;

impl UpdateApplier for WindowsInstallerApplier {
    fn apply(
        &self,
        _info: &UpdateInfo,
        installer: &Path,
        runner: &mut dyn CommandRunner,
        _wait_pids: &[u32],
    ) -> Result<(), UpdateError> {
        let installer_text = path_text(installer);
        let args = strings(&[
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            // The installer closes the old instance so it can replace the
            // running executable. Its silent [Run] entry starts the new
            // version after setup finishes, so a silent update never leaves
            // the user without a running app.
            "/CLOSEAPPLICATIONS",
        ]);
        // Launch without waiting: the daemon must be able to broadcast
        // Shutdown and exit promptly so the installer can replace the
        // executable. The detached installer owns the remainder of the update
        // and relaunch; a spawn failure is still reported synchronously so
        // the old instance can keep running.
        runner.spawn(&installer_text, &args)?;
        Ok(())
    }
}

/// Linux AppImage self-replacement.
#[derive(Debug, Clone)]
pub struct AppImageApplier {
    executable: PathBuf,
}

impl AppImageApplier {
    /// Replace `executable` and restart it after the swap.
    #[must_use]
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
        }
    }

    /// Build an applier for the currently running AppImage.
    ///
    /// The AppImage runtime sets `APPIMAGE` to the outer image file. Inside
    /// the image, `current_exe` points at the read-only mounted path, so the
    /// environment variable must win when it is present.
    pub fn for_current_exe() -> Result<Self, UpdateError> {
        let executable = std::env::var_os("APPIMAGE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map_or_else(current_exe, Ok)?;
        Ok(Self::new(executable))
    }
}

impl UpdateApplier for AppImageApplier {
    fn apply(
        &self,
        _info: &UpdateInfo,
        installer: &Path,
        runner: &mut dyn CommandRunner,
        wait_pids: &[u32],
    ) -> Result<(), UpdateError> {
        let parent = self
            .executable
            .parent()
            .ok_or_else(|| UpdateError::Unsupported("AppImage executable has no parent".into()))?;
        let backup = self.executable.with_extension("old");
        // A previous successful update normally removes this backup. Removing
        // it here also recovers from a crash between the replace and cleanup.
        if backup.exists() {
            std::fs::remove_file(&backup)?;
        }
        std::fs::copy(&self.executable, &backup)?;

        let mut temp = tempfile::Builder::new()
            .prefix(".vrc-update-")
            .tempfile_in(parent)?;
        std::io::copy(&mut std::fs::File::open(installer)?, &mut temp)?;
        make_executable(temp.path())?;

        let persisted = match temp.persist(&self.executable) {
            Ok(file) => file,
            Err(err) => {
                return Err(UpdateError::Io(err.error));
            }
        };
        drop(persisted);

        let program = path_text(&self.executable);
        if let Err(err) = runner.spawn_after_exit(&program, &[], wait_pids, RELAUNCH_WAIT_TIMEOUT) {
            // The swap succeeded but the new process could not be scheduled.
            // Restore the previous executable so the next launch still works.
            // Renaming is atomic and works while the old inode is running.
            if let Err(restore) = std::fs::rename(&backup, &self.executable) {
                log::warn!(
                    "could not restore AppImage backup {}: {restore}; keeping it for manual recovery",
                    backup.display()
                );
            }
            return Err(err);
        }

        // The old process is still running from the replaced inode, so the
        // backup copy is no longer needed once the relaunch is scheduled.
        if let Err(err) = std::fs::remove_file(&backup) {
            log::warn!(
                "could not remove AppImage update backup {}: {err}",
                backup.display()
            );
        }

        Ok(())
    }
}

/// Ubuntu/Debian package installed through PolicyKit.
#[derive(Debug, Clone)]
pub struct DebApplier {
    executable: PathBuf,
}

impl DebApplier {
    /// Restart `executable` after the package manager finishes.
    #[must_use]
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
        }
    }

    /// Build an applier for the currently running executable.
    pub fn for_current_exe() -> Result<Self, UpdateError> {
        Ok(Self::new(current_exe()?))
    }
}

impl UpdateApplier for DebApplier {
    fn apply(
        &self,
        info: &UpdateInfo,
        installer: &Path,
        runner: &mut dyn CommandRunner,
        wait_pids: &[u32],
    ) -> Result<(), UpdateError> {
        let installer_text = path_text(installer);
        let status = runner.run(
            "pkexec",
            &pkexec_root_install_args(installer, &info.asset.sha256, DEB_INSTALL_COMMAND),
        )?;
        if !status.success() {
            // Keep the downloaded package: it is the only copy the user can
            // retry without downloading the update again.
            return Err(UpdateError::CommandFailed(format!(
                "pkexec staged install of {installer_text}"
            )));
        }

        let program = path_text(&self.executable);
        runner.spawn_after_exit(&program, &[], wait_pids, RELAUNCH_WAIT_TIMEOUT)?;
        Ok(())
    }
}

/// Arch Linux package installed through PolicyKit.
#[derive(Debug, Clone)]
pub struct ArchApplier {
    executable: PathBuf,
}

impl ArchApplier {
    /// Restart `executable` after `pacman` finishes.
    #[must_use]
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
        }
    }

    /// Build an applier for the currently running executable.
    pub fn for_current_exe() -> Result<Self, UpdateError> {
        Ok(Self::new(current_exe()?))
    }
}

impl UpdateApplier for ArchApplier {
    fn apply(
        &self,
        info: &UpdateInfo,
        installer: &Path,
        runner: &mut dyn CommandRunner,
        wait_pids: &[u32],
    ) -> Result<(), UpdateError> {
        let installer_text = path_text(installer);
        let status = runner.run(
            "pkexec",
            &pkexec_root_install_args(installer, &info.asset.sha256, ARCH_INSTALL_COMMAND),
        )?;
        if !status.success() {
            return Err(UpdateError::CommandFailed(format!(
                "pkexec staged install of {installer_text}"
            )));
        }

        let program = path_text(&self.executable);
        runner.spawn_after_exit(&program, &[], wait_pids, RELAUNCH_WAIT_TIMEOUT)?;
        Ok(())
    }
}

/// Portable tar.gz update applied by a helper process after the app exits.
#[derive(Debug, Clone)]
pub struct TarApplier {
    executable: PathBuf,
    install_dir: PathBuf,
}

impl TarApplier {
    /// Use `executable` as the helper and replace `install_dir`.
    #[must_use]
    pub fn new(executable: impl Into<PathBuf>, install_dir: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            install_dir: install_dir.into(),
        }
    }

    /// Build an applier for the current portable installation.
    pub fn for_current_exe() -> Result<Self, UpdateError> {
        let executable = current_exe()?;
        let install_dir = crate::apply::portable_install_dir(&executable);
        Ok(Self::new(executable, install_dir))
    }

    /// Manual command shown when the install directory cannot be replaced.
    #[must_use]
    pub fn manual_command(&self, archive: &Path) -> String {
        format!(
            "tar -xzf {} -C {} --strip-components=1",
            path_text(archive),
            path_text(&self.install_dir)
        )
    }
}

impl UpdateApplier for TarApplier {
    fn apply(
        &self,
        _info: &UpdateInfo,
        installer: &Path,
        runner: &mut dyn CommandRunner,
        wait_pids: &[u32],
    ) -> Result<(), UpdateError> {
        if !is_writable(&self.install_dir) {
            let archive = preserve_failed_archive(installer);
            return Err(UpdateError::NotWritable(format!(
                "{} is not writable. Apply manually with: {}",
                self.install_dir.display(),
                self.manual_command(&archive)
            )));
        }

        let mut args = strings(&[
            "--apply-update",
            &path_text(installer),
            "--target",
            &path_text(&self.install_dir),
        ]);
        for pid in wait_pids {
            args.push("--wait-pid".to_owned());
            args.push(pid.to_string());
        }
        let program = path_text(&self.executable);
        if let Err(err) = runner.spawn(&program, &args) {
            // The helper never consumed the archive. Move it beside the cache
            // entry so the app's generic failed-job cleanup cannot delete the
            // only copy the user can retry manually.
            let archive = preserve_failed_archive(installer);
            return Err(UpdateError::CommandFailed(format!(
                "could not start the update helper: {err}; downloaded update kept at {}",
                archive.display()
            )));
        }
        Ok(())
    }
}

/// Install root for a portable tar.gz layout.
///
/// The archive contains a top-level `VRCStreamRecorder/` directory with the
/// launcher at its root and the binary under `usr/bin`. A manually extracted
/// binary without that layout falls back to the executable's parent.
#[must_use]
pub fn portable_install_dir(executable: &Path) -> PathBuf {
    let Some(parent) = executable.parent() else {
        return executable.to_path_buf();
    };
    if parent.file_name().is_some_and(|name| name == "bin")
        && parent
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "usr")
    {
        return parent
            .parent()
            .and_then(Path::parent)
            .unwrap_or(parent)
            .to_path_buf();
    }
    parent.to_path_buf()
}

/// Shell script used by the root-side package staging step.
///
/// The downloaded package path, its expected SHA-256, and the temporary base
/// directory arrive as positional arguments, never interpolated into the
/// script. Root copies the package into a private `mktemp` directory, verifies
/// the copied bytes again, and only then installs from that path. A package
/// swapped in the user's cache between download verification and `pkexec`
/// therefore fails the root-side hash check instead of being installed.
///
/// The actual root ownership, cleanup, and PolicyKit behavior is not exercised
/// by the unprivileged test suite; see the audit report.
const ROOT_STAGING_SCRIPT: &str = r#"set -eu
src=$1
expected=$2
base=$3
umask 077
dir=$(mktemp -d "$base/vrc-stream-recorder-update.XXXXXXXXXX")
cleanup() { rm -rf -- "$dir"; }
trap cleanup EXIT HUP INT TERM
dest="$dir/package"
install -m 0600 -- "$src" "$dest"
actual=$(sha256sum -- "$dest" | awk '{print $1}')
if [ "$actual" != "$expected" ]; then
    echo "update package checksum mismatch" >&2
    exit 65
fi
"#;

/// Debian/Ubuntu install command run inside [`ROOT_STAGING_SCRIPT`].
const DEB_INSTALL_COMMAND: &str = "apt-get install -y -- \"$dest\" || dpkg -i -- \"$dest\"\n";

/// Arch Linux install command run inside [`ROOT_STAGING_SCRIPT`].
const ARCH_INSTALL_COMMAND: &str = "pacman -U --noconfirm -- \"$dest\"\n";

/// Build the `pkexec` arguments that stage, re-verify, and install a package.
fn pkexec_root_install_args(
    installer: &Path,
    expected_sha256: &str,
    install_command: &str,
) -> Vec<String> {
    let script = format!("{ROOT_STAGING_SCRIPT}{install_command}");
    strings(&[
        "/bin/sh",
        "-c",
        &script,
        "vrc-update",
        &path_text(installer),
        &expected_sha256.to_ascii_lowercase(),
        // Root-owned mktemp directory under a sticky, non-user-private path.
        "/var/tmp",
    ])
}

/// Start `program` after all `wait_pids` exit, or after `timeout` elapses
/// overall.
///
/// `/bin/sh` runs a fixed script; timeout, PID list, executable, and arguments
/// are positional parameters, so paths containing spaces or shell
/// metacharacters are never evaluated as shell syntax. PIDs are passed as
/// separate numeric arguments.
#[cfg(unix)]
fn spawn_after_pids_exit(
    program: &str,
    args: &[String],
    wait_pids: &[u32],
    timeout: Duration,
) -> Result<(), UpdateError> {
    use std::os::unix::process::CommandExt as _;

    const RELAUNCH_SCRIPT: &str = r#"timeout_ms=$1
count=$2
shift 2
pids=""
i=0
while [ "$i" -lt "$count" ]; do
    pids="$pids $1"
    shift
    i=$((i + 1))
done
exe=$1
shift
waited=0
while :; do
    alive=0
    for pid in $pids; do
        if kill -0 "$pid" 2>/dev/null; then
            alive=1
        fi
    done
    if [ "$alive" -eq 0 ]; then
        break
    fi
    if [ "$waited" -ge "$timeout_ms" ]; then
        break
    fi
    sleep 0.1
    waited=$((waited + 100))
done
exec "$exe" "$@"
"#;

    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(RELAUNCH_SCRIPT)
        .arg("vrc-update-relaunch")
        .arg(timeout.as_millis().to_string())
        .arg(wait_pids.len().to_string());
    for pid in wait_pids {
        command.arg(pid.to_string());
    }
    command
        .arg(program)
        .args(args)
        // Keep the helper alive if the old process's terminal goes away.
        .process_group(0);
    command.spawn().map(|_child| ()).map_err(UpdateError::Io)
}

fn current_exe() -> Result<PathBuf, UpdateError> {
    std::env::current_exe().map_err(UpdateError::Io)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Move a failed download to a sibling path that generic cleanup will not
/// remove, and return the path named in the error.
///
/// The app's failed-job cleanup deletes the original download path. Renaming
/// preserves the same bytes under `<name>.manual`, so a manual-recovery
/// command in the returned error remains usable. If the rename fails, the
/// original path is returned and the applier keeps its previous behavior.
fn preserve_failed_archive(installer: &Path) -> PathBuf {
    let Some(file_name) = installer.file_name() else {
        return installer.to_path_buf();
    };
    let mut name = file_name.to_os_string();
    name.push(".manual");
    let preserved = installer.with_file_name(name);
    match std::fs::rename(installer, &preserved) {
        Ok(()) => preserved,
        Err(_) => installer.to_path_buf(),
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".vrc-update-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), UpdateError> {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), UpdateError> {
    Err(UpdateError::Unsupported(
        "AppImage updates require a Unix host".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_install_dir_strips_usr_bin() {
        assert_eq!(
            portable_install_dir(Path::new(
                "/opt/VRCStreamRecorder/usr/bin/vrc-stream-recorder"
            )),
            PathBuf::from("/opt/VRCStreamRecorder")
        );
        assert_eq!(
            portable_install_dir(Path::new("/opt/VRCStreamRecorder/vrc-stream-recorder")),
            PathBuf::from("/opt/VRCStreamRecorder")
        );
    }

    #[test]
    fn root_install_args_keep_user_paths_out_of_the_script() {
        let installer = Path::new("/home/user/Downloads/update $(touch pwned).deb");
        let args = pkexec_root_install_args(installer, &"AB".repeat(32), DEB_INSTALL_COMMAND);

        assert_eq!(args[0], "/bin/sh");
        assert_eq!(args[1], "-c");
        let script = &args[2];
        assert!(script.contains("sha256sum"));
        assert!(script.contains("apt-get install -y"));
        assert!(script.contains("dpkg -i"));
        assert!(
            !script.contains("pwned"),
            "the package path must not be interpolated into the script"
        );
        assert_eq!(args[3], "vrc-update");
        assert_eq!(args[4], installer.to_string_lossy());
        assert_eq!(args[5], "ab".repeat(32));
        assert_eq!(args[6], "/var/tmp");

        let arch = pkexec_root_install_args(installer, &"AB".repeat(32), ARCH_INSTALL_COMMAND);
        assert!(arch[2].contains("pacman -U --noconfirm"));
        assert!(!arch[2].contains("pwned"));
    }

    #[cfg(target_os = "linux")]
    fn fake_package_manager(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let path = dir.join(name);
        std::fs::write(
            &path,
            "#!/bin/sh\nprintf '%s' \"$4\" > \"$VRC_TEST_RECORD\"\ncp \"$4\" \"$VRC_TEST_COPY\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(target_os = "linux")]
    fn run_staging_script(
        script: &str,
        source: &Path,
        expected: &str,
        base: &Path,
        bin: &Path,
        record: &Path,
        copy: &Path,
    ) -> std::process::Output {
        let mut path = bin.as_os_str().to_owned();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        Command::new("sh")
            .arg("-c")
            .arg(script)
            .arg("vrc-update")
            .arg(source)
            .arg(expected)
            .arg(base)
            .env("PATH", path)
            .env("VRC_TEST_RECORD", record)
            .env("VRC_TEST_COPY", copy)
            .current_dir(base)
            .output()
            .unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn root_staging_script_verifies_and_installs_the_copied_package() {
        use crate::checksum_file;

        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        fake_package_manager(&bin, "apt-get");
        // The fallback must not run when apt-get succeeds.
        std::fs::write(bin.join("dpkg"), "#!/bin/sh\nexit 99\n").unwrap();

        let source = temp.path().join("update $(touch pwned).deb");
        std::fs::write(&source, b"verified package bytes").unwrap();
        let expected = checksum_file(&source).unwrap();
        let record = temp.path().join("record");
        let copy = temp.path().join("copy");
        let script = format!("{ROOT_STAGING_SCRIPT}{DEB_INSTALL_COMMAND}");

        let output = run_staging_script(
            &script,
            &source,
            &expected,
            temp.path(),
            &bin,
            &record,
            &copy,
        );
        assert!(
            output.status.success(),
            "staging failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read(&copy).unwrap(), b"verified package bytes");
        let staged = std::fs::read_to_string(&record).unwrap();
        assert!(
            staged.starts_with("/var/tmp/") || staged.starts_with(temp.path().to_str().unwrap()),
            "unexpected staging path: {staged}"
        );
        assert!(
            !Path::new(&staged).exists(),
            "the root staging directory must be cleaned up"
        );
        assert!(
            !temp.path().join("pwned").exists(),
            "the package path was evaluated as shell syntax"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn root_staging_script_rejects_a_swapped_package() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        fake_package_manager(&bin, "apt-get");

        let source = temp.path().join("update.deb");
        std::fs::write(&source, b"swapped package bytes").unwrap();
        let record = temp.path().join("record");
        let copy = temp.path().join("copy");
        let script = format!("{ROOT_STAGING_SCRIPT}{DEB_INSTALL_COMMAND}");

        let output = run_staging_script(
            &script,
            &source,
            &"00".repeat(32),
            temp.path(),
            &bin,
            &record,
            &copy,
        );
        assert_eq!(output.status.code(), Some(65));
        assert!(!record.exists(), "the package manager must not run");
        assert!(!copy.exists());
        assert!(
            !temp.path().read_dir().unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("vrc-stream-recorder-update.")),
            "a rejected package must not leave a staging directory"
        );
    }

    #[test]
    fn failed_archive_is_moved_out_of_the_cleanup_path() {
        let temp = tempfile::tempdir().unwrap();
        let installer = temp.path().join("update.tar.gz");
        std::fs::write(&installer, b"archive").unwrap();

        let preserved = preserve_failed_archive(&installer);

        assert_eq!(preserved, temp.path().join("update.tar.gz.manual"));
        assert!(!installer.exists());
        assert_eq!(std::fs::read(&preserved).unwrap(), b"archive");
    }

    #[cfg(unix)]
    #[test]
    fn relaunch_waits_for_the_old_process_to_exit() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::Instant;

        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("marker");
        let target = temp.path().join("launch.sh");
        std::fs::write(&target, "#!/bin/sh\nprintf 'launched %s' \"$1\" > \"$2\"\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut old = Command::new("sh")
            .arg("-c")
            .arg("sleep 0.8")
            .spawn()
            .unwrap();
        let mut gui = Command::new("sh")
            .arg("-c")
            .arg("sleep 1.4")
            .spawn()
            .unwrap();
        spawn_after_pids_exit(
            &path_text(&target),
            &["ignored".to_owned(), path_text(&marker)],
            &[old.id(), gui.id()],
            Duration::from_secs(10),
        )
        .unwrap();

        std::thread::sleep(Duration::from_millis(150));
        assert!(
            !marker.exists(),
            "the replacement must not start while either old process is alive"
        );
        old.wait().unwrap();
        std::thread::sleep(Duration::from_millis(250));
        assert!(
            !marker.exists(),
            "the replacement must wait for the remaining GUI process too"
        );
        gui.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "launched ignored"
        );
    }

    #[cfg(unix)]
    #[test]
    fn relaunch_timeout_is_bounded() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::Instant;

        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("marker");
        let target = temp.path().join("launch.sh");
        std::fs::write(&target, "#!/bin/sh\n: > \"$1\"\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut old = Command::new("sh")
            .arg("-c")
            .arg("sleep 30")
            .spawn()
            .unwrap();
        let started = Instant::now();
        spawn_after_pids_exit(
            &path_text(&target),
            &[path_text(&marker)],
            &[old.id()],
            Duration::from_millis(300),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(marker.exists(), "the helper never reached the launch step");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the helper ignored its timeout"
        );

        let _ = old.kill();
        let _ = old.wait();
    }
}

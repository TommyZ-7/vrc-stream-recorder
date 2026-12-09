// SPDX-License-Identifier: GPL-3.0-or-later

//! Applying downloaded updates with the platform's package format.
//!
//! Every applier receives an already verified artifact. Commands are run
//! through [`CommandRunner`] so tests can assert the exact installer arguments
//! without starting a package manager, installing anything, or restarting the
//! application.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use crate::UpdateError;
use crate::client::UpdateInfo;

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
    ) -> Result<(), UpdateError> {
        let installer_text = path_text(installer);
        let args = strings(&[
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
        ]);
        let status = runner.run(&installer_text, &args)?;
        if status.success() {
            Ok(())
        } else {
            remove_file(installer);
            Err(UpdateError::CommandFailed(installer_text))
        }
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
    ) -> Result<(), UpdateError> {
        let parent = self
            .executable
            .parent()
            .ok_or_else(|| UpdateError::Unsupported("AppImage executable has no parent".into()))?;
        let backup = self.executable.with_extension("old");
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
        if let Err(err) = runner.spawn(&program, &[]) {
            // The swap succeeded but the new process could not start. Restore
            // the previous executable so the next launch still works.
            let _ = std::fs::copy(&backup, &self.executable);
            return Err(err);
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
        _info: &UpdateInfo,
        installer: &Path,
        runner: &mut dyn CommandRunner,
    ) -> Result<(), UpdateError> {
        let installer_text = path_text(installer);
        let installed = runner.run(
            "pkexec",
            &strings(&["apt-get", "install", "-y", &installer_text]),
        )?;
        let installed = if installed.success() {
            true
        } else {
            runner
                .run("pkexec", &strings(&["dpkg", "-i", &installer_text]))?
                .success()
        };

        if !installed {
            remove_file(installer);
            return Err(UpdateError::CommandFailed(format!(
                "pkexec apt-get install {installer_text}"
            )));
        }

        let program = path_text(&self.executable);
        if let Err(err) = runner.spawn(&program, &[]) {
            remove_file(installer);
            return Err(err);
        }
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
        _info: &UpdateInfo,
        installer: &Path,
        runner: &mut dyn CommandRunner,
    ) -> Result<(), UpdateError> {
        let installer_text = path_text(installer);
        let status = runner.run(
            "pkexec",
            &strings(&["pacman", "-U", "--noconfirm", &installer_text]),
        )?;
        if !status.success() {
            remove_file(installer);
            return Err(UpdateError::CommandFailed(format!(
                "pkexec pacman -U --noconfirm {installer_text}"
            )));
        }

        let program = path_text(&self.executable);
        if let Err(err) = runner.spawn(&program, &[]) {
            remove_file(installer);
            return Err(err);
        }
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
    ) -> Result<(), UpdateError> {
        if !is_writable(&self.install_dir) {
            return Err(UpdateError::NotWritable(format!(
                "{} is not writable. Apply manually with: {}",
                self.install_dir.display(),
                self.manual_command(installer)
            )));
        }

        let args = strings(&[
            "--apply-update",
            &path_text(installer),
            "--target",
            &path_text(&self.install_dir),
            "--wait-pid",
            &std::process::id().to_string(),
        ]);
        let program = path_text(&self.executable);
        if let Err(err) = runner.spawn(&program, &args) {
            remove_file(installer);
            return Err(err);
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

fn current_exe() -> Result<PathBuf, UpdateError> {
    std::env::current_exe().map_err(UpdateError::Io)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn remove_file(path: &Path) {
    let _ = std::fs::remove_file(path);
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
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Update checks, downloads, application, and the persisted check schedule.
//!
//! The updater core verifies the signed manifest and the downloaded artifact.
//! This module connects it to the running package format (installer, AppImage,
//! deb, Arch package, or portable tar.gz) and remembers when the last check
//! ran so a restart does not check again immediately.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use semver::Version;
use vrc_core::config::Config;
use vrc_updater::{
    AppImageApplier, ArchApplier, CommandRunner, DebApplier, SystemCommandRunner, TarApplier,
    UpdateApplier, UpdateClient, UpdateError, UpdateInfo, UpdateTarget, WindowsInstallerApplier,
    default_trusted_keys, portable_install_dir,
};

/// File in the config directory holding the last successful check time.
pub const UPDATE_STATE_FILE: &str = "update-state";
/// Interval between automatic update checks.
pub const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Delay after startup before the first automatic check.
pub const UPDATE_STARTUP_DELAY: Duration = Duration::from_secs(10);

/// Fallback repository when a build did not embed `CARGO_PKG_REPOSITORY`.
const DEFAULT_REPO: &str = "TommyZ-7/vrc-stream-recorder";

/// Operations the controller needs from the updater.
pub trait UpdateBackend: Send {
    /// Check the signed release manifest.
    fn check(&mut self) -> Result<Option<UpdateInfo>, UpdateError>;

    /// Download and verify the artifact for `info`.
    fn download(&mut self, info: &UpdateInfo) -> Result<PathBuf, UpdateError>;

    /// Apply a verified artifact.
    fn apply(&mut self, info: &UpdateInfo, installer: &Path) -> Result<(), UpdateError>;

    /// Whether the controller may delete the artifact after a successful
    /// apply. Portable archives are deleted by the helper after extraction.
    fn removes_installer_on_success(&self) -> bool {
        true
    }
}

/// Production backend: signed HTTP client plus the platform applier.
pub struct ClientUpdateBackend {
    client: UpdateClient,
    applier: Box<dyn UpdateApplier>,
    runner: Box<dyn CommandRunner>,
    download_dir: PathBuf,
    removes_installer: bool,
}

impl ClientUpdateBackend {
    /// Build a backend for `target`, downloading into `cache_dir`.
    pub fn new(
        cache_dir: PathBuf,
        executable: PathBuf,
        target: UpdateTarget,
    ) -> Result<Self, UpdateError> {
        let client = UpdateClient::with_ureq(
            repository(),
            current_version()?,
            target,
            default_trusted_keys()?,
        );
        let (applier, removes_installer): (Box<dyn UpdateApplier>, bool) = match target {
            UpdateTarget::Windows => (Box::new(WindowsInstallerApplier), true),
            UpdateTarget::LinuxAppImage => {
                let image = std::env::var_os("APPIMAGE")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or(executable);
                (Box::new(AppImageApplier::new(image)), true)
            }
            UpdateTarget::LinuxDeb => (Box::new(DebApplier::new(executable)), true),
            UpdateTarget::LinuxArch => (Box::new(ArchApplier::new(executable)), true),
            UpdateTarget::LinuxTar => {
                let install_dir = portable_install_dir(&executable);
                (Box::new(TarApplier::new(executable, install_dir)), false)
            }
        };

        Ok(Self {
            client,
            applier,
            runner: Box::new(SystemCommandRunner),
            download_dir: cache_dir.join("updates"),
            removes_installer,
        })
    }
}

impl UpdateBackend for ClientUpdateBackend {
    fn check(&mut self) -> Result<Option<UpdateInfo>, UpdateError> {
        self.client.check()
    }

    fn download(&mut self, info: &UpdateInfo) -> Result<PathBuf, UpdateError> {
        let name = asset_file_name(&info.asset.url);
        let dest = self.download_dir.join(name);
        self.client.download(info, &dest, &mut |_, _| {})
    }

    fn apply(&mut self, info: &UpdateInfo, installer: &Path) -> Result<(), UpdateError> {
        self.applier.apply(info, installer, self.runner.as_mut())
    }

    fn removes_installer_on_success(&self) -> bool {
        self.removes_installer
    }
}

/// Build the backend for the running executable, if this build can update.
#[must_use]
pub fn platform_backend(cache_dir: PathBuf) -> Option<Box<dyn UpdateBackend>> {
    let executable = std::env::current_exe().ok()?;
    let target = current_update_target();
    match ClientUpdateBackend::new(cache_dir, executable, target) {
        Ok(backend) => Some(Box::new(backend)),
        Err(err) => {
            log::warn!("update backend unavailable: {err}");
            None
        }
    }
}

/// Update target for the package the application is running from.
#[must_use]
pub fn current_update_target() -> UpdateTarget {
    let appimage = std::env::var_os("APPIMAGE").is_some();
    let arch = Path::new("/etc/arch-release").exists();
    let executable = std::env::current_exe().unwrap_or_default();
    detect_update_target(appimage, arch, &executable)
}

/// Pure target detection, exposed for tests.
#[must_use]
pub fn detect_update_target(appimage: bool, arch_release: bool, executable: &Path) -> UpdateTarget {
    if appimage {
        return UpdateTarget::LinuxAppImage;
    }
    if arch_release {
        return UpdateTarget::LinuxArch;
    }
    if executable.parent().is_some_and(|parent| {
        parent == Path::new("/usr/bin") || parent == Path::new("/usr/local/bin")
    }) {
        return UpdateTarget::LinuxDeb;
    }
    UpdateTarget::LinuxTar
}

/// Embedded application version.
pub fn current_version() -> Result<Version, UpdateError> {
    Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|err| UpdateError::Parse(format!("application version: {err}")))
}

/// GitHub `owner/repo` for releases, parsed from the package repository URL.
#[must_use]
pub fn repository() -> String {
    let repository = option_env!("CARGO_PKG_REPOSITORY").unwrap_or(DEFAULT_REPO);
    let repository = repository.trim_end_matches('/');
    let mut parts = repository.rsplit('/');
    match (parts.next(), parts.next()) {
        (Some(name), Some(owner)) => format!("{owner}/{name}"),
        _ => repository.to_owned(),
    }
}

/// Whether a check is due, based on the persisted last check.
#[must_use]
pub fn next_check_delay(last_check: Option<SystemTime>, now: SystemTime) -> Option<Duration> {
    match last_check {
        None => Some(UPDATE_STARTUP_DELAY),
        Some(last) => {
            let elapsed = now.duration_since(last).unwrap_or(UPDATE_CHECK_INTERVAL);
            if elapsed >= UPDATE_CHECK_INTERVAL {
                Some(UPDATE_STARTUP_DELAY)
            } else {
                Some(UPDATE_CHECK_INTERVAL - elapsed)
            }
        }
    }
}

/// Load the last completed check from the config directory.
#[must_use]
pub fn last_update_check(config_dir: &Path) -> Option<SystemTime> {
    let text = std::fs::read_to_string(config_dir.join(UPDATE_STATE_FILE)).ok()?;
    let seconds = text.trim().parse::<u64>().ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// Persist the current time as the last update check.
pub fn record_update_check(config_dir: &Path) -> Result<(), UpdateError> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    std::fs::create_dir_all(config_dir)?;
    let path = config_dir.join(UPDATE_STATE_FILE);
    let temp = config_dir.join(format!(".{UPDATE_STATE_FILE}.tmp"));
    std::fs::write(&temp, format!("{seconds}\n"))?;
    match std::fs::rename(&temp, &path) {
        Ok(()) => Ok(()),
        Err(rename_error) => {
            if path.exists() {
                std::fs::remove_file(&path)?;
                std::fs::rename(&temp, &path)?;
                Ok(())
            } else {
                let _ = std::fs::remove_file(&temp);
                Err(UpdateError::Io(rename_error))
            }
        }
    }
}

/// Whether automatic checks should run for `config` and an installed backend.
#[must_use]
pub fn auto_update_enabled(config: &Config) -> bool {
    config.system.auto_update
}

fn asset_file_name(url: &str) -> String {
    url.rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map_or_else(|| "update".to_owned(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_package_format() {
        let exe = Path::new("/opt/VRCStreamRecorder/usr/bin/vrc-stream-recorder");
        assert_eq!(
            detect_update_target(true, true, exe),
            UpdateTarget::LinuxAppImage
        );
        assert_eq!(
            detect_update_target(false, true, exe),
            UpdateTarget::LinuxArch
        );
        assert_eq!(
            detect_update_target(false, false, Path::new("/usr/bin/vrc-stream-recorder")),
            UpdateTarget::LinuxDeb
        );
        assert_eq!(
            detect_update_target(false, false, exe),
            UpdateTarget::LinuxTar
        );
    }

    #[test]
    fn repository_contains_owner_and_name() {
        let repo = repository();
        assert!(repo.contains('/'), "{repo}");
        assert!(repo.ends_with("vrc-stream-recorder"), "{repo}");
    }

    #[test]
    fn next_check_delay_honors_the_interval_and_startup_delay() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert_eq!(next_check_delay(None, now), Some(UPDATE_STARTUP_DELAY));
        assert_eq!(
            next_check_delay(Some(now - Duration::from_secs(60)), now),
            Some(UPDATE_CHECK_INTERVAL - Duration::from_secs(60))
        );
        assert_eq!(
            next_check_delay(Some(now - UPDATE_CHECK_INTERVAL), now),
            Some(UPDATE_STARTUP_DELAY)
        );
    }

    #[test]
    fn state_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert!(last_update_check(dir.path()).is_none());
        record_update_check(dir.path()).unwrap();
        assert!(last_update_check(dir.path()).is_some());
    }

    #[test]
    fn asset_name_is_the_url_file_name() {
        assert_eq!(
            asset_file_name("https://example/VRCStreamRecorder.AppImage"),
            "VRCStreamRecorder.AppImage"
        );
        assert_eq!(asset_file_name(""), "update");
    }
}

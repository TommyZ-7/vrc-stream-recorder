// SPDX-License-Identifier: GPL-3.0-or-later

//! Update checks, downloads, application, and the persisted check schedule.
//!
//! The updater core verifies the signed manifest and the downloaded artifact.
//! This module connects it to the running package format (installer, AppImage,
//! deb, Arch package, or portable tar.gz) and remembers when the last check
//! ran so a restart does not check again immediately.
//!
//! Network and package-manager work runs on a dedicated worker thread
//! ([`UpdateService`]). The controller only submits jobs and polls their
//! results from `Command::Tick`, so a slow mirror or installer can never block
//! Stop, Quit, or recording maintenance.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, unbounded};
use semver::Version;
use vrc_core::config::Config;
use vrc_updater::{
    AppImageApplier, ArchApplier, CommandRunner, DebApplier, SystemCommandRunner, TarApplier,
    UpdateApplier, UpdateClient, UpdateError, UpdateInfo, UpdateTarget, WindowsInstallerApplier,
    default_trusted_keys, portable_install_dir,
};

/// Connected settings-GUI process IDs shared with the updater.
///
/// The daemon registers each accepted GUI PID on connect and removes it on
/// disconnect. Update helpers wait for both the daemon and these GUI PIDs
/// before relaunching the new version.
#[derive(Debug, Clone, Default)]
pub struct GuiRegistry {
    pids: Arc<Mutex<BTreeMap<u32, usize>>>,
}

impl GuiRegistry {
    /// Create an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one connected GUI process.
    pub fn register(&self, pid: u32) {
        let mut pids = self
            .pids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *pids.entry(pid).or_insert(0) += 1;
    }

    /// Remove one disconnected GUI process.
    pub fn unregister(&self, pid: u32) {
        let mut pids = self
            .pids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = pids.get_mut(&pid) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                pids.remove(&pid);
            }
        }
    }

    /// Snapshot of currently connected GUI PIDs in deterministic order.
    #[must_use]
    pub fn snapshot(&self) -> Vec<u32> {
        self.pids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .copied()
            .collect()
    }
}

/// Build the wait list for relaunch: daemon PID plus registered GUI PIDs.
#[must_use]
pub fn relaunch_wait_pids(daemon_pid: u32, gui: &GuiRegistry) -> Vec<u32> {
    let mut pids = gui.snapshot();
    pids.push(daemon_pid);
    pids.sort_unstable();
    pids.dedup();
    pids
}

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

/// One job submitted to the updater worker.
#[derive(Debug)]
pub enum UpdateJob {
    /// Check the signed manifest. `manual` selects the notification behavior.
    Check {
        /// Whether the check was requested by the user.
        manual: bool,
    },
    /// Download and apply a verified update.
    Apply {
        /// Update selected by the signed manifest.
        info: UpdateInfo,
    },
}

/// Result of one updater job, polled by the controller on `Tick`.
#[derive(Debug)]
pub enum UpdateOutcome {
    /// The manifest check finished.
    Check {
        /// Whether the check was requested by the user.
        manual: bool,
        /// Signed check result.
        result: Result<Option<UpdateInfo>, UpdateError>,
    },
    /// The download/apply job finished.
    Apply {
        /// Update that was being applied.
        info: UpdateInfo,
        /// Download, verification, or installer result.
        result: Result<(), UpdateError>,
    },
}

/// Dedicated updater worker.
///
/// The backend moves onto the worker thread, which serializes checks and
/// apply jobs. Dropping the service closes the job channel and detaches the
/// worker: an in-flight download or installer must never delay application
/// shutdown. The process owns the worker for its whole lifetime.
pub struct UpdateService {
    jobs: Sender<UpdateJob>,
    outcomes: Receiver<UpdateOutcome>,
    _worker: JoinHandle<()>,
}

impl UpdateService {
    /// Spawn a worker owning `backend`.
    #[must_use]
    pub fn spawn(mut backend: Box<dyn UpdateBackend>) -> UpdateService {
        let (jobs, job_rx) = unbounded::<UpdateJob>();
        let (outcome_tx, outcomes) = unbounded::<UpdateOutcome>();

        let worker = thread::Builder::new()
            .name("vrc-update-worker".to_owned())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let outcome = match job {
                        UpdateJob::Check { manual } => UpdateOutcome::Check {
                            manual,
                            result: backend.check(),
                        },
                        UpdateJob::Apply { info } => {
                            let result = download_and_apply(backend.as_mut(), &info);
                            UpdateOutcome::Apply { info, result }
                        }
                    };
                    if outcome_tx.send(outcome).is_err() {
                        break;
                    }
                }
            })
            .expect("failed to spawn the updater worker");

        UpdateService {
            jobs,
            outcomes,
            _worker: worker,
        }
    }

    /// Submit a manifest check. Returns `false` when the worker is gone.
    pub fn check(&self, manual: bool) -> bool {
        self.jobs.send(UpdateJob::Check { manual }).is_ok()
    }

    /// Submit a download/apply job. Returns `false` when the worker is gone.
    pub fn apply(&self, info: UpdateInfo) -> bool {
        self.jobs.send(UpdateJob::Apply { info }).is_ok()
    }

    /// Poll the next completed job without blocking.
    pub fn try_next(&self) -> Option<UpdateOutcome> {
        self.outcomes.try_recv().ok()
    }
}

/// Download, verify, and apply `info`, removing the artifact when appropriate.
fn download_and_apply(
    backend: &mut dyn UpdateBackend,
    info: &UpdateInfo,
) -> Result<(), UpdateError> {
    let installer = backend.download(info)?;
    let removes_installer = backend.removes_installer_on_success();
    let result = backend.apply(info, &installer);
    if result.is_err() || removes_installer {
        let _ = std::fs::remove_file(&installer);
    }
    result
}

/// Production backend: signed HTTP client plus the platform applier.
pub struct ClientUpdateBackend {
    client: UpdateClient,
    applier: Box<dyn UpdateApplier>,
    runner: Box<dyn CommandRunner>,
    download_dir: PathBuf,
    removes_installer: bool,
    gui_registry: GuiRegistry,
}

impl ClientUpdateBackend {
    /// Build a backend for `target`, downloading into `cache_dir`.
    pub fn new(
        cache_dir: PathBuf,
        executable: PathBuf,
        target: UpdateTarget,
        gui_registry: GuiRegistry,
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
            gui_registry,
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
        let wait_pids = relaunch_wait_pids(std::process::id(), &self.gui_registry);
        self.applier
            .apply(info, installer, self.runner.as_mut(), &wait_pids)
    }

    fn removes_installer_on_success(&self) -> bool {
        self.removes_installer
    }
}

/// Build the backend for the running executable, if this build can update.
#[must_use]
pub fn platform_backend(cache_dir: PathBuf) -> Option<Box<dyn UpdateBackend>> {
    platform_backend_with_registry(cache_dir, GuiRegistry::default())
}

/// Build the update backend bound to the daemon's connected-GUI registry.
#[must_use]
pub fn platform_backend_with_registry(
    cache_dir: PathBuf,
    gui_registry: GuiRegistry,
) -> Option<Box<dyn UpdateBackend>> {
    let executable = std::env::current_exe().ok()?;
    let target = current_update_target();
    match ClientUpdateBackend::new(cache_dir, executable, target, gui_registry) {
        Ok(backend) => Some(Box::new(backend)),
        Err(err) => {
            log::warn!("update backend unavailable: {err}");
            None
        }
    }
}

/// Update target for the package the application is running from.
#[cfg(target_os = "windows")]
#[must_use]
pub fn current_update_target() -> UpdateTarget {
    // Windows updates are always the per-user installer. Never inspect Linux
    // package markers on this target.
    UpdateTarget::Windows
}

/// Update target for the package the application is running from.
#[cfg(not(target_os = "windows"))]
#[must_use]
pub fn current_update_target() -> UpdateTarget {
    let appimage = std::env::var_os("APPIMAGE").is_some_and(|value| !value.is_empty());
    let arch = Path::new("/etc/arch-release").exists();
    let wrapper_installed = [
        "/usr/bin/vrc-stream-recorder",
        "/usr/local/bin/vrc-stream-recorder",
    ]
    .iter()
    .any(|path| Path::new(path).exists());
    let package_format = std::env::var("VRC_STREAM_RECORDER_PACKAGE_FORMAT").ok();
    let executable = std::env::current_exe().unwrap_or_default();
    detect_update_target_for(
        HostOs::Linux,
        appimage,
        arch,
        wrapper_installed,
        package_format.as_deref(),
        &executable,
    )
}

/// Linux package detection for the running executable, exposed for tests.
///
/// Kept for compatibility with callers that only have the package markers; a
/// Windows build never calls it.
#[cfg(not(target_os = "windows"))]
#[must_use]
pub fn detect_update_target(appimage: bool, arch_release: bool, executable: &Path) -> UpdateTarget {
    // The historical helper assumed packaged installs; production detection
    // checks the real marker files instead.
    detect_update_target_for(
        HostOs::Linux,
        appimage,
        arch_release,
        true,
        None,
        executable,
    )
}

/// Windows always updates through the per-user installer.
#[cfg(target_os = "windows")]
#[must_use]
pub fn detect_update_target(
    _appimage: bool,
    _arch_release: bool,
    _executable: &Path,
) -> UpdateTarget {
    UpdateTarget::Windows
}

/// Host family considered by [`detect_update_target_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_os = "windows", allow(dead_code))]
enum HostOs {
    Linux,
    Windows,
}

/// Pure target detection, exposed for tests.
///
/// Windows is decided before any Linux marker so a test or a misconfigured
/// environment that happens to provide `APPIMAGE` or `/etc/arch-release`
/// cannot select a Linux package format there. On Linux, precedence is
/// AppImage, Arch, deb, then portable tar. A deb wrapper executes the private
/// binary under `/opt/vrc-stream-recorder`, and older wrappers may export
/// `VRC_STREAM_RECORDER_PACKAGE_FORMAT`.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn detect_update_target_for(
    host: HostOs,
    appimage: bool,
    arch_release: bool,
    wrapper_installed: bool,
    package_format: Option<&str>,
    executable: &Path,
) -> UpdateTarget {
    if host == HostOs::Windows {
        return UpdateTarget::Windows;
    }
    if appimage {
        return UpdateTarget::LinuxAppImage;
    }
    if arch_release {
        return UpdateTarget::LinuxArch;
    }
    if package_format.is_some_and(|format| format.eq_ignore_ascii_case("deb")) {
        return UpdateTarget::LinuxDeb;
    }

    let private_binary = executable.starts_with("/opt/vrc-stream-recorder");
    let installed_binary = executable == Path::new("/usr/bin/vrc-stream-recorder")
        || executable == Path::new("/usr/local/bin/vrc-stream-recorder");
    if private_binary || (wrapper_installed && installed_binary) {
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
    fn gui_registry_tracks_and_deduplicates_wait_pids() {
        let registry = GuiRegistry::new();
        registry.register(3002);
        registry.register(3001);
        registry.register(3002);
        assert_eq!(registry.snapshot(), vec![3001, 3002]);
        assert_eq!(relaunch_wait_pids(100, &registry), vec![100, 3001, 3002]);
        registry.unregister(3002);
        assert_eq!(registry.snapshot(), vec![3001, 3002]);
        registry.unregister(3002);
        assert_eq!(registry.snapshot(), vec![3001]);
        assert_eq!(relaunch_wait_pids(100, &registry), vec![100, 3001]);
    }

    #[test]
    fn windows_target_never_uses_linux_markers() {
        let exe = Path::new("C:\\Program Files\\VRC Stream Recorder\\vrc-stream-recorder.exe");
        assert_eq!(
            detect_update_target_for(HostOs::Windows, true, true, true, Some("deb"), exe),
            UpdateTarget::Windows
        );
        assert_eq!(
            detect_update_target_for(HostOs::Windows, false, false, false, None, exe),
            UpdateTarget::Windows
        );
    }

    #[test]
    fn detects_the_package_format() {
        let exe = Path::new("/opt/vrc-stream-recorder/usr/bin/vrc-stream-recorder");
        assert_eq!(
            detect_update_target_for(HostOs::Linux, true, true, true, None, exe),
            UpdateTarget::LinuxAppImage
        );
        assert_eq!(
            detect_update_target_for(HostOs::Linux, false, true, true, None, exe),
            UpdateTarget::LinuxArch,
            "Arch must win over the shared /opt private runtime"
        );
        assert_eq!(
            detect_update_target_for(HostOs::Linux, false, false, true, None, exe),
            UpdateTarget::LinuxDeb
        );
        assert_eq!(
            detect_update_target_for(
                HostOs::Linux,
                false,
                false,
                false,
                Some("deb"),
                Path::new("/home/user/target/release/vrc-stream-recorder")
            ),
            UpdateTarget::LinuxDeb,
            "the package wrapper may export its format explicitly"
        );
        assert_eq!(
            detect_update_target_for(
                HostOs::Linux,
                false,
                false,
                true,
                None,
                Path::new("/usr/bin/vrc-stream-recorder")
            ),
            UpdateTarget::LinuxDeb
        );
        assert_eq!(
            detect_update_target_for(
                HostOs::Linux,
                false,
                false,
                false,
                None,
                Path::new("/home/user/target/release/vrc-stream-recorder")
            ),
            UpdateTarget::LinuxTar
        );
    }

    #[test]
    fn an_unrelated_installed_wrapper_does_not_override_a_portable_build() {
        assert_eq!(
            detect_update_target_for(
                HostOs::Linux,
                false,
                false,
                true,
                None,
                Path::new("/home/user/VRCStreamRecorder/usr/bin/vrc-stream-recorder")
            ),
            UpdateTarget::LinuxTar
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn the_binary_reports_the_windows_target() {
        assert_eq!(current_update_target(), UpdateTarget::Windows);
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

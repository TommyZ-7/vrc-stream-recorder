// SPDX-License-Identifier: GPL-3.0-or-later

//! XDG base-directory resolution for Linux.

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use vrc_platform::{AppPaths, PlatformError};

/// Name of the application directory inside the XDG config and cache roots.
const APP_DIR: &str = "vrc-stream-recorder";

/// File name of the persisted configuration.
const CONFIG_FILE: &str = "config.toml";

/// File name of the XDG autostart entry. The name matches the application ID.
const AUTOSTART_FILE: &str = "io.github.tommyz7.VRCStreamRecorder.desktop";

/// Prefix of the per-user runtime directory used when `XDG_RUNTIME_DIR` is
/// unset. The shared `/tmp` root is never used directly.
const FALLBACK_RUNTIME_PREFIX: &str = "vrc-stream-recorder-";

/// Permissions required on the private runtime directory.
const RUNTIME_DIR_MODE: u32 = 0o700;

/// Maximum time `xdg-open` may take before the launch is considered failed.
const OPEN_FOLDER_TIMEOUT: Duration = Duration::from_secs(3);

/// XDG base directories used by the application.
///
/// The struct stores the resolved directories rather than re-reading the
/// environment on every call, so an application sees one consistent snapshot
/// for its whole lifetime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxPaths {
    config_dir: PathBuf,
    cache_dir: PathBuf,
    runtime_dir: PathBuf,
    videos_dir: PathBuf,
    autostart_file: PathBuf,
}

impl LinuxPaths {
    /// Resolve the directories from `$XDG_*` variables and `$HOME`.
    pub fn from_env() -> Self {
        let home = directories::BaseDirs::new()
            .map(|dirs| dirs.home_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/"));

        let config_home = env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let cache_home = env_path("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));
        let videos_home = resolve_videos_dir(
            &home,
            env_path("XDG_VIDEOS_DIR"),
            directories::UserDirs::new().and_then(|dirs| dirs.video_dir().map(Path::to_path_buf)),
        );
        let runtime_dir =
            env_path("XDG_RUNTIME_DIR").unwrap_or_else(|| fallback_runtime_dir(&home));

        Self::with_homes(config_home, cache_home, videos_home, runtime_dir)
    }

    /// Build paths rooted at `root`, mirroring the real XDG layout for tests.
    pub fn for_test(root: &Path) -> Self {
        Self::with_homes(
            root.join(".config"),
            root.join(".cache"),
            root.join("Videos"),
            root.to_path_buf(),
        )
    }

    fn with_homes(
        config_home: PathBuf,
        cache_home: PathBuf,
        videos_home: PathBuf,
        runtime_dir: PathBuf,
    ) -> Self {
        Self {
            config_dir: config_home.join(APP_DIR),
            cache_dir: cache_home.join(APP_DIR),
            runtime_dir,
            videos_dir: videos_home.join("VRChat"),
            autostart_file: config_home.join("autostart").join(AUTOSTART_FILE),
        }
    }

    /// Path of the application's `config.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join(CONFIG_FILE)
    }

    /// Path of the XDG autostart desktop entry.
    pub fn autostart_file(&self) -> PathBuf {
        self.autostart_file.clone()
    }
}

impl AppPaths for LinuxPaths {
    fn config_dir(&self) -> PathBuf {
        self.config_dir.clone()
    }

    fn cache_dir(&self) -> PathBuf {
        self.cache_dir.clone()
    }

    fn runtime_dir(&self) -> PathBuf {
        self.runtime_dir.clone()
    }

    fn default_videos_dir(&self) -> PathBuf {
        self.videos_dir.clone()
    }

    fn open_folder(&self, path: &Path) -> Result<(), PlatformError> {
        if !path.is_dir() {
            return Err(PlatformError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is not an existing directory", path.display()),
            )));
        }

        let mut child = Command::new("xdg-open")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|source| PlatformError::Command {
                command: "xdg-open".to_owned(),
                source,
            })?;

        // `xdg-open` normally exits as soon as it has handed the path to the
        // desktop's file manager. Waiting briefly lets a missing handler or a
        // broken association surface as an error instead of a silent success,
        // while a wedged helper still cannot block the shell indefinitely.
        let deadline = Instant::now() + OPEN_FOLDER_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => {
                    return Err(PlatformError::Command {
                        command: "xdg-open".to_owned(),
                        source: io::Error::other(format!("exited with {status}")),
                    });
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(PlatformError::Command {
                        command: "xdg-open".to_owned(),
                        source: io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("did not exit within {OPEN_FOLDER_TIMEOUT:?}"),
                        ),
                    });
                }
                Err(source) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(PlatformError::Io(source));
                }
            }
        }
    }
}

/// Resolve the user's Videos directory.
///
/// `$XDG_VIDEOS_DIR` is not exported by most desktops; the XDG user-dirs
/// database is the authoritative source for localized names such as
/// `~/ビデオ`. `~/Videos` is the last-resort default.
fn resolve_videos_dir(
    home: &Path,
    xdg_videos: Option<PathBuf>,
    known_videos: Option<PathBuf>,
) -> PathBuf {
    xdg_videos
        .or(known_videos)
        .unwrap_or_else(|| home.join("Videos"))
}

/// Return a private runtime directory when `XDG_RUNTIME_DIR` is unset.
///
/// The shared `/tmp` root is world-writable, so the socket must live in a
/// per-UID directory. The directory is created with mode 0700 and validated
/// (directory, not a symlink, owned by the current user, no group/other
/// access). If that is impossible, fall back to a private directory under the
/// user's cache root; the caller may still fail to bind, which is handled
/// without crashing.
fn fallback_runtime_dir(home: &Path) -> PathBuf {
    fallback_runtime_dir_in(Path::new("/tmp"), home)
}

/// Fallback implementation with an explicit temp root so tests stay isolated.
fn fallback_runtime_dir_in(tmp_root: &Path, home: &Path) -> PathBuf {
    let uid = current_uid();

    if let Some(uid) = uid {
        let dir = tmp_root.join(format!("{FALLBACK_RUNTIME_PREFIX}{uid}"));
        if ensure_private_dir(&dir, uid).is_ok() {
            return dir;
        }
    }

    let dir = home.join(".cache").join(APP_DIR).join("run");
    if let Some(uid) = uid {
        let _ = ensure_private_dir(&dir, uid);
    }
    dir
}

/// Current effective UID.
fn current_uid() -> Option<u32> {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    Some(unsafe { libc::geteuid() })
}

/// Create `dir` if needed and require a private, user-owned real directory.
fn ensure_private_dir(dir: &Path, uid: u32) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) => validate_owned_dir(dir, &metadata, uid)?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            match fs::DirBuilder::new()
                .recursive(true)
                .mode(RUNTIME_DIR_MODE)
                .create(dir)
            {
                Ok(()) => {}
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(create_err) => return Err(create_err),
            }
            let metadata = fs::symlink_metadata(dir)?;
            validate_owned_dir(dir, &metadata, uid)?;
        }
        Err(err) => return Err(err),
    }

    // An existing directory owned by the user may still carry a looser mode
    // from an earlier version; tighten it before it holds the socket.
    fs::set_permissions(dir, fs::Permissions::from_mode(RUNTIME_DIR_MODE))?;
    let metadata = fs::symlink_metadata(dir)?;
    validate_owned_dir(dir, &metadata, uid)?;
    validate_private_mode(dir, &metadata)
}

/// Reject symlinks, non-directories, and foreign owners.
fn validate_owned_dir(dir: &Path, metadata: &fs::Metadata, uid: u32) -> io::Result<()> {
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a private directory", dir.display()),
        ));
    }
    if metadata.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is owned by uid {}", dir.display(), metadata.uid()),
        ));
    }

    Ok(())
}

/// Reject directories that are readable or traversable by other users.
fn validate_private_mode(dir: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is accessible by other users", dir.display()),
        ));
    }

    Ok(())
}

/// Read an absolute XDG path from the environment.
///
/// The XDG base-directory specification requires absolute paths; an empty or
/// relative value is treated as unset.
fn env_path(var: &str) -> Option<PathBuf> {
    env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_videos_dir_is_videos_vrchat() {
        let dir = tempfile::tempdir().unwrap();
        let p = LinuxPaths::for_test(dir.path());
        assert_eq!(p.default_videos_dir(), dir.path().join("Videos/VRChat"));
    }

    #[test]
    fn config_and_cache_dirs_are_under_test_root() {
        let dir = tempfile::tempdir().unwrap();
        let p = LinuxPaths::for_test(dir.path());
        assert_eq!(
            p.config_file(),
            dir.path().join(".config/vrc-stream-recorder/config.toml")
        );
        assert_eq!(p.cache_dir(), dir.path().join(".cache/vrc-stream-recorder"));
    }

    #[test]
    fn autostart_file_lives_in_xdg_autostart_directory() {
        let dir = tempfile::tempdir().unwrap();
        let p = LinuxPaths::for_test(dir.path());
        assert_eq!(
            p.autostart_file(),
            dir.path()
                .join(".config/autostart/io.github.tommyz7.VRCStreamRecorder.desktop")
        );
    }

    #[test]
    fn runtime_dir_is_the_test_root() {
        let dir = tempfile::tempdir().unwrap();
        let p = LinuxPaths::for_test(dir.path());
        assert_eq!(p.runtime_dir(), dir.path());
    }

    #[test]
    fn videos_dir_prefers_xdg_then_known_dir_then_home() {
        let home = Path::new("/home/user");

        assert_eq!(
            resolve_videos_dir(
                home,
                Some(PathBuf::from("/localized/ビデオ")),
                Some(PathBuf::from("/known/Videos"))
            ),
            PathBuf::from("/localized/ビデオ")
        );
        assert_eq!(
            resolve_videos_dir(home, None, Some(PathBuf::from("/known/Videos"))),
            PathBuf::from("/known/Videos")
        );
        assert_eq!(
            resolve_videos_dir(home, None, None),
            PathBuf::from("/home/user/Videos")
        );
    }

    #[test]
    fn fallback_runtime_dir_is_private_and_per_uid() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let uid = current_uid().unwrap();

        let dir = fallback_runtime_dir_in(tmp.path(), home.path());

        assert_eq!(
            dir,
            tmp.path().join(format!("{FALLBACK_RUNTIME_PREFIX}{uid}"))
        );
        let metadata = std::fs::symlink_metadata(&dir).unwrap();
        assert!(metadata.is_dir());
        assert_eq!(metadata.uid(), uid);
        assert_eq!(metadata.permissions().mode() & 0o777, RUNTIME_DIR_MODE);
    }

    #[test]
    fn fallback_runtime_dir_avoids_a_symlinked_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let uid = current_uid().unwrap();
        let attacker = tmp.path().join("attacker");
        std::fs::create_dir(&attacker).unwrap();
        std::os::unix::fs::symlink(
            &attacker,
            tmp.path().join(format!("{FALLBACK_RUNTIME_PREFIX}{uid}")),
        )
        .unwrap();

        let dir = fallback_runtime_dir_in(tmp.path(), home.path());

        assert_eq!(dir, home.path().join(".cache").join(APP_DIR).join("run"));
        assert!(
            !std::fs::symlink_metadata(&dir)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn existing_fallback_dir_with_loose_mode_is_tightened() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
        let uid = current_uid().unwrap();

        ensure_private_dir(&runtime, uid).unwrap();

        let mode = std::fs::metadata(&runtime).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, RUNTIME_DIR_MODE);
    }

    #[test]
    fn fallback_runtime_dir_rejects_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("runtime");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let uid = current_uid().unwrap();

        let error = ensure_private_dir(&link, uid).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn open_folder_reports_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let p = LinuxPaths::for_test(dir.path());
        let missing = dir.path().join("missing");

        let error = p.open_folder(&missing).unwrap_err();

        assert!(matches!(
            error,
            PlatformError::Io(err) if err.kind() == io::ErrorKind::NotFound
        ));
    }
}

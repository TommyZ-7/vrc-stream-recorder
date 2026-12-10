// SPDX-License-Identifier: GPL-3.0-or-later

//! Standard Windows application directories and the "open folder" action.
//!
//! Roaming configuration lives under `%APPDATA%`, disposable data and the
//! runtime directory under `%LOCALAPPDATA%`, and recordings default to
//! `%USERPROFILE%\Videos\VRChat`. The directories are resolved once so the
//! application sees a consistent layout for its whole lifetime.

use std::env;
use std::ffi::c_void;
use std::io;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use vrc_platform::{AppPaths, PlatformError};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

/// Directory name inside the roaming and local application-data roots.
const APP_DIR: &str = "VRCStreamRecorder";

/// File name of the persisted configuration.
const CONFIG_FILE: &str = "config.toml";

/// Resolved Windows application directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsPaths {
    config_dir: PathBuf,
    cache_dir: PathBuf,
    runtime_dir: PathBuf,
    videos_dir: PathBuf,
}

impl WindowsPaths {
    /// Resolves the directories from `%APPDATA%`, `%LOCALAPPDATA%`, and the
    /// Windows known Videos folder, falling back to `%USERPROFILE%\Videos`.
    pub fn from_env() -> WindowsPaths {
        let base = BaseDirs::new();
        let home = env_path("USERPROFILE")
            .or_else(|| base.as_ref().map(|dirs| dirs.home_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from(r"C:\"));

        let roaming = env_path("APPDATA")
            .or_else(|| base.as_ref().map(|dirs| dirs.config_dir().to_path_buf()))
            .unwrap_or_else(|| home.join(r"AppData\Roaming"));
        let local = env_path("LOCALAPPDATA")
            .or_else(|| base.as_ref().map(|dirs| dirs.cache_dir().to_path_buf()))
            .unwrap_or_else(|| home.join(r"AppData\Local"));

        WindowsPaths::with_roots_and_known_videos(home, roaming, local, known_videos_dir())
    }

    /// Builds paths rooted at `root`, mirroring the real layout for tests.
    pub fn for_test(root: &Path) -> WindowsPaths {
        WindowsPaths::with_roots(
            root.join("User"),
            root.join("AppData/Roaming"),
            root.join("AppData/Local"),
        )
    }

    fn with_roots(home: PathBuf, roaming: PathBuf, local: PathBuf) -> WindowsPaths {
        Self::with_roots_and_known_videos(home, roaming, local, None)
    }

    fn with_roots_and_known_videos(
        home: PathBuf,
        roaming: PathBuf,
        local: PathBuf,
        known_videos: Option<PathBuf>,
    ) -> WindowsPaths {
        let app_local = local.join(APP_DIR);
        WindowsPaths {
            config_dir: roaming.join(APP_DIR),
            cache_dir: app_local.join("cache"),
            runtime_dir: app_local.join("runtime"),
            videos_dir: videos_dir(&home, known_videos.as_deref()),
        }
    }

    /// Path of the application's `config.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join(CONFIG_FILE)
    }
}

impl AppPaths for WindowsPaths {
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
        let target = HSTRING::from(path);
        // SAFETY: the operation and target strings live through the call; no
        // output structures are used.
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &target,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };

        // ShellExecuteW returns a value <= 32 to signal an error.
        let code = result.0 as usize;
        if code <= 32 {
            Err(shell_execute_error(code))
        } else {
            Ok(())
        }
    }
}

/// Map ShellExecuteW's legacy `SE_ERR_*`/integer result to a descriptive error.
fn shell_execute_error(code: usize) -> PlatformError {
    let (kind, message) = match code {
        0 => (
            io::ErrorKind::OutOfMemory,
            "the operating system ran out of memory",
        ),
        2 => (io::ErrorKind::NotFound, "the file was not found"),
        3 => (io::ErrorKind::NotFound, "the path was not found"),
        5 => (io::ErrorKind::PermissionDenied, "access was denied"),
        8 => (
            io::ErrorKind::OutOfMemory,
            "there was not enough memory to complete the operation",
        ),
        26 => (
            io::ErrorKind::InvalidInput,
            "a file sharing violation occurred",
        ),
        27 => (
            io::ErrorKind::InvalidInput,
            "the file association is incomplete or invalid",
        ),
        28 => (io::ErrorKind::TimedOut, "the DDE transaction timed out"),
        29 => (io::ErrorKind::Other, "the DDE transaction failed"),
        30 => (io::ErrorKind::Other, "the DDE transaction is busy"),
        31 => (io::ErrorKind::Other, "there is no association for the file"),
        32 => (io::ErrorKind::Other, "the required DLL was not found"),
        _ => (
            io::ErrorKind::Other,
            "an unknown ShellExecuteW error occurred",
        ),
    };

    PlatformError::Command {
        command: "explorer.exe".to_owned(),
        source: io::Error::new(
            kind,
            format!("ShellExecuteW failed with code {code}: {message}"),
        ),
    }
}

/// Default recordings root: the Windows Videos known folder, else
/// `%USERPROFILE%\Videos`.
fn videos_dir(home: &Path, known_videos: Option<&Path>) -> PathBuf {
    known_videos
        .filter(|path| path.is_absolute() && !path.as_os_str().is_empty())
        .map_or_else(|| home.join("Videos"), Path::to_path_buf)
        .join("VRChat")
}

/// Resolve `FOLDERID_Videos` through the shell known-folder API.
///
/// `SHGetKnownFolderPath` returns a `CoTaskMemAlloc`-owned string. It is
/// converted to a `PathBuf` and freed before returning. A failure falls back to
/// the environment-derived home directory in [`WindowsPaths::from_env`].
fn known_videos_dir() -> Option<PathBuf> {
    // SAFETY: `FOLDERID_Videos` is a static GUID and no access token is used.
    // The returned pointer is freed exactly once below.
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None) }.ok()?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: a successful SHGetKnownFolderPath returns a NUL-terminated
    // string owned by the caller.
    let text = unsafe { raw.to_string() }.ok();
    // SAFETY: the pointer came from SHGetKnownFolderPath and is still owned by
    // this function; it has not been freed yet.
    unsafe {
        CoTaskMemFree(Some(raw.0 as *const c_void));
    }
    text.map(PathBuf::from)
}

/// Reads a non-empty absolute path from the environment.
fn env_path(variable: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_videos_dir_is_videos_vrchat() {
        let root = Path::new(r"C:\test-root");
        let paths = WindowsPaths::for_test(root);
        assert_eq!(
            paths.default_videos_dir(),
            root.join("User").join("Videos").join("VRChat")
        );
    }

    #[test]
    fn known_videos_folder_replaces_the_home_fallback() {
        let home = Path::new(r"C:\Users\test");
        assert_eq!(
            videos_dir(home, Some(Path::new(r"D:\Media\Videos"))),
            Path::new(r"D:\Media\Videos\VRChat")
        );
        assert_eq!(
            videos_dir(home, None),
            Path::new(r"C:\Users\test\Videos\VRChat")
        );
    }

    #[test]
    fn relative_or_empty_known_videos_folder_falls_back_to_home() {
        let home = Path::new(r"C:\Users\test");
        for known in [Path::new("relative"), Path::new("")] {
            assert_eq!(
                videos_dir(home, Some(known)),
                home.join("Videos").join("VRChat")
            );
        }
    }

    #[test]
    fn config_and_cache_dirs_use_the_expected_roots() {
        let root = Path::new(r"C:\test-root");
        let paths = WindowsPaths::for_test(root);
        assert_eq!(
            paths.config_file(),
            root.join("AppData/Roaming/VRCStreamRecorder/config.toml")
        );
        assert_eq!(
            paths.cache_dir(),
            root.join("AppData/Local/VRCStreamRecorder/cache")
        );
    }

    #[test]
    fn runtime_dir_is_local_app_data() {
        let root = Path::new(r"C:\test-root");
        let paths = WindowsPaths::for_test(root);
        assert_eq!(
            paths.runtime_dir(),
            root.join("AppData/Local/VRCStreamRecorder/runtime")
        );
    }

    #[test]
    fn from_env_yields_absolute_directories() {
        let paths = WindowsPaths::from_env();
        for directory in [
            paths.config_dir(),
            paths.cache_dir(),
            paths.runtime_dir(),
            paths.default_videos_dir(),
        ] {
            assert!(directory.is_absolute(), "{directory:?} is not absolute");
        }
    }

    #[test]
    fn shell_execute_errors_are_descriptive() {
        let missing = shell_execute_error(3);
        let text = missing.to_string();
        assert!(text.contains("code 3"), "{text}");
        assert!(text.contains("path was not found"), "{text}");

        let unknown = shell_execute_error(99);
        assert!(unknown.to_string().contains("unknown"), "{unknown}");
    }
}

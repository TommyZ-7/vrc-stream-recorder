// SPDX-License-Identifier: GPL-3.0-or-later

//! Standard Windows application directories and the "open folder" action.
//!
//! Roaming configuration lives under `%APPDATA%`, disposable data and the
//! runtime directory under `%LOCALAPPDATA%`, and recordings default to
//! `%USERPROFILE%\Videos\VRChat`. The directories are resolved once so the
//! application sees a consistent layout for its whole lifetime.

use std::env;
use std::io;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use vrc_platform::{AppPaths, PlatformError};
use windows::Win32::UI::Shell::ShellExecuteW;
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
    /// Resolves the directories from `%APPDATA%`, `%LOCALAPPDATA%`, and
    /// `%USERPROFILE%`, falling back to the known-folder API.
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

        WindowsPaths::with_roots(home, roaming, local)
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
        let app_local = local.join(APP_DIR);
        WindowsPaths {
            config_dir: roaming.join(APP_DIR),
            cache_dir: app_local.join("cache"),
            runtime_dir: app_local.join("runtime"),
            videos_dir: home.join("Videos").join("VRChat"),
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
        if result.0 as isize <= 32 {
            let source = io::Error::from_raw_os_error(result.0 as i32);
            Err(PlatformError::Command {
                command: "explorer.exe".to_owned(),
                source,
            })
        } else {
            Ok(())
        }
    }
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
}

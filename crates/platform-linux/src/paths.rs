// SPDX-License-Identifier: GPL-3.0-or-later

//! XDG base-directory resolution for Linux.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use vrc_platform::{AppPaths, PlatformError};

/// Name of the application directory inside the XDG config and cache roots.
const APP_DIR: &str = "vrc-stream-recorder";

/// File name of the persisted configuration.
const CONFIG_FILE: &str = "config.toml";

/// File name of the XDG autostart entry. The name matches the application ID.
const AUTOSTART_FILE: &str = "io.github.tommyz7.VRCStreamRecorder.desktop";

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
        let videos_home = env_path("XDG_VIDEOS_DIR").unwrap_or_else(|| home.join("Videos"));
        let runtime_dir = env_path("XDG_RUNTIME_DIR").unwrap_or_else(|| PathBuf::from("/tmp"));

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
        let mut child = Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|source| PlatformError::Command {
                command: "xdg-open".to_owned(),
                source,
            })?;

        // Reap the child on a short-lived detached thread so the caller stays
        // non-blocking and a long-running recorder does not collect zombies.
        std::thread::spawn(move || {
            let _ = child.wait();
        });

        Ok(())
    }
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
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Bundled GStreamer plugin discovery for the Windows application.
//!
//! The release layout places the application binary next to `gst/plugins`,
//! which contains the bundled GStreamer plugin set including `gstspout2.dll`.
//! When that directory exists, `GST_PLUGIN_PATH` is extended with it and
//! `GST_PLUGIN_SYSTEM_PATH` is restricted to it before `gst::init`, so a
//! system-wide GStreamer installation cannot mix plugin versions with the
//! bundled runtime. Development builds without a bundled directory leave the
//! environment untouched and keep using the installed GStreamer.

use std::env;
use std::path::{Path, PathBuf};

/// Bundled plugin directory relative to the executable.
pub const BUNDLED_PLUGIN_SUBDIR: &str = r"gst\plugins";

/// File name of the Spout2 source plugin.
pub const SPOUT2_PLUGIN_FILE: &str = "gstspout2.dll";

/// Directory containing the bundled plugins, if it exists.
pub fn bundled_plugin_dir() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let dir = exe.parent()?.join(BUNDLED_PLUGIN_SUBDIR);
    dir.is_dir().then_some(dir)
}

/// The path where a release build expects the bundled plugins.
///
/// The directory may not exist; this is used for diagnostics only.
pub fn expected_plugin_dir() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    Some(exe.parent()?.join(BUNDLED_PLUGIN_SUBDIR))
}

/// Configure GStreamer for the bundled plugin directory, if one exists.
///
/// Returns the directory that was applied. `GST_PLUGIN_PATH` keeps any
/// pre-existing entries after the bundled directory so a development plugin
/// directory still works. `GST_PLUGIN_SYSTEM_PATH` is replaced instead of
/// extended because it is the list the bundled runtime is expected to own.
pub fn configure_plugin_path() -> Option<PathBuf> {
    let dir = bundled_plugin_dir()?;

    let mut paths = vec![dir.clone()];
    for variable in ["GST_PLUGIN_PATH_1_0", "GST_PLUGIN_PATH"] {
        let Some(existing) = env::var_os(variable) else {
            continue;
        };
        for path in env::split_paths(&existing) {
            if !path.as_os_str().is_empty() && path != dir && !paths.contains(&path) {
                paths.push(path);
            }
        }
    }

    // SAFETY: this runs at startup before GStreamer is initialized and before
    // any other thread can read the process environment.
    unsafe {
        let joined = env::join_paths(paths).unwrap_or_else(|_| dir.clone().into_os_string());
        env::set_var("GST_PLUGIN_PATH", &joined);
        env::set_var("GST_PLUGIN_PATH_1_0", joined);
        env::set_var("GST_PLUGIN_SYSTEM_PATH", &dir);
        env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", &dir);
    }

    Some(dir)
}

/// Plugin directories currently visible to the process, for `--check`.
///
/// `GST_PLUGIN_PATH` entries come first, followed by `GST_PLUGIN_SYSTEM_PATH`.
/// Duplicates are removed while preserving order.
pub fn plugin_search_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for variable in [
        "GST_PLUGIN_PATH_1_0",
        "GST_PLUGIN_PATH",
        "GST_PLUGIN_SYSTEM_PATH_1_0",
        "GST_PLUGIN_SYSTEM_PATH",
    ] {
        let Some(value) = env::var_os(variable) else {
            continue;
        };
        for path in env::split_paths(&value) {
            if !path.as_os_str().is_empty() && !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}

/// Whether `dir` contains the compiled Spout2 plugin.
pub fn has_spout2_plugin(dir: &Path) -> bool {
    dir.join(SPOUT2_PLUGIN_FILE).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_layout_names_the_plugin() {
        let dir = Path::new(r"C:\VRC\gst\plugins");
        assert_eq!(
            dir.join(SPOUT2_PLUGIN_FILE),
            PathBuf::from(r"C:\VRC\gst\plugins\gstspout2.dll")
        );
        assert!(!has_spout2_plugin(dir));
    }

    #[test]
    fn search_paths_are_unique_and_ordered() {
        // Reading the real environment is safe; this only checks the helper's
        // duplicate handling without mutating process state.
        let paths = plugin_search_paths();
        let mut unique = paths.clone();
        unique.dedup();
        assert_eq!(paths, unique);
    }
}

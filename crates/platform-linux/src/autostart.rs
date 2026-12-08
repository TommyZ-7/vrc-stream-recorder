// SPDX-License-Identifier: GPL-3.0-or-later

//! XDG autostart integration.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use vrc_platform::PlatformError;

use crate::paths::LinuxPaths;

/// Manages the application's entry in `$XDG_CONFIG_HOME/autostart`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxAutostart {
    /// Directory layout that determines where the desktop file lives.
    pub paths: LinuxPaths,
    /// Executable started at login.
    pub exe: PathBuf,
}

impl LinuxAutostart {
    /// Path of the `.desktop` file managed by this type.
    pub fn desktop_path(&self) -> PathBuf {
        self.paths.autostart_file()
    }

    /// Whether the desktop file currently exists.
    pub fn is_enabled(&self) -> bool {
        self.desktop_path().exists()
    }

    /// Create or remove the autostart entry.
    ///
    /// Enabling is idempotent: the file is rewritten in place. Disabling is a
    /// no-op when the entry is already absent.
    pub fn set(&self, enabled: bool) -> Result<(), PlatformError> {
        let path = self.desktop_path();

        if enabled {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, self.desktop_entry())?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        } else if path.exists() {
            fs::remove_file(path)?;
        }

        Ok(())
    }

    fn desktop_entry(&self) -> String {
        let exec = quote_exec(&self.exe);
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=VRC Stream Recorder\n\
             Comment=Record VRChat stream camera\n\
             Exec={exec} --autostart\n\
             Icon=io.github.tommyz7.VRCStreamRecorder\n\
             Terminal=false\n\
             X-GNOME-Autostart-enabled=true\n"
        )
    }
}

/// Format an executable path for the `Exec=` key.
///
/// Paths containing spaces are wrapped in double quotes; paths containing a
/// literal `"` or `\` are quoted too. Inside quotes those characters are
/// backslash-escaped, as required by the desktop entry specification.
fn quote_exec(exe: &Path) -> String {
    let exe = exe.to_string_lossy();

    if !exe.chars().any(|ch| matches!(ch, ' ' | '"' | '\\')) {
        return exe.into_owned();
    }

    let mut quoted = String::with_capacity(exe.len() + 2);
    quoted.push('"');
    for ch in exe.chars() {
        if matches!(ch, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::LinuxPaths;

    const EXE: &str = "/opt/vrc-stream-recorder";

    fn autostart(root: &Path, exe: &str) -> LinuxAutostart {
        LinuxAutostart {
            paths: LinuxPaths::for_test(root),
            exe: PathBuf::from(exe),
        }
    }

    #[test]
    fn enable_writes_exec_line_and_disable_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let auto = autostart(dir.path(), EXE);
        assert!(!auto.is_enabled());

        auto.set(true).unwrap();

        let text = std::fs::read_to_string(auto.desktop_path()).unwrap();
        assert!(text.contains("Exec=/opt/vrc-stream-recorder --autostart"));
        assert!(text.contains("X-GNOME-Autostart-enabled=true"));
        assert!(auto.is_enabled());

        auto.set(false).unwrap();
        assert!(!auto.is_enabled());
    }

    #[test]
    fn desktop_file_contains_the_desktop_entry_fields() {
        let dir = tempfile::tempdir().unwrap();
        let auto = autostart(dir.path(), EXE);
        auto.set(true).unwrap();

        let text = std::fs::read_to_string(auto.desktop_path()).unwrap();
        assert_eq!(
            text,
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=VRC Stream Recorder\n\
             Comment=Record VRChat stream camera\n\
             Exec=/opt/vrc-stream-recorder --autostart\n\
             Icon=io.github.tommyz7.VRCStreamRecorder\n\
             Terminal=false\n\
             X-GNOME-Autostart-enabled=true\n"
        );
    }

    #[test]
    fn enable_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let auto = autostart(dir.path(), EXE);

        auto.set(true).unwrap();
        let first = std::fs::read_to_string(auto.desktop_path()).unwrap();
        auto.set(true).unwrap();
        let second = std::fs::read_to_string(auto.desktop_path()).unwrap();

        assert_eq!(first, second);
        assert!(auto.is_enabled());
    }

    #[test]
    fn disable_is_a_no_op_when_not_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let auto = autostart(dir.path(), EXE);

        assert!(!auto.is_enabled());
        auto.set(false).unwrap();
        assert!(!auto.is_enabled());
    }

    #[test]
    fn desktop_file_is_mode_0644() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let auto = autostart(dir.path(), EXE);
        auto.set(true).unwrap();

        let mode = std::fs::metadata(auto.desktop_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    #[test]
    fn exec_path_with_spaces_is_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let auto = autostart(dir.path(), "/opt/VRC Stream Recorder/vrc-stream-recorder");
        auto.set(true).unwrap();

        let text = std::fs::read_to_string(auto.desktop_path()).unwrap();
        assert!(
            text.contains("Exec=\"/opt/VRC Stream Recorder/vrc-stream-recorder\" --autostart"),
            "Exec line was not quoted: {text}"
        );
    }

    #[test]
    fn exec_quotes_escape_quotes_and_backslashes() {
        let dir = tempfile::tempdir().unwrap();
        let auto = autostart(dir.path(), "/opt/with space/we\"ird\\exe");
        auto.set(true).unwrap();

        let text = std::fs::read_to_string(auto.desktop_path()).unwrap();
        assert!(
            text.contains("Exec=\"/opt/with space/we\\\"ird\\\\exe\" --autostart"),
            "Exec line was not escaped: {text}"
        );
    }
}

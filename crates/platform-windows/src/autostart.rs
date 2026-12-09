// SPDX-License-Identifier: GPL-3.0-or-later

//! Autostart through the per-user `Run` registry key.
//!
//! Enabling writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` with
//! value `VRCStreamRecorder` and a quoted executable followed by
//! `--autostart`. No administrator rights are required.

use std::io;
use std::path::{Path, PathBuf};

use vrc_platform::PlatformError;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{HSTRING, PCWSTR};

/// Registry subkey holding per-user startup programs.
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Value name owned by this application.
const VALUE_NAME: &str = "VRCStreamRecorder";

/// Argument appended to the executable at login.
const AUTOSTART_ARG: &str = "--autostart";

/// Manages the application's per-user `Run` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsAutostart {
    /// Executable started at login.
    pub exe: PathBuf,
}

impl WindowsAutostart {
    /// Creates a manager for `exe`.
    pub fn new(exe: impl Into<PathBuf>) -> WindowsAutostart {
        WindowsAutostart { exe: exe.into() }
    }

    /// Whether the application's `Run` value exists.
    ///
    /// A different value (for example from an older installation path) still
    /// counts as enabled; calling [`set(true)`](Self::set) rewrites it.
    pub fn is_enabled(&self) -> bool {
        self.value_exists(VALUE_NAME)
    }

    /// Creates or removes the application's autostart entry.
    pub fn set(&self, enabled: bool) -> Result<(), PlatformError> {
        if enabled {
            self.write_value(VALUE_NAME)
        } else {
            self.delete_value(VALUE_NAME)
        }
    }

    fn value_exists(&self, value_name: &str) -> bool {
        let key = match open_key(KEY_QUERY_VALUE) {
            Ok(key) => key,
            Err(_) => return false,
        };
        let value_name = HSTRING::from(value_name);
        // SAFETY: `key` is an open registry key and the value name is valid.
        let status = unsafe { RegQueryValueExW(key.0, &value_name, None, None, None, None) };
        status == ERROR_SUCCESS
    }

    fn write_value(&self, value_name: &str) -> Result<(), PlatformError> {
        let mut raw = HKEY::default();
        let subkey = HSTRING::from(RUN_KEY);
        // SAFETY: `raw` is a valid output pointer and the strings live through
        // the call. The key is closed by `RegistryKey`.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &subkey,
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut raw,
                None,
            )
        };
        check_status(status)?;
        let key = RegistryKey(raw);

        let command = autostart_command(&self.exe);
        // REG_SZ data includes the terminating null code unit.
        let mut data: Vec<u16> = command.encode_utf16().collect();
        data.push(0);
        // SAFETY: viewing the initialized UTF-16 buffer as bytes is valid for
        // the duration of the call.
        let bytes =
            unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 2) };
        let value_name = HSTRING::from(value_name);
        // SAFETY: `key` is open for writing and `bytes` lives through the call.
        let status = unsafe { RegSetValueExW(key.0, &value_name, None, REG_SZ, Some(bytes)) };
        check_status(status)
    }

    fn delete_value(&self, value_name: &str) -> Result<(), PlatformError> {
        let key = match open_key(KEY_SET_VALUE) {
            Ok(key) => key,
            Err(err) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => return Ok(()),
            Err(err) => return Err(PlatformError::Io(err)),
        };
        let value_name = HSTRING::from(value_name);
        // SAFETY: `key` is open for writing and the value name is valid.
        let status = unsafe { RegDeleteValueW(key.0, &value_name) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        check_status(status)
    }
}

/// Formats the command line stored in the `Run` value.
///
/// The executable is always quoted: Windows paths routinely contain spaces,
/// and quoting an already-safe path is harmless. `Path` values cannot contain
/// a literal `"` on Windows, so no further escaping is needed.
pub fn autostart_command(exe: &Path) -> String {
    format!("\"{}\" {AUTOSTART_ARG}", exe.display())
}

fn open_key(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> io::Result<RegistryKey> {
    let mut raw = HKEY::default();
    let subkey = HSTRING::from(RUN_KEY);
    // SAFETY: `raw` is a valid output pointer and the subkey lives through the
    // call.
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, None, access, &mut raw) };
    if status == ERROR_SUCCESS {
        Ok(RegistryKey(raw))
    } else {
        Err(io::Error::from_raw_os_error(status.0 as i32))
    }
}

fn check_status(status: WIN32_ERROR) -> Result<(), PlatformError> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(PlatformError::Io(io::Error::from_raw_os_error(
            status.0 as i32,
        )))
    }
}

/// Closes the registry handle exactly once.
struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the handle was opened by this module and is closed once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_command_quotes_exe_with_spaces() {
        let cmd = autostart_command(Path::new(r"C:\Program Files\VRC Stream Recorder\app.exe"));
        assert!(cmd.starts_with('"'));
        assert!(cmd.ends_with("--autostart"));
        assert!(cmd.contains(r"C:\Program Files\VRC Stream Recorder\app.exe"));
    }

    #[test]
    fn autostart_command_quotes_simple_paths_too() {
        let cmd = autostart_command(Path::new(r"C:\VRC\app.exe"));
        assert_eq!(cmd, "\"C:\\VRC\\app.exe\" --autostart");
    }

    #[test]
    #[ignore = "writes a test-named value under HKCU Run; run manually on Windows"]
    fn registry_entry_round_trips_without_touching_the_real_value() {
        // Never use VALUE_NAME here: an ignored test must not delete or
        // overwrite a real installation's autostart entry.
        let value_name = format!("VRCStreamRecorderTest-{}", std::process::id());
        let auto = WindowsAutostart::new(std::env::current_exe().unwrap());

        struct Cleanup<'a> {
            auto: &'a WindowsAutostart,
            value_name: &'a str,
        }

        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = self.auto.delete_value(self.value_name);
            }
        }

        let cleanup = Cleanup {
            auto: &auto,
            value_name: &value_name,
        };

        auto.write_value(&value_name).unwrap();
        assert!(auto.value_exists(&value_name));
        auto.delete_value(&value_name).unwrap();
        assert!(!auto.value_exists(&value_name));

        drop(cleanup);
    }
}

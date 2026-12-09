// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows version detection and the Windows 11 support gate.
//!
//! `GetVersionExW` lies for processes without a compatibility manifest, so the
//! build number is read from `ntdll!RtlGetVersion`, the same source Windows
//! itself uses. The application requires build 22000 (Windows 11 21H2) or
//! later.

use std::io;
use std::mem::size_of;

use vrc_core::error::StartError;
use vrc_platform::PlatformError;
use windows::Win32::Foundation::{FreeLibrary, HMODULE, NTSTATUS};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{PCWSTR, s, w};

/// First Windows 11 build (21H2).
pub const MIN_WINDOWS_11_BUILD: u32 = 22_000;

type RtlGetVersion = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> NTSTATUS;

/// Reads the Windows build number from `ntdll!RtlGetVersion`.
pub fn windows_build_number() -> Result<u32, PlatformError> {
    // SAFETY: ntdll is a system library; the loaded module is released by the
    // `LoadedModule` guard before returning.
    let module = unsafe { LoadLibraryW(w!("ntdll.dll")) }.map_err(|err| {
        PlatformError::Io(io::Error::other(format!("failed to load ntdll.dll: {err}")))
    })?;
    let module = LoadedModule(module);

    // SAFETY: GetProcAddress returns a null pointer when the export is
    // missing, which is checked before the function-pointer cast.
    let Some(procedure) = (unsafe { GetProcAddress(module.0, s!("RtlGetVersion")) }) else {
        return Err(PlatformError::Io(io::Error::other(
            "ntdll!RtlGetVersion is not available",
        )));
    };

    // SAFETY: RtlGetVersion has this exact documented signature.
    let rtl_get_version: RtlGetVersion = unsafe { std::mem::transmute(procedure) };
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };

    // SAFETY: `info` is a valid, correctly sized OSVERSIONINFOW.
    let status = unsafe { rtl_get_version(&mut info) };
    if status.0 < 0 {
        return Err(PlatformError::Io(io::Error::other(format!(
            "RtlGetVersion failed with NTSTATUS {:#010x}",
            status.0
        ))));
    }

    Ok(info.dwBuildNumber)
}

/// Whether `build` is a supported Windows 11 build.
pub fn is_supported_build(build: u32) -> bool {
    build >= MIN_WINDOWS_11_BUILD
}

/// Rejects Windows versions older than Windows 11.
///
/// The caller is expected to show a message box and exit with a dedicated
/// status code; this function only produces the diagnostic description.
pub fn ensure_windows_11() -> Result<(), StartError> {
    let build = windows_build_number().map_err(|err| {
        StartError::Other(format!("could not read the Windows build number: {err}"))
    })?;

    if is_supported_build(build) {
        Ok(())
    } else {
        Err(StartError::Other(format!(
            "Windows 11 (build {MIN_WINDOWS_11_BUILD} or later) is required; this system is build {build}"
        )))
    }
}

/// Show a modal error dialog with `MessageBoxW`.
///
/// This is used before GStreamer and the shell exist, including when the
/// Windows version is unsupported. It blocks until the user dismisses the
/// dialog, which is intentional for a startup failure.
pub fn show_error_dialog(title: &str, message: &str) {
    let title = wide_z(title);
    let message = wide_z(message);

    // SAFETY: both buffers are NUL-terminated and live through the call; no
    // output structure is used and this runs before other application threads.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(message.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Encode `text` as a NUL-terminated UTF-16 buffer.
fn wide_z(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Frees the `ntdll` module handle even when `RtlGetVersion` lookup fails.
struct LoadedModule(HMODULE);

impl Drop for LoadedModule {
    fn drop(&mut self) {
        // SAFETY: the handle came from LoadLibraryW and is released once.
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_build_22000_is_accepted() {
        assert!(is_supported_build(22_000));
        assert!(!is_supported_build(19_045));
    }

    #[test]
    fn the_first_windows_11_build_is_the_boundary() {
        assert!(!is_supported_build(MIN_WINDOWS_11_BUILD - 1));
        assert!(is_supported_build(MIN_WINDOWS_11_BUILD));
        assert!(is_supported_build(26_100));
    }

    #[test]
    #[ignore = "reads the build number of the machine running the test"]
    fn this_machine_reports_windows_11() {
        let build = windows_build_number().unwrap();
        assert!(build >= MIN_WINDOWS_11_BUILD, "build {build}");
    }
}

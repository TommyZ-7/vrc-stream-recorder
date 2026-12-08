// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows audio inputs: VRChat process loopback and the microphone.
//!
//! VRChat audio is captured with `wasapi2src` process loopback rather than an
//! endpoint loopback, so other applications playing on the same output device
//! are excluded. Process loopback requires the Windows 10 build 20348 API
//! (Windows 11 / Server 2022) and a running VRChat render session. Session
//! discovery uses WASAPI's audio session manager; COM is initialized per
//! calling thread and released before the function returns.

use std::ffi::OsStr;

use gst::prelude::*;
use gstreamer as gst;
use sysinfo::System;
use vrc_core::error::StartError;
use vrc_platform::audio::{AudioInput, AudioProbe, AudioSourceConfig, AudioSourceSpec};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, IAudioSessionControl2, IAudioSessionEnumerator, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::Interface;

/// Executable name reported by sysinfo for VRChat.
const VRC_PROCESS_NAME: &str = "VRChat.exe";

/// Selector that makes discovery pick the first VRChat process automatically.
const AUTO_SOURCE: &str = "auto";

/// A running VRChat process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VrchatProcess {
    /// Process id.
    pub pid: u32,
    /// Executable name reported by the operating system.
    pub name: String,
}

/// Lists running `VRChat.exe` processes, ordered by process id.
pub fn find_vrchat_processes() -> Vec<VrchatProcess> {
    let system = System::new_all();

    let mut processes: Vec<VrchatProcess> = system
        .processes()
        .values()
        .filter(|process| is_vrchat_process(process.name()))
        .map(|process| VrchatProcess {
            pid: process.pid().as_u32(),
            name: process.name().to_string_lossy().into_owned(),
        })
        .collect();

    processes.sort_by_key(|process| process.pid);
    processes
}

/// Whether `name` is VRChat's executable, ignoring ASCII case.
fn is_vrchat_process(name: &OsStr) -> bool {
    name.to_string_lossy()
        .eq_ignore_ascii_case(VRC_PROCESS_NAME)
}

/// Checks whether `pid` owns an active render session on the default output.
///
/// A process can be running without having opened its audio session yet (or
/// after it stops playing), so probing both the process and its session
/// prevents starting a recording that would only capture silence. Sessions
/// that cannot be inspected are skipped; they are not evidence of an active
/// render stream.
pub fn has_active_render_stream(pid: u32) -> Result<bool, StartError> {
    let _apartment = ComApartment::init()?;

    // SAFETY: COM is initialized for this thread by `ComApartment`. Every COM
    // interface below is released when it leaves scope.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|err| {
                unavailable(format!("WASAPI device enumerator: {}", err.message()))
            })?;

        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|err| {
                unavailable(format!("WASAPI default render endpoint: {}", err.message()))
            })?;

        let manager: IAudioSessionManager2 = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|err| unavailable(format!("WASAPI session manager: {}", err.message())))?;

        let sessions = manager
            .GetSessionEnumerator()
            .map_err(|err| unavailable(format!("WASAPI session enumeration: {}", err.message())))?;

        let count = sessions
            .GetCount()
            .map_err(|err| unavailable(format!("WASAPI session count: {}", err.message())))?;

        for index in 0..count {
            if session_is_active(&sessions, index, pid) {
                return Ok(true);
            }
        }

        Ok(false)
    }
}

/// Whether the session at `index` belongs to `pid` and is currently active.
fn session_is_active(sessions: &IAudioSessionEnumerator, index: i32, pid: u32) -> bool {
    // SAFETY: `sessions` is a live enumerator and `index` comes from its own
    // count. Individual session failures are expected (for example the system
    // sounds session has no single process id) and are skipped.
    unsafe {
        let Ok(control) = sessions.GetSession(index) else {
            return false;
        };
        let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
            return false;
        };
        let Ok(session_pid) = control2.GetProcessId() else {
            return false;
        };
        if session_pid != pid {
            return false;
        }

        matches!(control.GetState(), Ok(state) if state == AudioSessionStateActive)
    }
}

/// Per-thread COM apartment guard.
struct ComApartment {
    /// Whether this guard owns the successful `CoInitializeEx` call.
    uninitialize: bool,
}

impl ComApartment {
    /// Initialize COM for the calling thread.
    ///
    /// A thread that already uses another apartment model reports
    /// `RPC_E_CHANGED_MODE`; COM is then already available and the guard must
    /// not call `CoUninitialize`.
    fn init() -> Result<Self, StartError> {
        // SAFETY: no Rust-side preconditions; the matching `CoUninitialize`
        // happens in `Drop` only when this call succeeded.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };

        if result == RPC_E_CHANGED_MODE {
            return Ok(Self {
                uninitialize: false,
            });
        }

        result
            .ok()
            .map_err(|err| unavailable(format!("COM initialization failed: {}", err.message())))?;

        Ok(Self { uninitialize: true })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: balanced with the successful `CoInitializeEx` above.
            unsafe { CoUninitialize() };
        }
    }
}

/// Builds `wasapi2src` for `pid` and its child processes.
///
/// `loopback-mode=include-process-tree` is set by enum nick so the builder
/// does not depend on the numeric enum value. Missing factories or properties
/// are reported as [`StartError::AudioUnavailable`].
pub fn build_wasapi2_process_source(pid: u32) -> Result<gst::Element, StartError> {
    ensure_gst()?;

    gst::ElementFactory::make("wasapi2src")
        .property("loopback", true)
        .property("loopback-target-pid", pid)
        .property_from_str("loopback-mode", "include-process-tree")
        .property("low-latency", false)
        .build()
        .map_err(|err| unavailable(format!("wasapi2src process loopback: {err}")))
}

/// WASAPI process-loopback input for VRChat.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsVrchatAudio;

impl WindowsVrchatAudio {
    /// Create the VRChat process-loopback input.
    pub fn new() -> Self {
        Self
    }
}

impl AudioInput for WindowsVrchatAudio {
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        let process = running_process(&cfg.source)?;
        require_active_session(&process)?;

        Ok(AudioProbe {
            available: true,
            description: format!("VRChat audio: {}", describe_process(&process)),
        })
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        let process = running_process(&cfg.source)?;
        require_active_session(&process)?;
        let element = build_wasapi2_process_source(process.pid)?;

        Ok(AudioSourceSpec {
            element,
            volume_db: cfg.volume_db,
            enabled: cfg.enabled,
            name: "vrchat",
            handle: None,
        })
    }
}

/// Selects the configured VRChat process or the first running one.
fn running_process(source: &str) -> Result<VrchatProcess, StartError> {
    let processes = find_vrchat_processes();
    select_process(&processes, source)
        .cloned()
        .ok_or_else(|| match requested_pid(source) {
            Some(pid) => unavailable(format!("VRChat process (PID {pid})")),
            None => unavailable(format!("VRChat process ({VRC_PROCESS_NAME})")),
        })
}

/// Parse a configured numeric pid; any other selector means automatic.
fn requested_pid(source: &str) -> Option<u32> {
    let source = source.trim();
    if source.is_empty() || source.eq_ignore_ascii_case(AUTO_SOURCE) {
        None
    } else {
        source.parse().ok()
    }
}

/// Pick the process matching `source`, or the first one for automatic mode.
fn select_process<'a>(processes: &'a [VrchatProcess], source: &str) -> Option<&'a VrchatProcess> {
    match requested_pid(source) {
        Some(pid) => processes.iter().find(|process| process.pid == pid),
        None => processes.first(),
    }
}

/// Require an active render session before a recording can use the process.
fn require_active_session(process: &VrchatProcess) -> Result<(), StartError> {
    if has_active_render_stream(process.pid)? {
        Ok(())
    } else {
        Err(unavailable(format!(
            "VRChat audio session (PID {})",
            process.pid
        )))
    }
}

/// Human-readable process label for diagnostic output.
fn describe_process(process: &VrchatProcess) -> String {
    format!("{} (PID {})", process.name, process.pid)
}

fn ensure_gst() -> Result<(), StartError> {
    gst::init().map_err(|err| StartError::GstInitFailed(err.to_string()))
}

fn unavailable(detail: impl std::fmt::Display) -> StartError {
    StartError::AudioUnavailable(detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32) -> VrchatProcess {
        VrchatProcess {
            pid,
            name: VRC_PROCESS_NAME.to_owned(),
        }
    }

    fn wasapi2_available() -> bool {
        gst::init().unwrap();
        gst::ElementFactory::find("wasapi2src").is_some()
    }

    #[test]
    fn matches_vrchat_exe_case_insensitively() {
        assert!(is_vrchat_process(OsStr::new("VRChat.exe")));
        assert!(is_vrchat_process(OsStr::new("vrchat.EXE")));
        assert!(!is_vrchat_process(OsStr::new("VRChat")));
        assert!(!is_vrchat_process(OsStr::new("VRChat.exe.bak")));
        assert!(!is_vrchat_process(OsStr::new("NotVRChat.exe")));
    }

    #[test]
    fn find_vrchat_processes_only_returns_vrchat() {
        let processes = find_vrchat_processes();

        assert!(
            processes
                .iter()
                .all(|process| process.name.eq_ignore_ascii_case(VRC_PROCESS_NAME))
        );
    }

    #[test]
    fn auto_source_selects_the_first_process() {
        let processes = vec![process(10), process(20)];

        assert_eq!(select_process(&processes, "auto").map(|p| p.pid), Some(10));
        assert_eq!(select_process(&processes, "AUTO").map(|p| p.pid), Some(10));
    }

    #[test]
    fn numeric_source_requires_the_exact_pid() {
        let processes = vec![process(10), process(20)];

        assert_eq!(select_process(&processes, "20").map(|p| p.pid), Some(20));
        assert!(select_process(&processes, "30").is_none());
    }

    #[test]
    fn unknown_source_falls_back_to_automatic_selection() {
        let processes = vec![process(10)];

        assert_eq!(
            select_process(&processes, "VRChat.exe").map(|p| p.pid),
            Some(10)
        );
        assert_eq!(requested_pid("VRChat.exe"), None);
    }

    #[test]
    fn builds_process_loopback_element_with_pid() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let el = build_wasapi2_process_source(1234).unwrap();

        assert_eq!(el.factory().unwrap().name(), "wasapi2src");
        assert_eq!(el.property::<u32>("loopback-target-pid"), 1234);
        assert!(el.property::<bool>("loopback"));
        assert!(!el.property::<bool>("low-latency"));
    }

    #[test]
    fn process_loopback_mode_property_exists() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let el = build_wasapi2_process_source(1234).unwrap();

        assert!(el.has_property("loopback-mode"));
        let value = el.property_value("loopback-mode");
        let (_, mode) = gst::glib::EnumValue::from_value(&value).expect("loopback-mode is an enum");
        assert_eq!(mode.nick(), "include-process-tree");
    }

    #[test]
    #[ignore = "requires a running VRChat instance with an active audio render stream"]
    fn live_vrchat_has_an_active_render_stream() {
        let processes = find_vrchat_processes();
        let process = processes.first().expect("VRChat must be running");

        assert!(has_active_render_stream(process.pid).unwrap());
    }
}

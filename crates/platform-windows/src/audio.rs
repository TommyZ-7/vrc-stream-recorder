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
use std::io;

use gst::prelude::*;
use gstreamer as gst;
use sysinfo::System;
use vrc_core::error::StartError;
use vrc_platform::PlatformError;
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

/// Selector that keeps `wasapi2src` on the system default microphone.
const AUTO_DEVICE: &str = "auto";

/// Device class reported for capture-capable audio sources.
const AUDIO_SOURCE_CLASS: &str = "Audio/Source";

/// An audio capture device reported by GStreamer's device monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    /// Device identifier accepted by the `wasapi2src device` property.
    pub id: String,
    /// Human-readable device name.
    pub name: String,
    /// Whether the audio server marks this device as the default source.
    pub is_default: bool,
}

/// Lists WASAPI capture devices, defaults first.
///
/// The WASAPI device provider also exposes render endpoints as
/// `Audio/Source` so they can be used for endpoint loopback. Those entries
/// are excluded here: a microphone list must not offer speakers as capture
/// devices. The returned ids prefer the device's `node.name`, then the
/// Windows `device.id` endpoint id that `wasapi2src device=` accepts, and
/// finally the display name.
pub fn list_input_devices() -> Result<Vec<AudioDevice>, PlatformError> {
    init_discovery()?;

    let monitor = gst::DeviceMonitor::new();
    if monitor.add_filter(Some(AUDIO_SOURCE_CLASS), None).is_none() {
        return Err(PlatformError::Io(io::Error::other(
            "failed to add the Audio/Source device filter",
        )));
    }
    monitor.start().map_err(|err| {
        PlatformError::Io(io::Error::other(format!(
            "failed to start the audio device monitor: {err}"
        )))
    })?;

    let gst_devices: Vec<gst::Device> = monitor.devices().into_iter().collect();
    monitor.stop();

    let mut devices: Vec<AudioDevice> = gst_devices.iter().filter_map(audio_device).collect();
    sort_devices(&mut devices);

    Ok(devices)
}

/// Builds the `wasapi2src` element for `device`.
///
/// `auto` leaves the `device` property untouched so `wasapi2src` follows the
/// system default capture endpoint.
pub fn build_mic_source(device: &str) -> Result<gst::Element, StartError> {
    ensure_gst()?;

    let builder = gst::ElementFactory::make("wasapi2src");
    let builder = if device == AUTO_DEVICE {
        builder
    } else {
        builder.property("device", device)
    };

    builder
        .build()
        .map_err(|err| unavailable(format!("wasapi2src: {err}")))
}

/// WASAPI microphone input.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsMicInput;

impl AudioInput for WindowsMicInput {
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        if cfg.source == AUTO_DEVICE {
            probe_auto()
        } else {
            probe_named(&cfg.source)
        }
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        let element = build_mic_source(&cfg.source)?;

        Ok(AudioSourceSpec {
            element,
            volume_db: cfg.volume_db,
            enabled: cfg.enabled,
            name: "mic",
            handle: None,
        })
    }
}

/// Proves that the system has at least one capture endpoint.
fn probe_auto() -> Result<AudioProbe, StartError> {
    let devices = list_input_devices()
        .map_err(|err| unavailable(format!("Windows microphone enumeration: {err}")))?;
    let selected = devices
        .iter()
        .find(|device| device.is_default)
        .or_else(|| devices.first())
        .ok_or_else(|| unavailable("Windows default microphone input"))?;

    Ok(AudioProbe {
        available: true,
        description: selected.name.clone(),
    })
}

/// Matches a configured id against the device monitor.
fn probe_named(device: &str) -> Result<AudioProbe, StartError> {
    let devices = list_input_devices().map_err(|err| unavailable(format!("{device}: {err}")))?;
    let selected = select_device(&devices, device).ok_or_else(|| unavailable(device))?;

    Ok(AudioProbe {
        available: true,
        description: selected.name.clone(),
    })
}

/// Sorts devices for the settings list: defaults first, then name and id.
fn sort_devices(devices: &mut [AudioDevice]) {
    devices.sort_by(|left, right| {
        right
            .is_default
            .cmp(&left.is_default)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.cmp(&right.id))
    });
}

/// Finds a device by its exact id.
fn select_device<'a>(devices: &'a [AudioDevice], id: &str) -> Option<&'a AudioDevice> {
    devices.iter().find(|candidate| candidate.id == id)
}

/// Maps one GStreamer device to the UI-facing record.
fn audio_device(device: &gst::Device) -> Option<AudioDevice> {
    let properties = device.properties();
    let properties = properties.as_ref();

    // Render endpoints are announced for endpoint loopback, not for use as a
    // microphone.
    if properties.is_some_and(is_loopback_device) {
        return None;
    }

    let name = device.display_name().to_string();
    let id = properties
        .map(|properties| device_id(properties, &name))
        .unwrap_or_else(|| name.clone());
    let is_default = properties.is_some_and(device_is_default);

    Some(AudioDevice {
        id,
        name,
        is_default,
    })
}

/// Resolve the id accepted by `wasapi2src device=`.
fn device_id(properties: &gst::Structure, name: &str) -> String {
    ["node.name", "device.id"]
        .into_iter()
        .filter_map(|key| properties.get::<&str>(key).ok())
        .find(|id| !id.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| name.to_owned())
}

/// Read the default flag from the WASAPI or generic device property.
fn device_is_default(properties: &gst::Structure) -> bool {
    properties.get::<bool>("device.default").unwrap_or(false)
        || properties.get::<bool>("is-default").unwrap_or(false)
}

/// Whether the device is a render endpoint exposed for endpoint loopback.
fn is_loopback_device(properties: &gst::Structure) -> bool {
    properties
        .get::<bool>("wasapi2.device.loopback")
        .unwrap_or(false)
}

fn init_discovery() -> Result<(), PlatformError> {
    gst::init().map_err(|err| {
        PlatformError::Io(io::Error::other(format!(
            "GStreamer initialization failed: {err}"
        )))
    })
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

    fn device(id: &str, name: &str, is_default: bool) -> AudioDevice {
        AudioDevice {
            id: id.to_owned(),
            name: name.to_owned(),
            is_default,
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

    #[test]
    fn auto_mic_builds_default_wasapi2src() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let el = build_mic_source("auto").unwrap();

        assert_eq!(el.factory().unwrap().name(), "wasapi2src");
        assert_eq!(el.property::<Option<String>>("device"), None);
    }

    #[test]
    fn named_mic_sets_device_property() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let el = build_mic_source(r"\device\...").unwrap();

        assert_eq!(el.property::<String>("device"), r"\device\...");
    }

    #[test]
    fn build_src_returns_mic_spec_with_volume_and_label() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let cfg = AudioSourceConfig {
            enabled: true,
            source: "auto".into(),
            volume_db: -6.0,
        };
        let spec = WindowsMicInput.build_src(&cfg).unwrap();

        assert_eq!(spec.element.factory().unwrap().name(), "wasapi2src");
        assert_eq!(spec.volume_db, -6.0);
        assert!(spec.enabled);
        assert_eq!(spec.name, "mic");
        assert!(spec.handle.is_none());
    }

    #[test]
    fn build_src_with_a_named_disabled_source_keeps_the_device() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let cfg = AudioSourceConfig {
            enabled: false,
            source: r"\device\...".into(),
            volume_db: 0.0,
        };
        let spec = WindowsMicInput.build_src(&cfg).unwrap();

        assert_eq!(spec.element.property::<String>("device"), r"\device\...");
        assert!(!spec.enabled);
        assert!(spec.handle.is_none());
    }

    #[test]
    fn sort_devices_puts_defaults_first_then_orders_by_name() {
        let mut devices = vec![
            device("mic-b", "Beta", false),
            device("mic-default-z", "Zulu", true),
            device("mic-alpha-2", "Alpha", false),
            device("mic-alpha-1", "Alpha", false),
            device("mic-default-a", "Alpha", true),
            device("mic-z", "Zulu", false),
        ];

        sort_devices(&mut devices);

        let ids: Vec<&str> = devices.iter().map(|device| device.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "mic-default-a",
                "mic-default-z",
                "mic-alpha-1",
                "mic-alpha-2",
                "mic-b",
                "mic-z",
            ]
        );
    }

    #[test]
    fn select_device_requires_an_exact_id() {
        let devices = vec![
            device("device-id", "Mic", true),
            device("other-id", "Other", false),
        ];

        assert_eq!(
            select_device(&devices, "device-id").map(|device| device.name.as_str()),
            Some("Mic")
        );
        assert!(select_device(&devices, "device").is_none());
        assert!(select_device(&devices, "DEVICE-ID").is_none());
    }

    #[test]
    fn device_id_prefers_node_name_then_wasapi_id_then_display_name() {
        gst::init().unwrap();

        let with_node_name = gst::Structure::builder("wasapi2-proplist")
            .field("node.name", "node-1")
            .field("device.id", "device-1")
            .build();
        assert_eq!(device_id(&with_node_name, "Display"), "node-1");

        let with_wasapi_id = gst::Structure::builder("wasapi2-proplist")
            .field("device.id", "device-1")
            .build();
        assert_eq!(device_id(&with_wasapi_id, "Display"), "device-1");

        let empty = gst::Structure::new_empty("wasapi2-proplist");
        assert_eq!(device_id(&empty, "Display"), "Display");
    }

    #[test]
    fn device_defaults_follow_wasapi_and_generic_keys() {
        gst::init().unwrap();

        let wasapi_default = gst::Structure::builder("wasapi2-proplist")
            .field("device.default", true)
            .build();
        assert!(device_is_default(&wasapi_default));

        let generic_default = gst::Structure::builder("wasapi2-proplist")
            .field("is-default", true)
            .build();
        assert!(device_is_default(&generic_default));

        let not_default = gst::Structure::new_empty("wasapi2-proplist");
        assert!(!device_is_default(&not_default));
    }

    #[test]
    fn loopback_endpoints_are_excluded() {
        gst::init().unwrap();

        let speaker = gst::Structure::builder("wasapi2-proplist")
            .field("wasapi2.device.loopback", true)
            .build();
        assert!(is_loopback_device(&speaker));

        let microphone = gst::Structure::builder("wasapi2-proplist")
            .field("wasapi2.device.loopback", false)
            .build();
        assert!(!is_loopback_device(&microphone));

        let unknown = gst::Structure::new_empty("wasapi2-proplist");
        assert!(!is_loopback_device(&unknown));
    }

    #[test]
    fn named_probe_with_an_unknown_id_is_unavailable() {
        gst::init().unwrap();
        let cfg = AudioSourceConfig {
            enabled: true,
            source: "definitely-not-a-real-device".into(),
            volume_db: 0.0,
        };

        let result = WindowsMicInput.probe(&cfg);

        assert!(
            matches!(
                &result,
                Err(StartError::AudioUnavailable(detail))
                    if detail.contains("definitely-not-a-real-device")
            ),
            "unexpected probe result: {result:?}"
        );
    }

    #[test]
    #[ignore = "requires a Windows machine with a capture endpoint"]
    fn auto_probe_reports_an_available_default_microphone() {
        gst::init().unwrap();
        let cfg = AudioSourceConfig {
            enabled: true,
            source: "auto".into(),
            volume_db: 0.0,
        };

        let probe = WindowsMicInput.probe(&cfg).unwrap();

        assert!(probe.available);
        assert!(!probe.description.is_empty());
    }
}

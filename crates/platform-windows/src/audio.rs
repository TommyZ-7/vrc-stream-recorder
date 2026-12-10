// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows audio inputs: VRChat loopback and the microphone.
//!
//! In the default app-only mode, VRChat audio is captured with `wasapi2src`
//! process loopback rather than an endpoint loopback, so other applications
//! playing on the same output device are excluded. Process loopback requires
//! the Windows 10 build 20348 API (Windows 11 / Server 2022) and a running
//! VRChat render session. Session discovery uses WASAPI's audio session
//! manager; COM is initialized per calling thread and released before the
//! function returns.
//!
//! In system-wide mode (`AudioSourceConfig::system_audio`) the same element
//! uses endpoint loopback on the default render endpoint with no target
//! process, so every application's output is captured and VRChat does not need
//! to be running. The `source` string stays a process selector in both modes.

use std::ffi::OsStr;
use std::io;
use std::sync::Mutex;

use gst::prelude::*;
use gstreamer as gst;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use vrc_core::error::StartError;
use vrc_platform::PlatformError;
use vrc_platform::audio::{AudioInput, AudioProbe, AudioSourceConfig, AudioSourceSpec};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::{
    AudioSessionState, AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl2,
    IAudioSessionEnumerator, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::Interface;

/// Executable name reported by sysinfo for VRChat.
const VRC_PROCESS_NAME: &str = "VRChat.exe";

/// Selector that makes discovery pick an active VRChat process automatically.
const AUTO_SOURCE: &str = "auto";

/// Trim a source selector and treat an empty value as automatic.
fn normalize_source(source: &str) -> &str {
    let source = source.trim();
    if source.is_empty() {
        AUTO_SOURCE
    } else {
        source
    }
}

/// Whether `source` selects automatic discovery, ignoring case.
fn is_auto(source: &str) -> bool {
    normalize_source(source).eq_ignore_ascii_case(AUTO_SOURCE)
}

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
    let mut system = System::new();
    // Names and pids are enough for discovery; avoid refreshing every system
    // table and every process's memory/CPU details.
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());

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

/// Checks whether `pid` or one of its child processes owns a render session.
///
/// A process can be running without having opened its audio session yet, and
/// VRChat's process loopback also captures child-process audio. The probe
/// therefore checks the whole process tree and accepts both active and
/// inactive sessions: an inactive session still exists and can become active
/// as soon as the game plays audio. Expired sessions are ignored. Endpoints are
/// searched in this order: the eConsole and eMultimedia defaults, then every
/// active render endpoint, because VRChat may be routed to a non-default
/// device.
///
/// No session at all still returns `Ok(false)`, so the caller can report a
/// clean "VRChat audio session" error.
pub fn has_active_render_stream(pid: u32) -> Result<bool, StartError> {
    let targets = related_process_ids(pid);
    let _apartment = ComApartment::init()?;

    // SAFETY: COM is initialized for this thread by `ComApartment`. Every COM
    // interface below is released when it leaves scope.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|err| {
                unavailable(format!("WASAPI device enumerator: {}", err.message()))
            })?;

        let mut devices = Vec::new();
        for role in [eConsole, eMultimedia] {
            if let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, role) {
                devices.push(device);
            }
        }

        // A non-default endpoint is a legitimate VRChat output. Enumerating
        // every active render endpoint also covers the two defaults, but the
        // explicit roles above keep the common path independent of collection
        // enumeration failures.
        if let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
            if let Ok(count) = collection.GetCount() {
                for index in 0..count {
                    if let Ok(device) = collection.Item(index) {
                        devices.push(device);
                    }
                }
            }
        }

        for device in devices {
            if device_has_target_session(&device, &targets) {
                return Ok(true);
            }
        }

        Ok(false)
    }
}

/// Whether `device` owns a session for any pid in `targets`.
fn device_has_target_session(device: &IMMDevice, targets: &[u32]) -> bool {
    // SAFETY: `device` is a live endpoint and every interface is released when
    // it leaves scope. Individual session failures are expected (for example
    // the system sounds session has no single process id) and are skipped.
    unsafe {
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return false;
        };
        let Ok(sessions) = manager.GetSessionEnumerator() else {
            return false;
        };
        let Ok(count) = sessions.GetCount() else {
            return false;
        };

        for index in 0..count {
            if session_belongs_to(&sessions, index, targets) {
                return true;
            }
        }
    }

    false
}

/// Collect `pid` and all descendants from the current process table.
fn related_process_ids(pid: u32) -> Vec<u32> {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());

    let parents: Vec<(u32, Option<u32>)> = system
        .processes()
        .values()
        .map(|process| {
            (
                process.pid().as_u32(),
                process.parent().map(|parent| parent.as_u32()),
            )
        })
        .collect();

    process_tree_ids(pid, &parents)
}

/// Pure process-tree walk used by [`related_process_ids`].
fn process_tree_ids(root: u32, parents: &[(u32, Option<u32>)]) -> Vec<u32> {
    let mut ids = vec![root];
    loop {
        let mut added = false;
        for (pid, parent) in parents {
            if !ids.contains(pid) && parent.is_some_and(|parent| ids.contains(&parent)) {
                ids.push(*pid);
                added = true;
            }
        }
        if !added {
            return ids;
        }
    }
}

/// Checks that the default render endpoint exists for endpoint loopback.
///
/// The probe reports an unavailable source when Windows has no default output
/// device. Actual capture failures still surface when the element starts.
pub fn has_default_render_endpoint() -> Result<bool, StartError> {
    let _apartment = ComApartment::init()?;

    // SAFETY: COM is initialized for this thread by `ComApartment`.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|err| {
                unavailable(format!("WASAPI device enumerator: {}", err.message()))
            })?;

        match enumerator.GetDefaultAudioEndpoint(eRender, eConsole) {
            Ok(_) => Ok(true),
            Err(_) => Ok(false),
        }
    }
}

/// Whether the session at `index` belongs to one of `targets` and is not
/// expired.
fn session_belongs_to(sessions: &IAudioSessionEnumerator, index: i32, targets: &[u32]) -> bool {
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
        if !targets.contains(&session_pid) {
            return false;
        }

        // A state query failure does not invalidate a session that exists for
        // the target process. Only an explicit expired session is ignored.
        match control.GetState() {
            Ok(state) => session_state_is_usable(state),
            Err(_) => true,
        }
    }
}

/// Whether an audio session state can still produce captured audio.
///
/// Inactive sessions are kept: a game that is paused or between sounds still
/// owns its process-loopback session and may resume. Expired sessions are
/// stale objects that the audio service no longer uses.
fn session_state_is_usable(state: AudioSessionState) -> bool {
    state != AudioSessionStateExpired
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

/// Properties that keep loopback capture alive across mute and device
/// changes. Both are optional so older GStreamer runtimes still build.
const LOOPBACK_RESILIENCE_PROPERTIES: [&str; 2] =
    ["loopback-silence-on-device-mute", "continue-on-error"];

/// Return the resilience properties present on an element.
///
/// `loopback-silence-on-device-mute` (GStreamer 1.24+) injects silence while
/// the render endpoint is muted instead of stalling the loopback.
/// `continue-on-error` (GStreamer 1.28+) turns device open/I/O/removal errors
/// into warnings, so a device change does not stop the whole recording without
/// a chance to recover.
fn loopback_resilience_properties(mut has_property: impl FnMut(&str) -> bool) -> Vec<&'static str> {
    LOOPBACK_RESILIENCE_PROPERTIES
        .into_iter()
        .filter(|property| has_property(property))
        .collect()
}

/// Enable the available loopback resilience properties and log the rest.
fn apply_loopback_resilience(element: &gst::Element) {
    let available = loopback_resilience_properties(|property| {
        element.has_property_with_type(property, gst::glib::Type::BOOL)
    });

    for property in &available {
        element.set_property(property, true);
    }

    let missing: Vec<_> = LOOPBACK_RESILIENCE_PROPERTIES
        .into_iter()
        .filter(|property| !available.contains(property))
        .collect();
    if missing.is_empty() {
        log::debug!("wasapi2src loopback resilience enabled: {available:?}");
    } else {
        log::warn!(
            "wasapi2src is missing loopback resilience properties {missing:?}; \
             a device mute or removal may interrupt VRChat audio capture"
        );
    }
}

/// Builds `wasapi2src` for `pid` and its child processes.
///
/// The element is created first and every required property is checked before
/// it is set. `ElementBuilder` can panic on missing or wrongly typed
/// properties, and old GStreamer/Windows combinations do not expose process
/// loopback at all, so all failures are reported as
/// [`StartError::AudioUnavailable`] instead.
pub fn build_wasapi2_process_source(pid: u32) -> Result<gst::Element, StartError> {
    if pid == 0 {
        return Err(unavailable(
            "wasapi2src process loopback: target PID must be nonzero",
        ));
    }
    ensure_gst()?;

    let element = gst::ElementFactory::make("wasapi2src")
        .build()
        .map_err(|err| unavailable(format!("wasapi2src: {err}")))?;
    validate_process_loopback_properties(&element)?;

    element.set_property("loopback", true);
    element.set_property("loopback-target-pid", pid);
    set_include_process_tree(&element)?;
    element.set_property("low-latency", false);
    apply_loopback_resilience(&element);

    Ok(element)
}

/// Builds `wasapi2src` endpoint loopback for the default render device.
///
/// No `loopback-target-pid` is set: endpoint loopback captures every process
/// playing on the default output. A missing endpoint is reported when the
/// element starts, not here.
pub fn build_wasapi2_system_source() -> Result<gst::Element, StartError> {
    ensure_gst()?;

    let element = gst::ElementFactory::make("wasapi2src")
        .build()
        .map_err(|err| unavailable(format!("wasapi2src: {err}")))?;
    if !element.has_property_with_type("loopback", gst::glib::Type::BOOL) {
        return Err(unavailable(
            "wasapi2src is missing the `loopback` property or it has the wrong type",
        ));
    }
    if !element.has_property_with_type("low-latency", gst::glib::Type::BOOL) {
        return Err(unavailable(
            "wasapi2src is missing the `low-latency` property or it has the wrong type",
        ));
    }

    element.set_property("loopback", true);
    element.set_property("low-latency", false);
    apply_loopback_resilience(&element);

    Ok(element)
}

/// Verify the process-loopback property surface before setting anything.
fn validate_process_loopback_properties(element: &gst::Element) -> Result<(), StartError> {
    for property in [
        "loopback",
        "loopback-target-pid",
        "loopback-mode",
        "low-latency",
    ] {
        if !element.has_property(property) {
            return Err(unavailable(format!(
                "wasapi2src is missing the `{property}` property; process loopback requires GStreamer 1.22+ and Windows 10 build 20348+"
            )));
        }
    }

    if !element.has_property_with_type("loopback", gst::glib::Type::BOOL)
        || !element.has_property_with_type("loopback-target-pid", gst::glib::Type::U32)
        || !element.has_property_with_type("low-latency", gst::glib::Type::BOOL)
    {
        return Err(unavailable(
            "wasapi2src loopback properties have unexpected types",
        ));
    }

    Ok(())
}

/// Set `loopback-mode` to the include-process-tree enum value.
///
/// Resolving the nick through the element's enum class avoids both a
/// hard-coded numeric value and a panicking `set_property_from_str`.
fn set_include_process_tree(element: &gst::Element) -> Result<(), StartError> {
    let value = element.property_value("loopback-mode");
    let (class, _) = gst::glib::EnumValue::from_value(&value)
        .ok_or_else(|| unavailable("wasapi2src loopback-mode is not an enum"))?;
    let mode = class.value_by_nick("include-process-tree").ok_or_else(|| {
        unavailable("wasapi2src does not support loopback-mode=include-process-tree")
    })?;

    element.set_property("loopback-mode", mode.to_value(&class));
    Ok(())
}

/// WASAPI process-loopback input for VRChat.
#[derive(Debug, Default)]
pub struct WindowsVrchatAudio {
    /// PID selected by the last successful probe. `build_src` revalidates it so
    /// a VRChat restart between preflight and pipeline build cannot target a
    /// dead process. Only used for automatic selection.
    probed_pid: Mutex<Option<u32>>,
}

impl WindowsVrchatAudio {
    /// Create the VRChat process-loopback input.
    pub fn new() -> Self {
        Self::default()
    }

    fn remember_probed_process(&self, pid: u32) {
        *self
            .probed_pid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pid);
    }

    fn probed_process(&self) -> Option<u32> {
        *self
            .probed_pid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl AudioInput for WindowsVrchatAudio {
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        if cfg.system_audio {
            // Probing must not require VRChat or a captured process session,
            // but it does require an output endpoint to capture.
            build_wasapi2_system_source()?;
            if !has_default_render_endpoint()? {
                return Err(unavailable(
                    "system audio output: no default render endpoint",
                ));
            }
            return Ok(AudioProbe {
                available: true,
                description: "system output".to_owned(),
            });
        }

        let process = running_process(&cfg.source)?;
        self.remember_probed_process(process.pid);

        Ok(AudioProbe {
            available: true,
            description: format!("VRChat audio: {}", describe_process(&process)),
        })
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        if cfg.system_audio {
            return Ok(AudioSourceSpec {
                element: build_wasapi2_system_source()?,
                volume_db: cfg.volume_db,
                enabled: cfg.enabled,
                name: "system",
                handle: None,
            });
        }

        let process = self.build_process(&cfg.source)?;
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

impl WindowsVrchatAudio {
    /// Revalidate the probed PID (when automatic) before building the element.
    fn build_process(&self, source: &str) -> Result<VrchatProcess, StartError> {
        let processes = find_vrchat_processes();
        let process = select_build_process(
            self.probed_process(),
            &processes,
            source,
            has_active_render_stream,
        )?
        .clone();

        if is_auto(source) {
            self.remember_probed_process(process.pid);
        }

        Ok(process)
    }
}

/// Selects the configured VRChat process with an active render session.
fn running_process(source: &str) -> Result<VrchatProcess, StartError> {
    let processes = find_vrchat_processes();
    select_process(&processes, source, has_active_render_stream).cloned()
}

/// Parse a configured selector.
///
/// Empty and `auto` (case-insensitive) mean automatic discovery. Any other
/// non-numeric value is rejected instead of silently falling back to auto.
fn requested_pid(source: &str) -> Result<Option<u32>, StartError> {
    let source = normalize_source(source);
    if is_auto(source) {
        Ok(None)
    } else {
        source.parse().map(Some).map_err(|_| {
            unavailable(format!(
                "VRChat process selector `{source}` is neither `auto` nor a PID"
            ))
        })
    }
}

/// Pick the exact pid, or the first process with an active render session.
///
/// Automatic selection keeps checking every running VRChat process and only
/// fails after all of them are inactive. Per-process probe errors do not stop
/// the scan; the first error is returned only when no process is active.
fn select_process<'a>(
    processes: &'a [VrchatProcess],
    source: &str,
    mut has_active_session: impl FnMut(u32) -> Result<bool, StartError>,
) -> Result<&'a VrchatProcess, StartError> {
    match requested_pid(source)? {
        Some(pid) => {
            let process = processes
                .iter()
                .find(|process| process.pid == pid)
                .ok_or_else(|| unavailable(format!("VRChat process (PID {pid})")))?;

            if has_active_session(pid)? {
                Ok(process)
            } else {
                Err(unavailable(format!("VRChat audio session (PID {pid})")))
            }
        }
        None => {
            let mut inactive = 0usize;
            let mut first_error = None;

            for process in processes {
                match has_active_session(process.pid) {
                    Ok(true) => return Ok(process),
                    Ok(false) => inactive += 1,
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }

            if let Some(error) = first_error {
                Err(error)
            } else if inactive > 0 {
                Err(unavailable(
                    "VRChat audio session (all running VRChat processes are inactive)",
                ))
            } else {
                Err(unavailable(format!("VRChat process ({VRC_PROCESS_NAME})")))
            }
        }
    }
}

/// Pick the process for `build_src`, revalidating the probed PID.
///
/// Automatic selection prefers the PID that passed `probe()` when it is still
/// running and still has a usable session. If it exited (a VRChat restart
/// between preflight and pipeline build), the normal auto scan picks a live
/// replacement instead of passing the dead PID to the process loopback.
fn select_build_process<'a>(
    probed_pid: Option<u32>,
    processes: &'a [VrchatProcess],
    source: &str,
    mut has_active_session: impl FnMut(u32) -> Result<bool, StartError>,
) -> Result<&'a VrchatProcess, StartError> {
    if requested_pid(source)?.is_none() {
        if let Some(pid) = probed_pid {
            if let Some(process) = processes.iter().find(|process| process.pid == pid) {
                if matches!(has_active_session(pid), Ok(true)) {
                    return Ok(process);
                }
            }
        }
    }

    select_process(processes, source, has_active_session)
}

/// Human-readable process label for diagnostic output.
fn describe_process(process: &VrchatProcess) -> String {
    format!("{} (PID {})", process.name, process.pid)
}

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

/// Lists WASAPI2 capture devices, defaults first.
///
/// Only devices from the `wasapi2` provider with a non-empty `device.id` are
/// returned; that endpoint id is the value `wasapi2src device=` accepts.
/// Devices from other providers (for example `directsound`) and entries
/// without an endpoint id cannot be opened by `wasapi2src` and are skipped.
/// The WASAPI provider also exposes render endpoints as `Audio/Source` for
/// endpoint loopback; those are excluded so speakers are not offered as
/// microphones.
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
/// Empty and `auto` (case-insensitive, surrounding whitespace ignored) leave
/// the `device` property untouched so `wasapi2src` follows the system default
/// capture endpoint. A named value is trimmed and passed through as the
/// endpoint id.
pub fn build_mic_source(device: &str) -> Result<gst::Element, StartError> {
    ensure_gst()?;

    let element = gst::ElementFactory::make("wasapi2src")
        .build()
        .map_err(|err| unavailable(format!("wasapi2src: {err}")))?;
    if !element.has_property_with_type("device", gst::glib::Type::STRING) {
        return Err(unavailable(
            "wasapi2src is missing the `device` property or it has the wrong type",
        ));
    }

    let device = normalize_source(device);
    if !is_auto(device) {
        element.set_property("device", device);
    }

    Ok(element)
}

/// WASAPI microphone input.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsMicInput;

impl AudioInput for WindowsMicInput {
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        let source = normalize_source(&cfg.source);

        if is_auto(source) {
            probe_auto()
        } else {
            probe_named(source)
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

/// Selects the default capture endpoint, or any capture endpoint if the
/// provider does not mark one as default.
fn probe_auto() -> Result<AudioProbe, StartError> {
    let devices = list_input_devices()
        .map_err(|err| unavailable(format!("WASAPI2 microphone enumeration: {err}")))?;
    let selected = devices
        .iter()
        .find(|device| device.is_default)
        .or_else(|| devices.first())
        .ok_or_else(|| unavailable("WASAPI2 microphone input (no capture devices)"))?;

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
    let properties = device.properties()?;

    audio_device_from_properties(&properties, device.display_name().as_str())
}

/// Maps WASAPI2 device properties to the UI-facing record.
///
/// Only `device.api=wasapi2` devices with a non-empty `device.id` are
/// accepted. The endpoint id is preferred over any `node.name` because it is
/// the value `wasapi2src device=` opens.
fn audio_device_from_properties(properties: &gst::Structure, name: &str) -> Option<AudioDevice> {
    if !is_wasapi2_device(properties) || is_loopback_device(properties) {
        return None;
    }

    let id = properties.get::<&str>("device.id").ok()?.trim();
    if id.is_empty() {
        return None;
    }

    Some(AudioDevice {
        id: id.to_owned(),
        name: name.to_owned(),
        is_default: device_is_default(properties),
    })
}

/// Whether the device is published by the WASAPI2 provider.
fn is_wasapi2_device(properties: &gst::Structure) -> bool {
    properties
        .get::<&str>("device.api")
        .is_ok_and(|api| api.eq_ignore_ascii_case("wasapi2"))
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
    fn inactive_sessions_are_usable_but_expired_sessions_are_not() {
        use windows::Win32::Media::Audio::{AudioSessionStateActive, AudioSessionStateInactive};

        assert!(session_state_is_usable(AudioSessionStateActive));
        assert!(session_state_is_usable(AudioSessionStateInactive));
        assert!(!session_state_is_usable(AudioSessionStateExpired));
        assert!(
            session_state_is_usable(AudioSessionState(99)),
            "unknown states are treated as usable to avoid false negatives"
        );
    }

    #[test]
    fn process_tree_includes_all_descendants() {
        let parents = [
            (10, None),
            (11, Some(10)),
            (12, Some(11)),
            (20, None),
            (21, Some(20)),
            (99, Some(1234)),
        ];

        let mut ids = process_tree_ids(10, &parents);
        ids.sort_unstable();
        assert_eq!(ids, [10, 11, 12]);
    }

    #[test]
    fn build_reuses_the_probed_process_when_it_is_still_valid() {
        let processes = vec![process(10), process(20)];
        let mut checked = Vec::new();

        let selected = select_build_process(Some(20), &processes, "auto", |pid| {
            checked.push(pid);
            Ok(pid == 20)
        })
        .unwrap();

        assert_eq!(selected.pid, 20);
        assert_eq!(checked, [20]);
    }

    #[test]
    fn build_replaces_a_stale_probed_process() {
        let processes = vec![process(20)];

        // PID 10 was probed but VRChat restarted before build_src.
        let selected =
            select_build_process(Some(10), &processes, "auto", |pid| Ok(pid == 20)).unwrap();

        assert_eq!(selected.pid, 20);
    }

    #[test]
    fn numeric_selector_ignores_the_probed_pid() {
        let processes = vec![process(10), process(20)];

        let selected =
            select_build_process(Some(20), &processes, "10", |pid| Ok(pid == 10)).unwrap();

        assert_eq!(selected.pid, 10);
    }

    #[test]
    fn loopback_resilience_enables_only_supported_properties() {
        let all = loopback_resilience_properties(|_| true);
        assert_eq!(
            all,
            ["loopback-silence-on-device-mute", "continue-on-error"]
        );

        let old_runtime = loopback_resilience_properties(|property| {
            property == "loopback-silence-on-device-mute"
        });
        assert_eq!(old_runtime, ["loopback-silence-on-device-mute"]);

        assert!(loopback_resilience_properties(|_| false).is_empty());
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
    fn auto_source_selects_the_first_process_with_an_active_session() {
        let processes = vec![process(10), process(20), process(30)];
        let mut checked = Vec::new();

        let selected = select_process(&processes, "auto", |pid| {
            checked.push(pid);
            Ok(pid == 20)
        })
        .unwrap();

        assert_eq!(selected.pid, 20);
        assert_eq!(checked, [10, 20]);
    }

    #[test]
    fn auto_source_only_fails_after_all_processes_are_inactive() {
        let processes = vec![process(10), process(20)];
        let mut checked = Vec::new();

        let error = select_process(&processes, "auto", |pid| {
            checked.push(pid);
            Ok(false)
        })
        .unwrap_err();

        assert_eq!(checked, [10, 20]);
        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("audio session")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn auto_source_skips_session_check_errors_until_a_process_is_active() {
        let processes = vec![process(10), process(20), process(30)];

        let selected = select_process(&processes, "auto", |pid| {
            if pid == 10 {
                Err(unavailable("session probe failed"))
            } else {
                Ok(pid == 30)
            }
        })
        .unwrap();

        assert_eq!(selected.pid, 30);
    }

    #[test]
    fn auto_source_surfaces_the_first_session_error_when_none_are_active() {
        let processes = vec![process(10), process(20)];

        let error = select_process(&processes, "auto", |_| {
            Err(unavailable("session probe failed"))
        })
        .unwrap_err();

        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("probe failed")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn numeric_source_requires_the_exact_active_pid() {
        let processes = vec![process(10), process(20)];
        let mut checked = Vec::new();

        let selected = select_process(&processes, "20", |pid| {
            checked.push(pid);
            Ok(true)
        })
        .unwrap();

        assert_eq!(selected.pid, 20);
        assert_eq!(checked, [20]);
        assert!(select_process(&processes, "30", |_| Ok(true)).is_err());
        assert!(
            select_process(&processes, "10", |_| Ok(false)).is_err(),
            "an exact pid still needs an active session"
        );
    }

    #[test]
    fn empty_and_case_insensitive_auto_selectors_are_normalized() {
        assert_eq!(normalize_source("  AUTO  "), "AUTO");
        assert!(is_auto(""));
        assert!(is_auto("  aUtO  "));
        assert!(!is_auto("VRChat.exe"));
    }

    #[test]
    fn non_numeric_non_auto_selector_is_rejected() {
        let processes = vec![process(10)];

        assert!(requested_pid("VRChat.exe").is_err());
        let error = select_process(&processes, "VRChat.exe", |_| Ok(true)).unwrap_err();
        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("VRChat.exe")),
            "unexpected error: {error:?}"
        );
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
        for property in LOOPBACK_RESILIENCE_PROPERTIES {
            if el.has_property_with_type(property, gst::glib::Type::BOOL) {
                assert!(
                    el.property::<bool>(property),
                    "{property} must be enabled when available"
                );
            }
        }
    }

    #[test]
    fn app_only_source_named_system_uses_the_process_selector() {
        let cfg = AudioSourceConfig {
            enabled: true,
            source: "system".into(),
            volume_db: 0.0,
            system_audio: false,
        };

        let error = WindowsVrchatAudio::new().probe(&cfg).unwrap_err();

        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("neither `auto` nor a PID")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn builds_endpoint_loopback_element_without_a_target_pid() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let el = build_wasapi2_system_source().unwrap();

        assert_eq!(el.factory().unwrap().name(), "wasapi2src");
        assert!(el.property::<bool>("loopback"));
        assert!(!el.property::<bool>("low-latency"));
        for property in LOOPBACK_RESILIENCE_PROPERTIES {
            if el.has_property_with_type(property, gst::glib::Type::BOOL) {
                assert!(
                    el.property::<bool>(property),
                    "{property} must be enabled when available"
                );
            }
        }
        if el.has_property("loopback-target-pid") {
            assert_eq!(
                el.property::<u32>("loopback-target-pid"),
                0,
                "endpoint loopback must not target a process"
            );
        }
    }

    #[test]
    fn system_probe_and_spec_do_not_require_vrchat() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let cfg = AudioSourceConfig {
            enabled: true,
            source: "custom-app".into(),
            volume_db: -3.0,
            system_audio: true,
        };
        match WindowsVrchatAudio::new().probe(&cfg) {
            Ok(probe) => {
                assert!(probe.available);
                assert_eq!(probe.description, "system output");
            }
            Err(StartError::AudioUnavailable(detail)) => assert_eq!(
                detail, "system audio output: no default render endpoint",
                "a missing endpoint is the only expected probe failure"
            ),
            Err(other) => panic!("unexpected probe error: {other:?}"),
        }

        let spec = WindowsVrchatAudio::new().build_src(&cfg).unwrap();
        assert_eq!(spec.name, "system");
        assert_eq!(spec.volume_db, -3.0);
        assert!(spec.enabled);
        assert!(spec.handle.is_none());
        assert!(spec.element.property::<bool>("loopback"));
        assert!(!spec.element.property::<bool>("low-latency"));
        if spec.element.has_property("loopback-target-pid") {
            assert_eq!(spec.element.property::<u32>("loopback-target-pid"), 0);
        }
    }

    #[test]
    fn system_probe_requires_a_default_render_endpoint() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let cfg = AudioSourceConfig {
            enabled: true,
            source: "custom-app".into(),
            volume_db: 0.0,
            system_audio: true,
        };
        let probe = WindowsVrchatAudio::new().probe(&cfg);

        match has_default_render_endpoint() {
            Ok(true) => assert!(probe.unwrap().available),
            Ok(false) => assert_eq!(
                probe.unwrap_err(),
                StartError::AudioUnavailable(
                    "system audio output: no default render endpoint".to_owned()
                )
            ),
            Err(other) => panic!("unexpected endpoint probe error: {other:?}"),
        }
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
    fn zero_process_id_is_rejected_without_touching_gstreamer() {
        let error = build_wasapi2_process_source(0).unwrap_err();

        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("nonzero")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn process_loopback_validation_rejects_a_plain_element() {
        gst::init().unwrap();
        if gst::ElementFactory::find("fakesink").is_none() {
            eprintln!("skipping: fakesink is not installed");
            return;
        }

        let element = gst::ElementFactory::make("fakesink").build().unwrap();
        let error = validate_process_loopback_properties(&element).unwrap_err();

        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("loopback")),
            "unexpected error: {error:?}"
        );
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
    fn mic_selectors_are_trimmed_and_auto_is_case_insensitive() {
        if !wasapi2_available() {
            eprintln!("skipping: wasapi2src is not installed");
            return;
        }

        let auto = build_mic_source("  aUtO  ").unwrap();
        assert_eq!(auto.property::<Option<String>>("device"), None);

        let named = build_mic_source("  \\device\\trimmed  ").unwrap();
        assert_eq!(named.property::<String>("device"), r"\device\trimmed");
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
            system_audio: false,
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
            system_audio: false,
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
    fn audio_device_requires_the_wasapi2_provider_and_device_id() {
        gst::init().unwrap();

        let wasapi = gst::Structure::builder("wasapi2-proplist")
            .field("device.api", "wasapi2")
            .field("device.id", r"\\?\device\endpoint")
            .field("device.default", true)
            .build();
        let device = audio_device_from_properties(&wasapi, "Mic").unwrap();
        assert_eq!(device.id, r"\\?\device\endpoint");
        assert_eq!(device.name, "Mic");
        assert!(device.is_default);

        let directsound = gst::Structure::builder("directsound-proplist")
            .field("device.api", "directsound")
            .field("device.id", "directsound-id")
            .build();
        assert!(audio_device_from_properties(&directsound, "Mic").is_none());

        let missing_id = gst::Structure::builder("wasapi2-proplist")
            .field("device.api", "wasapi2")
            .build();
        assert!(audio_device_from_properties(&missing_id, "Mic").is_none());

        let empty_id = gst::Structure::builder("wasapi2-proplist")
            .field("device.api", "wasapi2")
            .field("device.id", "")
            .build();
        assert!(audio_device_from_properties(&empty_id, "Mic").is_none());
    }

    #[test]
    fn audio_device_prefers_the_wasapi_endpoint_id_over_node_name() {
        gst::init().unwrap();

        let properties = gst::Structure::builder("wasapi2-proplist")
            .field("device.api", "wasapi2")
            .field("device.id", "endpoint-id")
            .field("node.name", "node-name")
            .build();
        let device = audio_device_from_properties(&properties, "Display").unwrap();

        assert_eq!(device.id, "endpoint-id");
    }

    #[test]
    fn audio_device_without_device_id_does_not_fall_back_to_display_name() {
        gst::init().unwrap();

        let node_name_only = gst::Structure::builder("wasapi2-proplist")
            .field("device.api", "wasapi2")
            .field("node.name", "node-name")
            .build();

        assert!(audio_device_from_properties(&node_name_only, "Display").is_none());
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
    fn loopback_render_endpoints_are_excluded_from_microphones() {
        gst::init().unwrap();

        let speaker = gst::Structure::builder("wasapi2-proplist")
            .field("device.api", "wasapi2")
            .field("device.id", "speaker-endpoint")
            .field("wasapi2.device.loopback", true)
            .build();
        assert!(is_loopback_device(&speaker));
        assert!(audio_device_from_properties(&speaker, "Speakers").is_none());

        let microphone = gst::Structure::builder("wasapi2-proplist")
            .field("device.api", "wasapi2")
            .field("device.id", "mic-endpoint")
            .field("wasapi2.device.loopback", false)
            .build();
        assert!(!is_loopback_device(&microphone));
        assert!(audio_device_from_properties(&microphone, "Mic").is_some());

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
            system_audio: false,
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
            system_audio: false,
        };

        let probe = WindowsMicInput.probe(&cfg).unwrap();

        assert!(probe.available);
        assert!(!probe.description.is_empty());
    }
}

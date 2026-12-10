// SPDX-License-Identifier: GPL-3.0-or-later

//! Linux platform construction for the application shell.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use vrc_core::config::Config;
use vrc_core::encoder::Platform;
use vrc_core::error::StartError;
use vrc_gstpipe::engine::GstEngine;
use vrc_platform::AppPaths;
use vrc_platform::audio::{
    AudioInput, Notification, Notifier, OscSink, RealDiskSpace, SystemClock,
};
#[cfg(feature = "test-source")]
use vrc_platform::audio::{AudioProbe, AudioSourceConfig, AudioSourceSpec};
use vrc_platform::video::VideoInput;
use vrc_platform_linux::{
    LinuxAutostart, LinuxMicInput, LinuxPaths, LinuxVrchatInput, PipeWireVideoInput,
    SystemCommandRunner,
};

use crate::controller::ControllerDeps;

/// Build the controller's real Linux dependencies.
///
/// The shell owns notifications and OSC, so the controller receives no-op
/// sinks that never touch a desktop notification daemon or the network.
pub fn build_platform(
    paths: LinuxPaths,
    config: Config,
    test_source: bool,
) -> Result<ControllerDeps, StartError> {
    if test_source && !cfg!(feature = "test-source") {
        return Err(StartError::Other(
            "--test-source requires a build with the `test-source` feature".to_owned(),
        ));
    }

    let update = crate::update::platform_backend(paths.cache_dir());

    Ok(ControllerDeps {
        config,
        paths: Box::new(paths),
        video: select_video(test_source),
        vrchat_audio: select_vrchat_audio(test_source),
        mic_audio: select_mic_audio(test_source),
        engine: Box::new(GstEngine::new()?),
        notifier: Box::new(NoopNotifier),
        osc: Box::new(NoopOsc),
        clock: Box::new(SystemClock),
        disk: Box::new(RealDiskSpace),
        update,
    })
}

/// Autostart manager for the current executable.
///
/// Packaged Linux builds keep the real binary under `/opt` and expose a
/// wrapper in `/usr/bin` that sets the bundled GStreamer environment. An
/// autostart entry must invoke the wrapper, not the private binary directly.
pub fn autostart(paths: LinuxPaths) -> LinuxAutostart {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("vrc-stream-recorder"));
    let wrapper = PathBuf::from("/usr/bin/vrc-stream-recorder");
    LinuxAutostart {
        paths,
        exe: packaged_launcher(exe, wrapper.exists()),
    }
}

/// Choose the installed wrapper for a packaged private executable.
fn packaged_launcher(exe: PathBuf, wrapper_exists: bool) -> PathBuf {
    let private_prefix = Path::new("/opt/vrc-stream-recorder");
    if wrapper_exists && exe.starts_with(private_prefix) {
        PathBuf::from("/usr/bin/vrc-stream-recorder")
    } else {
        exe
    }
}

/// Print the `--check` environment report.
///
/// Returns success when every required GStreamer element is present.
pub fn check_command() -> ExitCode {
    let report = vrc_gstpipe::check(Platform::Linux);

    println!("GStreamer: {}", report.gstreamer_version);
    println!("Missing: {:?}", report.missing_required);
    println!("Optional: {:?}", report.missing_optional);
    println!("Encoders: {:?}", report.encoders);
    println!("AAC: {}", report.aac.as_deref().unwrap_or("none"));
    println!(
        "PipeWire video: {}",
        pipewire_video().unwrap_or_else(|| "none".to_owned())
    );
    println!(
        "PulseAudio mic: {}",
        pulseaudio_mic().unwrap_or_else(|| "none".to_owned())
    );

    if report.missing_required.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Whether the process has a runtime socket to talk to a PipeWire daemon.
fn pipewire_available() -> bool {
    std::env::var_os("PIPEWIRE_REMOTE").is_some() || runtime_socket("pipewire-0")
}

/// Whether the process has a PulseAudio/PipeWire-Pulse endpoint.
fn pulse_available() -> bool {
    std::env::var_os("PULSE_SERVER").is_some() || runtime_socket("pulse/native")
}

/// Check for a socket under `XDG_RUNTIME_DIR`.
fn runtime_socket(name: &str) -> bool {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .is_some_and(|dir| dir.join(name).exists())
}

/// Describe the VRChat camera node, if PipeWire exposes it.
fn pipewire_video() -> Option<String> {
    if !pipewire_available() {
        return None;
    }
    let nodes = PipeWireVideoInput::new(SystemCommandRunner)
        .discover_nodes()
        .ok()?;

    nodes
        .into_iter()
        .find(|node| {
            let text = format!("{} {}", node.name, node.description).to_lowercase();
            text.contains("vrcsender1") || text.contains("spout2pw")
        })
        .map(|node| format!("{} ({})", node.name, node.description))
}

/// Name of the default PulseAudio-compatible capture device, if any.
fn pulseaudio_mic() -> Option<String> {
    if !pulse_available() {
        return None;
    }
    let devices = vrc_platform_linux::list_input_devices().ok()?;
    devices
        .iter()
        .find(|device| device.is_default)
        .or_else(|| devices.first())
        .map(|device| device.name.clone())
}

#[cfg(feature = "test-source")]
fn select_video(test_source: bool) -> Box<dyn VideoInput> {
    if test_source {
        Box::new(vrc_platform_linux::TestVideoInput::new())
    } else {
        Box::new(PipeWireVideoInput::new(SystemCommandRunner))
    }
}

#[cfg(not(feature = "test-source"))]
fn select_video(_test_source: bool) -> Box<dyn VideoInput> {
    Box::new(PipeWireVideoInput::new(SystemCommandRunner))
}

#[cfg(feature = "test-source")]
fn select_vrchat_audio(test_source: bool) -> Box<dyn AudioInput> {
    if test_source {
        Box::new(TestAudioInput::new("vrchat"))
    } else {
        Box::new(LinuxVrchatInput::new())
    }
}

#[cfg(not(feature = "test-source"))]
fn select_vrchat_audio(_test_source: bool) -> Box<dyn AudioInput> {
    Box::new(LinuxVrchatInput::new())
}

#[cfg(feature = "test-source")]
fn select_mic_audio(test_source: bool) -> Box<dyn AudioInput> {
    if test_source {
        Box::new(TestAudioInput::new("mic"))
    } else {
        Box::new(LinuxMicInput)
    }
}

#[cfg(not(feature = "test-source"))]
fn select_mic_audio(_test_source: bool) -> Box<dyn AudioInput> {
    Box::new(LinuxMicInput)
}

/// Controller notifier placeholder: the shell applies `Notify` effects.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopNotifier;

impl Notifier for NoopNotifier {
    fn notify(&self, _notification: &Notification) {}
}

/// OSC placeholder until Task 25 owns the real service.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopOsc;

impl OscSink for NoopOsc {
    fn set_record(&self, _on: bool) {}

    fn chatbox(&self, _message: &str) {}
}

/// Live synthetic audio source used by `--test-source`.
#[cfg(feature = "test-source")]
#[derive(Debug, Clone, Copy)]
pub struct TestAudioInput {
    label: &'static str,
}

#[cfg(feature = "test-source")]
impl TestAudioInput {
    /// Create a test source with a diagnostic label.
    pub fn new(label: &'static str) -> TestAudioInput {
        TestAudioInput { label }
    }
}

#[cfg(feature = "test-source")]
impl AudioInput for TestAudioInput {
    fn probe(&self, _cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        Ok(AudioProbe {
            available: true,
            description: format!("{} test source", self.label),
        })
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        let element = gstreamer::ElementFactory::make("audiotestsrc")
            .property("is-live", true)
            .property_from_str("wave", "sine")
            .build()
            .map_err(|err| StartError::Other(format!("failed to create audiotestsrc: {err}")))?;

        Ok(AudioSourceSpec {
            element,
            volume_db: cfg.volume_db,
            enabled: cfg.enabled,
            name: self.label,
            handle: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_private_binary_uses_the_installed_wrapper() {
        assert_eq!(
            packaged_launcher(
                PathBuf::from("/opt/vrc-stream-recorder/vrc-stream-recorder"),
                true
            ),
            PathBuf::from("/usr/bin/vrc-stream-recorder")
        );
    }

    #[test]
    fn uninstalled_or_source_binary_is_kept() {
        let source = PathBuf::from("/home/user/target/release/vrc-stream-recorder");
        assert_eq!(packaged_launcher(source.clone(), true), source);
        assert_eq!(
            packaged_launcher(
                PathBuf::from("/opt/vrc-stream-recorder/vrc-stream-recorder"),
                false
            ),
            PathBuf::from("/opt/vrc-stream-recorder/vrc-stream-recorder")
        );
    }
}

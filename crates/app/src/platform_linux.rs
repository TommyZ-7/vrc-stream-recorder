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
/// The entry must invoke a stable launcher rather than a versioned or private
/// binary. AppImages expose `$APPIMAGE`; packaged `/opt` builds use the
/// `/usr/bin` wrapper; portable tarballs keep their root launcher next to the
/// private `usr/bin` binary. Source builds use the current executable.
pub fn autostart(paths: LinuxPaths) -> LinuxAutostart {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("vrc-stream-recorder"));
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let wrapper = PathBuf::from("/usr/bin/vrc-stream-recorder");
    let portable = portable_launcher(&exe, Path::is_file);

    LinuxAutostart {
        paths,
        exe: autostart_launcher(exe, appimage, wrapper.is_file(), portable),
    }
}

/// Choose the executable written to the autostart entry.
///
/// `portable` is the already-resolved root launcher for a tarball install.
fn autostart_launcher(
    exe: PathBuf,
    appimage: Option<PathBuf>,
    wrapper_exists: bool,
    portable: Option<PathBuf>,
) -> PathBuf {
    if let Some(appimage) = appimage {
        return appimage;
    }

    if wrapper_exists && exe.starts_with("/opt/vrc-stream-recorder") {
        return PathBuf::from("/usr/bin/vrc-stream-recorder");
    }

    portable.unwrap_or(exe)
}

/// Resolve the stable root launcher of a portable tar install.
///
/// Portable builds place the real binary at `<root>/usr/bin/vrc-stream-recorder`
/// and a launcher at `<root>/vrc-stream-recorder` that sets up the bundled
/// runtime. Only that exact layout is recognized, so a source build under
/// `target/release` is never mistaken for a portable install.
fn portable_launcher(exe: &Path, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let file_name = exe.file_name()?;
    if file_name != "vrc-stream-recorder" {
        return None;
    }
    let bin = exe.parent()?;
    let usr = bin.parent()?;
    if bin.file_name()? != "bin" || usr.file_name()? != "usr" {
        return None;
    }
    let root = usr.parent()?;
    let launcher = root.join("vrc-stream-recorder");

    (is_file(&launcher) && launcher != exe).then_some(launcher)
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
            autostart_launcher(
                PathBuf::from("/opt/vrc-stream-recorder/vrc-stream-recorder"),
                None,
                true,
                None,
            ),
            PathBuf::from("/usr/bin/vrc-stream-recorder")
        );
    }

    #[test]
    fn uninstalled_or_source_binary_is_kept() {
        let source = PathBuf::from("/home/user/target/release/vrc-stream-recorder");
        assert_eq!(autostart_launcher(source.clone(), None, true, None), source);
        assert_eq!(
            autostart_launcher(
                PathBuf::from("/opt/vrc-stream-recorder/vrc-stream-recorder"),
                None,
                false,
                None,
            ),
            PathBuf::from("/opt/vrc-stream-recorder/vrc-stream-recorder")
        );
    }

    #[test]
    fn appimage_path_wins_over_packaged_and_portable_launchers() {
        let appimage = PathBuf::from("/home/user/Apps/VRC Stream Recorder.AppImage");

        assert_eq!(
            autostart_launcher(
                PathBuf::from("/opt/vrc-stream-recorder/vrc-stream-recorder"),
                Some(appimage.clone()),
                true,
                Some(PathBuf::from("/portable/vrc-stream-recorder")),
            ),
            appimage
        );
    }

    #[test]
    fn portable_launcher_wins_over_the_private_binary() {
        let private = PathBuf::from("/home/user/VRCStreamRecorder/usr/bin/vrc-stream-recorder");
        let launcher = PathBuf::from("/home/user/VRCStreamRecorder/vrc-stream-recorder");

        assert_eq!(
            autostart_launcher(private, None, false, Some(launcher.clone())),
            launcher
        );
    }

    #[test]
    fn portable_launcher_is_only_recognized_for_the_usr_bin_layout() {
        let root = Path::new("/home/user/VRCStreamRecorder");
        let private = root.join("usr/bin/vrc-stream-recorder");
        let launcher = root.join("vrc-stream-recorder");

        assert_eq!(
            portable_launcher(&private, |path| path == launcher),
            Some(launcher)
        );
        assert_eq!(
            portable_launcher(&private, |_| false),
            None,
            "a missing root launcher must not be used"
        );
        assert_eq!(
            portable_launcher(
                Path::new("/home/user/target/release/vrc-stream-recorder"),
                |_| true
            ),
            None,
            "source builds must not be treated as portable installs"
        );
    }

    #[test]
    fn appimage_exec_line_is_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let appimage = PathBuf::from("/home/user/My Apps/VRC Stream Recorder.AppImage");
        let auto = LinuxAutostart {
            paths: LinuxPaths::for_test(dir.path()),
            exe: autostart_launcher(
                PathBuf::from("/opt/vrc-stream-recorder/vrc-stream-recorder"),
                Some(appimage),
                true,
                None,
            ),
        };

        auto.set(true).unwrap();

        let text = std::fs::read_to_string(auto.desktop_path()).unwrap();
        assert!(
            text.contains("Exec=\"/home/user/My Apps/VRC Stream Recorder.AppImage\" --autostart"),
            "Exec line was not quoted: {text}"
        );
    }
}

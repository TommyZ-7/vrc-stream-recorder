// SPDX-License-Identifier: GPL-3.0-or-later

//! Linux platform construction for the application shell.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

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
use vrc_platform::video::{VideoInput, VideoNode};
use vrc_platform_linux::{
    AudioDevice, LinuxAutostart, LinuxMicInput, LinuxNotifier, LinuxPaths, LinuxTray,
    LinuxVrchatInput, PipeWireVideoInput, SystemCommandRunner,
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
    build_platform_with_registry(
        paths,
        config,
        test_source,
        crate::update::GuiRegistry::default(),
    )
}

/// Build controller dependencies bound to the daemon's GUI PID registry.
pub fn build_platform_with_registry(
    paths: LinuxPaths,
    config: Config,
    test_source: bool,
    gui_registry: crate::update::GuiRegistry,
) -> Result<ControllerDeps, StartError> {
    if test_source && !cfg!(feature = "test-source") {
        return Err(StartError::Other(
            "--test-source requires a build with the `test-source` feature".to_owned(),
        ));
    }

    let update = crate::update::platform_backend_with_registry(paths.cache_dir(), gui_registry);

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

/// Run the headless recording daemon on Linux.
pub fn run_daemon(args: crate::daemon::DaemonArgs) -> ExitCode {
    if args.test_source && !cfg!(feature = "test-source") {
        eprintln!("--test-source requires a build with the `test-source` feature");
        return ExitCode::from(2);
    }

    let diagnostics = Arc::new(vrc_diagnostics::Diagnostics::new(2000));
    if let Err(err) = vrc_diagnostics::init_logging(diagnostics.clone(), args.debug) {
        eprintln!("failed to install the diagnostics logger: {err}");
    }
    if let Err(err) = vrc_gstpipe::init() {
        eprintln!("GStreamer initialization failed: {err}");
        return ExitCode::FAILURE;
    }
    log::info!(
        "GStreamer {} initialized (build API 1.24)",
        vrc_gstpipe::runtime_version()
    );

    let paths = LinuxPaths::from_env();
    let (config, config_error) = Config::load_or_default(&paths.config_file());
    if let Some(err) = config_error {
        log::warn!("failed to load config, using defaults: {err}");
    }

    if let Err(err) = crate::process::ensure_runtime_dir(&paths.runtime_dir()) {
        log::warn!("failed to prepare the runtime directory: {err}");
    }
    let endpoint = vrc_ipc::daemon_endpoint(&paths.runtime_dir());
    let listener = match vrc_ipc::FrameListener::bind(&endpoint) {
        Ok(listener) => Some(listener),
        Err(vrc_ipc::IpcError::AlreadyRunning) => return ExitCode::SUCCESS,
        Err(err) => {
            log::error!("daemon IPC listener unavailable: {err}");
            eprintln!("daemon IPC listener unavailable: {err}");
            return ExitCode::FAILURE;
        }
    };

    let gui_registry = crate::update::GuiRegistry::new();
    let deps = match build_platform_with_registry(
        paths.clone(),
        config.clone(),
        args.test_source,
        gui_registry.clone(),
    ) {
        Ok(deps) => deps,
        Err(err) => {
            eprintln!("failed to initialize the recording platform: {err}");
            return ExitCode::FAILURE;
        }
    };

    let language = vrc_core::config::Language::resolve(
        config.system.language,
        sys_locale::get_locale().as_deref(),
    );
    let i18n = Arc::new(RwLock::new(vrc_core::i18n::I18n::new(language)));

    let (osc_tx, osc_rx) = crossbeam_channel::unbounded();
    let osc_state = vrc_osc::OscInitialState::current(
        false,
        config.audio.mic_enabled,
        config.audio.vrchat_enabled,
        config.audio.vrchat_system_audio,
        config.system.immediate_mode,
    );
    let (osc_service, osc_startup_error) = if config.osc.enabled {
        match vrc_osc::OscService::start_with_state(config.osc.clone(), osc_tx.clone(), osc_state) {
            Ok(service) => (Some(service), None),
            Err(err) => {
                log::warn!("OSC is unavailable: {err}");
                (None, Some(err))
            }
        }
    } else {
        (None, None)
    };

    let (tray_tx, tray_rx) = crossbeam_channel::unbounded();
    let initial_model = {
        let snapshot = vrc_core::state::AppSnapshot::default();
        let i18n = i18n.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::shell::tray_model(&snapshot, &i18n)
    };
    let tray: Option<Box<dyn vrc_platform::tray::TrayBackend>> =
        match LinuxTray::new(Arc::new(std::sync::Mutex::new(initial_model)), tray_tx) {
            Ok(tray) => Some(Box::new(tray)),
            Err(err) => {
                log::warn!("system tray unavailable: {err}");
                None
            }
        };

    let notifier: Arc<dyn Notifier> = Arc::new(LinuxNotifier::new(i18n.clone()));
    let autostart_manager = autostart(paths.clone());
    let autostart_callback: crate::daemon::runtime::AutostartFn = Box::new(move |enabled| {
        autostart_manager
            .set(enabled)
            .map_err(|err| err.to_string())
    });

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("vrc-stream-recorder"));
    let settings_launcher: Arc<dyn crate::daemon::SettingsLauncher> = Arc::new(
        crate::daemon::settings_launcher::ProcessSettingsLauncher::new(exe, paths.runtime_dir()),
    );
    let parts = crate::daemon::DaemonParts {
        controller_deps: deps,
        paths: Box::new(paths),
        diagnostics,
        i18n,
        tray,
        tray_rx,
        notifier: Some(notifier),
        autostart: Some(autostart_callback),
        settings_launcher,
        listener,
        osc_service,
        osc_tx,
        osc_rx,
        osc_startup_error,
        install_signal_handlers: true,
        gui_registry,
    };
    crate::daemon::run(parts)
}

/// Run the settings GUI process on Linux.
pub fn run_gui(args: crate::args::GuiArgs) -> ExitCode {
    if args.test_source && !cfg!(feature = "test-source") {
        eprintln!("--test-source requires a build with the `test-source` feature");
        return ExitCode::from(2);
    }
    let paths = LinuxPaths::from_env();
    crate::gui::launcher::run_settings_process(&args, Arc::new(paths))
}

/// Run the no-role launch logic on Linux.
pub fn run_launcher(args: crate::args::LauncherArgs) -> ExitCode {
    if args.test_source && !cfg!(feature = "test-source") {
        eprintln!("--test-source requires a build with the `test-source` feature");
        return ExitCode::from(2);
    }
    let paths = LinuxPaths::from_env();
    crate::gui::launcher::run_launcher(&args, Arc::new(paths))
}

/// Forward SIGTERM/SIGINT to the controller as a graceful Quit command.
pub fn spawn_daemon_signal_bridge(
    commands: crossbeam_channel::Sender<crate::commands::Command>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut signals = match signal_hook::iterator::Signals::new([
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
        ]) {
            Ok(signals) => signals,
            Err(err) => {
                log::warn!("failed to install termination signal handlers: {err}");
                return;
            }
        };
        for signal in signals.forever() {
            log::info!("received signal {signal}; finalizing and quitting");
            if commands.send(crate::commands::Command::Quit).is_err() {
                break;
            }
        }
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
    println!("PipeWire runtime: {}", runtime_status(pipewire_available()));
    println!("PipeWire video: {}", pipewire_video_status());
    println!("PulseAudio runtime: {}", runtime_status(pulse_available()));
    println!("PulseAudio mic: {}", pulseaudio_mic_status());

    if check_report_passes(&report) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Whether `--check` may report success.
///
/// The recording pipeline always builds an AAC track, so a missing AAC encoder
/// must fail the check even when every element name in the required list
/// exists.
fn check_report_passes(report: &vrc_gstpipe::CheckReport) -> bool {
    report.missing_required.is_empty() && report.aac.is_some()
}

/// Human-readable runtime-socket availability.
fn runtime_status(available: bool) -> &'static str {
    if available {
        "available"
    } else {
        "unavailable (no runtime socket)"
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

/// Describe the VRChat camera node truthfully, including why it is absent.
fn pipewire_video_status() -> String {
    if !pipewire_available() {
        return "unavailable (no PipeWire runtime socket)".to_owned();
    }

    match PipeWireVideoInput::new(SystemCommandRunner).discover_nodes() {
        Ok(nodes) => describe_camera(&nodes)
            .unwrap_or_else(|| "none (no Spout2PW/VRChat camera node)".to_owned()),
        Err(err) => format!("unavailable ({err})"),
    }
}

/// Render the selected camera node from a discovery result.
fn describe_camera(nodes: &[VideoNode]) -> Option<String> {
    nodes
        .iter()
        .find(|node| {
            let text = format!("{} {}", node.name, node.description).to_lowercase();
            text.contains("vrcsender1") || text.contains("spout2pw")
        })
        .map(|node| format!("{} ({})", node.name, node.description))
}

/// Describe the default microphone truthfully, including why it is absent.
fn pulseaudio_mic_status() -> String {
    if !pulse_available() {
        return "unavailable (no PulseAudio/PipeWire-Pulse runtime socket)".to_owned();
    }

    match vrc_platform_linux::list_input_devices() {
        Ok(devices) => {
            describe_mic(&devices).unwrap_or_else(|| "none (no capture devices)".to_owned())
        }
        Err(err) => format!("unavailable ({err})"),
    }
}

/// Render the default (or first) capture device from a discovery result.
fn describe_mic(devices: &[AudioDevice]) -> Option<String> {
    devices
        .iter()
        .find(|device| device.is_default)
        .or_else(|| devices.first())
        .map(|device| format!("{} ({})", device.name, device.id))
}

#[cfg(feature = "test-source")]
fn select_video(test_source: bool) -> Arc<dyn VideoInput> {
    if test_source {
        Arc::new(vrc_platform_linux::TestVideoInput::new())
    } else {
        Arc::new(PipeWireVideoInput::new(SystemCommandRunner))
    }
}

#[cfg(not(feature = "test-source"))]
fn select_video(_test_source: bool) -> Arc<dyn VideoInput> {
    Arc::new(PipeWireVideoInput::new(SystemCommandRunner))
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

    #[test]
    fn check_reports_runtime_availability_without_crashing() {
        assert_eq!(runtime_status(true), "available");
        assert_eq!(runtime_status(false), "unavailable (no runtime socket)");
    }

    #[test]
    fn check_fails_when_no_aac_encoder_is_available() {
        let mut report = vrc_gstpipe::CheckReport {
            gstreamer_version: "1.24.0".to_owned(),
            missing_required: Vec::new(),
            missing_optional: Vec::new(),
            encoders: vec!["x264enc".to_owned()],
            aac: None,
        };
        assert!(
            !check_report_passes(&report),
            "a missing AAC encoder must not report --check success"
        );

        report.aac = Some("aacenc".to_owned());
        assert!(check_report_passes(&report));

        report.missing_required.push("mp4mux".to_owned());
        assert!(!check_report_passes(&report));
    }

    #[test]
    fn camera_status_prefers_the_spout2pw_node() {
        let nodes = vec![
            VideoNode {
                id: 1,
                name: "Desktop".to_owned(),
                description: "Screen capture".to_owned(),
            },
            VideoNode {
                id: 2,
                name: "VRCSender1".to_owned(),
                description: "VRChat camera".to_owned(),
            },
        ];

        assert_eq!(
            describe_camera(&nodes),
            Some("VRCSender1 (VRChat camera)".to_owned())
        );
        assert_eq!(describe_camera(&nodes[..1]), None);
    }

    #[test]
    fn camera_status_recognizes_spout2pw_stream_output_node_names() {
        let nodes = vec![VideoNode {
            id: 42,
            name: "spout2pw.VRChat.VRCSender1".to_owned(),
            description: "Spout2PW (VRChat): VRCSender1".to_owned(),
        }];

        assert_eq!(
            describe_camera(&nodes),
            Some("spout2pw.VRChat.VRCSender1 (Spout2PW (VRChat): VRCSender1)".to_owned())
        );
    }

    #[test]
    fn mic_status_prefers_the_default_device() {
        let devices = vec![
            AudioDevice {
                id: "alsa_input.first".to_owned(),
                name: "First".to_owned(),
                is_default: false,
            },
            AudioDevice {
                id: "alsa_input.default".to_owned(),
                name: "Default".to_owned(),
                is_default: true,
            },
        ];

        assert_eq!(
            describe_mic(&devices),
            Some("Default (alsa_input.default)".to_owned())
        );
        assert_eq!(
            describe_mic(&devices[..1]),
            Some("First (alsa_input.first)".to_owned())
        );
        assert_eq!(describe_mic(&[]), None);
    }
}

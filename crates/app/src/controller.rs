// SPDX-License-Identifier: GPL-3.0-or-later

//! Synchronous recording controller.
//!
//! [`Controller::handle`] runs every preflight check, builds the pipeline
//! request, and drives the recording engine. It returns [`SideEffect`] values
//! instead of touching the tray, OSC, or UI directly, so the app shell owns
//! those integrations and tests can assert on exactly what was requested.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vrc_core::config::{Config, ConfigFieldError, Language};
use vrc_core::encoder::Platform;
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::i18n::I18n;
use vrc_core::plan::RecordingPlan;
use vrc_core::state::{
    AppSnapshot, ErrorKind, ErrorState, RecordingSession, ResolvedPath, StartStep, State,
    StopReason,
};
use vrc_gstpipe::audio::build_audio_tracks;
use vrc_gstpipe::encoder::{ResolvedEncoder, resolve_encoders};
use vrc_gstpipe::engine::{EngineEvent, RecordingEngine, SplitError, StartRequest};
use vrc_osc::OscEvent;
use vrc_platform::audio::{
    AudioInput, AudioSourceConfig, Clock, DiskSpace, Notification, Notifier, OscSink,
};
use vrc_platform::{AppPaths, PlatformError, VideoInput, VideoInputInfo};
use vrc_updater::UpdateInfo;

use crate::commands::{Command, StartOrigin, StopOrigin};
use crate::update::{
    self, UPDATE_CHECK_INTERVAL, UpdateBackend, UpdateOutcome, UpdateService, next_check_delay,
};

/// Bytes in one GiB.
const GIB: u64 = 1024 * 1024 * 1024;

/// Stop recording when no new video frame arrived for this long.
const INPUT_LOSS_TIMEOUT: Duration = Duration::from_secs(5);

/// Minimum spacing between free-space probes while recording.
const DISK_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// Everything the controller needs from the outside world.
pub struct ControllerDeps {
    /// Settings loaded at startup.
    pub config: Config,
    /// Platform directories.
    pub paths: Box<dyn AppPaths>,
    /// VRChat camera capture, shared with the immediate-signal watcher.
    pub video: Arc<dyn VideoInput>,
    /// VRChat application audio capture.
    pub vrchat_audio: Box<dyn AudioInput>,
    /// Microphone capture.
    pub mic_audio: Box<dyn AudioInput>,
    /// Recording engine.
    pub engine: Box<dyn RecordingEngine>,
    /// Desktop notifications.
    pub notifier: Box<dyn Notifier>,
    /// OSC output.
    pub osc: Box<dyn OscSink>,
    /// Time source.
    pub clock: Box<dyn Clock>,
    /// Free-space probe.
    pub disk: Box<dyn DiskSpace>,
    /// Signed update backend. `None` in tests and unsupported builds.
    pub update: Option<Box<dyn UpdateBackend>>,
}

/// Input accepted by the controller worker.
#[derive(Debug, Clone, PartialEq)]
pub enum ControllerInput {
    /// Legacy/local command path (tray, OSC, signals, tests).
    Command(Command),
    /// Validated save request arriving from the settings GUI over IPC.
    SaveConfig { request_id: u64, config: Config },
}

/// Explicit outcome of one settings-GUI save request.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum SaveConfigOutcome {
    /// Config was validated, written atomically, and applied.
    Saved(Config),
    /// Validation rejected the submitted config; nothing was written.
    Rejected(Vec<ConfigFieldError>),
    /// Atomic write failed; the previous config remains active.
    WriteFailed(String),
}

/// Something the app shell must do after handling a command.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum SideEffect {
    /// Show a desktop notification.
    Notify(Notification),
    /// Set VRChat's OSC record toggle.
    OscRecord(bool),
    /// The controller persisted a new configuration and the shell may reload
    /// the file.
    ConfigSaved,
    /// The snapshot changed and the tray/UI must refresh.
    SnapshotChanged,
    /// Open or focus the settings window.
    ShowSettings,
    /// Open a folder in the file manager.
    OpenFolder(PathBuf),
    /// Stop the event loop and exit the application.
    Quit,
    /// Reply to an IPC save request after the daemon reloads its copies.
    ConfigSaveFinished {
        request_id: u64,
        outcome: SaveConfigOutcome,
    },
}

/// Synchronous controller driving the recorder state machine.
pub struct Controller {
    config: Config,
    paths: Box<dyn AppPaths>,
    video: Arc<dyn VideoInput>,
    vrchat_audio: Box<dyn AudioInput>,
    mic_audio: Box<dyn AudioInput>,
    engine: Box<dyn RecordingEngine>,
    _notifier: Box<dyn Notifier>,
    _osc: Box<dyn OscSink>,
    clock: Box<dyn Clock>,
    disk: Box<dyn DiskSpace>,
    state: State,
    immediate_signal: bool,
    immediate_latched: bool,
    last_error: Option<ErrorState>,
    resolved: Option<ResolvedPath>,
    video_info: Option<VideoInputInfo>,
    encoders: Vec<ResolvedEncoder>,
    last_frame_at: Option<Instant>,
    last_disk_check: Option<Instant>,
    update: Option<UpdateService>,
    available_update: Option<UpdateInfo>,
    queued_update: Option<UpdateInfo>,
    queued_check: bool,
    check_in_flight: bool,
    apply_in_flight: bool,
    rerun_manual_check: bool,
    apply_after_check: bool,
    next_update_check: Option<Instant>,
    update_state_dir: PathBuf,
}

impl Controller {
    /// Create an idle controller from its dependencies.
    pub fn new(deps: ControllerDeps) -> Controller {
        let update_state_dir = deps.paths.config_dir();
        let next_update_check = if deps.config.system.auto_update && deps.update.is_some() {
            let now = deps.clock.now();
            let last = update::last_update_check(&update_state_dir);
            next_check_delay(last, std::time::SystemTime::now()).map(|delay| now + delay)
        } else {
            None
        };

        Controller {
            config: deps.config,
            paths: deps.paths,
            video: deps.video,
            vrchat_audio: deps.vrchat_audio,
            mic_audio: deps.mic_audio,
            engine: deps.engine,
            _notifier: deps.notifier,
            _osc: deps.osc,
            clock: deps.clock,
            disk: deps.disk,
            state: State::Idle,
            immediate_signal: false,
            immediate_latched: false,
            last_error: None,
            resolved: None,
            video_info: None,
            encoders: Vec::new(),
            last_frame_at: None,
            last_disk_check: None,
            update: deps.update.map(UpdateService::spawn),
            available_update: None,
            queued_update: None,
            queued_check: false,
            check_in_flight: false,
            apply_in_flight: false,
            rerun_manual_check: false,
            apply_after_check: false,
            next_update_check,
            update_state_dir,
        }
    }

    /// Handle one command and return the effects the app shell must apply.
    pub fn handle(&mut self, cmd: Command) -> Vec<SideEffect> {
        self.handle_input(ControllerInput::Command(cmd))
    }

    /// Handle either a local command or an IPC config save request.
    pub fn handle_input(&mut self, input: ControllerInput) -> Vec<SideEffect> {
        match input {
            ControllerInput::Command(cmd) => self.handle_command(cmd),
            ControllerInput::SaveConfig { request_id, config } => {
                let (outcome, mut effects) = self.save_config_transaction(config);
                effects.push(SideEffect::ConfigSaveFinished {
                    request_id,
                    outcome,
                });
                effects
            }
        }
    }

    fn handle_command(&mut self, cmd: Command) -> Vec<SideEffect> {
        match cmd {
            Command::Start { origin } => self.start(origin),
            Command::Stop { origin } => self.stop(origin),
            Command::Osc(event) => self.osc(event),
            Command::ImmediateSignal { present } => self.immediate_signal(present),
            Command::Quit => self.quit(),
            Command::SaveConfig(config) => self.save_config(config),
            Command::ShowSettings => vec![SideEffect::ShowSettings],
            Command::OpenOutputFolder => vec![SideEffect::OpenFolder(self.output_dir())],
            Command::CheckUpdate => self.check_update(true),
            Command::ApplyUpdate => self.apply_update(),
            Command::Tick => self.tick(),
        }
    }

    /// Snapshot of the controller state for the tray and settings window.
    pub fn snapshot(&self) -> AppSnapshot {
        AppSnapshot {
            state: self.state.clone(),
            last_error: self.last_error.clone(),
            resolved: self.resolved.clone(),
            language: self.config.system.language,
            pending_update: self
                .available_update
                .as_ref()
                .map(|update| update.version.to_string()),
            audio_vrchat_system_audio: self.config.audio.vrchat_system_audio,
            audio_vrchat_enabled: self.config.audio.vrchat_enabled,
            audio_mic_enabled: self.config.audio.mic_enabled,
            immediate_mode: self.config.system.immediate_mode,
            immediate_signal: self.immediate_signal,
        }
    }

    /// Provisional snapshot to publish before a slow start or stop runs.
    ///
    /// The controller worker sends this so the tray and settings window show
    /// `Starting`/`Stopping` while encoder preroll or finalization blocks.
    /// Mode changes also carry the post-command `immediate_mode` when the
    /// recorder state itself does not transition. Invalid commands return
    /// `None` so an active recording is never replaced by a provisional state
    /// that does not match reality.
    pub fn provisional_snapshot(&self, command: &Command) -> Option<AppSnapshot> {
        let immediate_mode_after = match command {
            Command::Osc(OscEvent::ImmediateMode(enabled)) => Some(*enabled),
            Command::SaveConfig(config)
                if config.system.immediate_mode != self.config.system.immediate_mode =>
            {
                Some(config.system.immediate_mode)
            }
            _ => None,
        };

        let state = match command {
            Command::Start { origin } if self.start_allowed(*origin) && self.idle_or_error() => {
                State::Starting(StartStep::CheckVideo)
            }
            Command::ImmediateSignal { present: true }
                if self.predicts_immediate_start(self.immediate_mode_enabled(), true) =>
            {
                State::Starting(StartStep::CheckVideo)
            }
            Command::Osc(OscEvent::ImmediateMode(true))
                if self.predicts_immediate_start(true, self.immediate_signal) =>
            {
                State::Starting(StartStep::CheckVideo)
            }
            Command::SaveConfig(config)
                if config.system.immediate_mode
                    && config.validate().is_ok()
                    && self.predicts_immediate_start(true, self.immediate_signal) =>
            {
                State::Starting(StartStep::CheckVideo)
            }
            Command::Osc(OscEvent::Record(true))
                if !self.immediate_mode_enabled() && self.idle_or_error() =>
            {
                State::Starting(StartStep::CheckVideo)
            }
            Command::Stop { origin } if self.state.is_recording() && self.stop_allowed(*origin) => {
                State::Stopping(stop_reason(*origin))
            }
            Command::Osc(OscEvent::Record(false))
                if self.state.is_recording() && !self.immediate_mode_enabled() =>
            {
                State::Stopping(StopReason::Osc)
            }
            Command::Osc(OscEvent::ImmediateMode(_)) => self.state.clone(),
            Command::SaveConfig(config)
                if config.system.immediate_mode != self.config.system.immediate_mode
                    && config.validate().is_ok() =>
            {
                self.state.clone()
            }
            _ => return None,
        };

        let mut snapshot = self.snapshot();
        snapshot.state = state;
        if let Some(immediate_mode) = immediate_mode_after {
            snapshot.immediate_mode = immediate_mode;
        }
        Some(snapshot)
    }

    /// Apply one OSC parameter change.
    ///
    /// Record edges behave like tray/UI start and stop commands. Audio toggles
    /// and the audio source switch only change the configuration used by the
    /// next recording; the active plan is never mutated.
    fn osc(&mut self, event: OscEvent) -> Vec<SideEffect> {
        match event {
            OscEvent::Record(true) => {
                if matches!(&self.state, State::Idle | State::Error(_)) {
                    self.start(StartOrigin::Osc)
                } else {
                    Vec::new()
                }
            }
            OscEvent::Record(false) => {
                if self.state.is_recording() {
                    self.stop(StopOrigin::Osc)
                } else {
                    Vec::new()
                }
            }
            OscEvent::Mic(enabled) => {
                log::info!("OSC microphone toggle: enabled={enabled}");
                self.config.audio.mic_enabled = enabled;
                vec![SideEffect::SnapshotChanged]
            }
            OscEvent::VrchatAudio(enabled) => {
                log::info!("OSC VRChat audio toggle: enabled={enabled}");
                self.config.audio.vrchat_enabled = enabled;
                vec![SideEffect::SnapshotChanged]
            }
            OscEvent::VrchatAudioSource(system_wide) => {
                log::info!("OSC VRChat audio source: system_wide={system_wide}");
                let mut config = self.config.clone();
                config.audio.vrchat_system_audio = system_wide;
                self.save_config(config)
            }
            OscEvent::ImmediateMode(enabled) => {
                log::info!("OSC immediate mode: enabled={enabled}");
                let mut config = self.config.clone();
                config.system.immediate_mode = enabled;
                self.save_config(config)
            }
        }
    }

    /// Whether the recorder is idle or showing a recoverable error.
    fn idle_or_error(&self) -> bool {
        matches!(&self.state, State::Idle | State::Error(_))
    }

    /// Whether enabling immediate mode now would attempt a start.
    ///
    /// A mode that is currently off re-arms the latch before starting; a mode
    /// that is already on keeps it. This mirrors the start gate so a
    /// provisional snapshot never promises a start that stays latched.
    fn predicts_immediate_start(&self, mode_after: bool, signal_present: bool) -> bool {
        if !mode_after || !signal_present {
            return false;
        }
        let latched = self.immediate_mode_enabled() && self.immediate_latched;
        !latched && self.idle_or_error()
    }

    /// Whether immediate Spout recording is enabled.
    fn immediate_mode_enabled(&self) -> bool {
        self.config.system.immediate_mode
    }

    /// Whether a start command from `origin` may run in the current mode.
    fn start_allowed(&self, origin: StartOrigin) -> bool {
        !self.immediate_mode_enabled() || origin == StartOrigin::Immediate
    }

    /// Whether a stop command from `origin` may run in the current mode.
    ///
    /// Manual stops are ignored while immediate mode owns the recorder;
    /// automatic stops and application shutdown must always work.
    fn stop_allowed(&self, origin: StopOrigin) -> bool {
        !self.immediate_mode_enabled()
            || !matches!(origin, StopOrigin::Tray | StopOrigin::Ui | StopOrigin::Osc)
    }

    /// Apply the current Spout signal to the immediate-mode state machine.
    fn immediate_signal(&mut self, present: bool) -> Vec<SideEffect> {
        self.immediate_signal = present;
        if !present {
            log::info!("immediate signal: absent");
            self.immediate_latched = false;
            return vec![SideEffect::SnapshotChanged];
        }

        log::info!("immediate signal: present");
        let mut effects = vec![SideEffect::SnapshotChanged];
        effects.extend(self.try_immediate_start());
        effects
    }

    /// Start recording for a present immediate signal when allowed.
    ///
    /// The latch is set before the start so a failed start waits for the
    /// signal to disappear or immediate mode to be re-enabled.
    fn try_immediate_start(&mut self) -> Vec<SideEffect> {
        if !self.immediate_mode_enabled()
            || self.immediate_latched
            || !self.immediate_signal
            || !matches!(&self.state, State::Idle | State::Error(_))
        {
            return Vec::new();
        }

        self.immediate_latched = true;
        self.start(StartOrigin::Immediate)
    }

    /// Latch an immediate-mode failure while the Spout signal stays present.
    ///
    /// The watcher only publishes transitions, so a persistent fault must not
    /// be retried until the signal disappears or the mode is re-enabled.
    fn latch_immediate_failure(&mut self) {
        if self.immediate_mode_enabled() && self.immediate_signal {
            self.immediate_latched = true;
        }
    }

    fn start(&mut self, origin: StartOrigin) -> Vec<SideEffect> {
        log::info!("start: requested");
        if !self.start_allowed(origin) {
            log::info!("start: ignored because immediate mode is on");
            return Vec::new();
        }
        if !matches!(&self.state, State::Idle | State::Error(_)) {
            log::info!("start: rejected because the recorder is busy");
            return vec![SideEffect::Notify(Notification::Other(
                self.localized("notify.already_recording"),
            ))];
        }

        match self.preflight_and_start() {
            Ok(session) => {
                self.last_error = None;
                self.resolved = Some(session.resolved.clone());
                self.state = State::Recording(session.clone());
                let now = self.clock.now();
                self.last_frame_at = Some(now);
                self.last_disk_check = Some(now);

                log::info!(
                    "recording started: path={} encoder={} size={}x{} fps={} bitrate_kbps={}",
                    session.path.display(),
                    session.resolved.encoder,
                    session.plan.output_width,
                    session.plan.output_height,
                    session.plan.fps.as_u32(),
                    session.plan.bitrate_kbps,
                );

                vec![SideEffect::OscRecord(true), SideEffect::SnapshotChanged]
            }
            Err(err) => self.fail_start(err),
        }
    }

    /// Run the preflight checks in order and start the engine.
    fn preflight_and_start(&mut self) -> Result<RecordingSession, StartError> {
        self.state = State::Starting(StartStep::CheckVideo);
        log::info!("start: probing the video input");
        let info = self.video.probe()?;
        log::info!(
            "start: video input is {}x{} {} (zero_copy={})",
            info.width,
            info.height,
            info.format,
            info.zero_copy,
        );

        self.state = State::Starting(StartStep::CheckAudio);
        let vrchat_cfg = self.vrchat_config();
        let mic_cfg = self.mic_config();
        if vrchat_cfg.enabled {
            log::info!("start: probing VRChat audio source `{}`", vrchat_cfg.source);
            let probe = self.vrchat_audio.probe(&vrchat_cfg)?;
            if !probe.available {
                return Err(StartError::AudioUnavailable(probe.description));
            }
            log::info!("start: VRChat audio is {}", probe.description);
        } else {
            log::info!("start: VRChat audio is disabled");
        }
        if mic_cfg.enabled {
            log::info!("start: probing microphone source `{}`", mic_cfg.source);
            let probe = self.mic_audio.probe(&mic_cfg)?;
            if !probe.available {
                return Err(StartError::AudioUnavailable(probe.description));
            }
            log::info!("start: microphone is {}", probe.description);
        } else {
            log::info!("start: microphone is disabled");
        }

        self.state = State::Starting(StartStep::CheckDisk);
        let output_dir = self.output_dir();
        log::info!("start: checking output directory {}", output_dir.display());
        std::fs::create_dir_all(&output_dir).map_err(|err| {
            StartError::OutputDirUnavailable(format!("{}: {err}", output_dir.display()))
        })?;
        let available = self
            .disk
            .available(&output_dir)
            .map_err(|err| StartError::Other(self.disk_check_failed(&err)))?;
        let required_gb = self.config.system.disk_threshold_gb.saturating_add(1);
        let required = u64::from(required_gb) * GIB;
        if available < required {
            return Err(StartError::DiskSpaceLow {
                available_gb: available as f64 / GIB as f64,
                required_gb,
            });
        }
        log::info!(
            "start: {:.1} GiB free, {required_gb} GiB required",
            available as f64 / GIB as f64,
        );

        self.state = State::Starting(StartStep::ProbeEncoder);
        log::info!(
            "start: resolving encoders (configured={:?})",
            self.config.output.encoder
        );
        let encoders = resolve_encoders(&self.config.output, &info, host_platform());
        if encoders.is_empty() {
            return Err(if self.config.output.encoder.is_auto() {
                StartError::Other("no usable encoder was found".into())
            } else {
                StartError::EncoderUnavailable(
                    self.config
                        .output
                        .encoder
                        .factory()
                        .unwrap_or("configured encoder")
                        .into(),
                )
            });
        }
        log::info!(
            "start: encoder candidates: {}",
            encoders
                .iter()
                .map(|encoder| encoder.spec.factory)
                .collect::<Vec<_>>()
                .join(", "),
        );

        // All preflight checks succeeded. Stamp the recording start now that
        // the plan can no longer be discarded by a failed probe.
        let plan = RecordingPlan::from_config(&self.config, chrono::Local::now(), &output_dir)
            .with_source_size(info.width, info.height);

        self.state = State::Starting(StartStep::BuildPipeline);
        log::info!(
            "start: building the pipeline at {}x{} for {} fps",
            plan.output_width,
            plan.output_height,
            plan.fps.as_u32(),
        );
        let video = self.video.build_src(&info)?;
        let vrchat_spec = if vrchat_cfg.enabled {
            Some(self.vrchat_audio.build_src(&vrchat_cfg)?)
        } else {
            None
        };
        let mic_spec = if mic_cfg.enabled {
            Some(self.mic_audio.build_src(&mic_cfg)?)
        } else {
            None
        };
        let audio = build_audio_tracks(vrchat_spec, mic_spec, self.config.audio.track_layout)?;

        self.state = State::Starting(StartStep::OpenFile);
        self.video_info = Some(info);
        self.encoders = encoders.clone();
        let request = StartRequest {
            plan,
            video,
            audio,
            encoders,
            platform: host_platform(),
        };
        log::info!("start: opening the output file");
        self.engine.start(request)
    }

    fn fail_start(&mut self, err: StartError) -> Vec<SideEffect> {
        self.latch_immediate_failure();
        // A raced or partially failed start can leave the engine active while
        // the controller never entered Recording. Finalize that file before
        // publishing the start error.
        if self.engine.is_recording() {
            log::warn!("start failed while the engine was active; stopping it");
            match self.engine.stop(StopReason::PipelineError) {
                Ok(result) => log::info!(
                    "start cleanup finalized: path={} bytes={}",
                    result.path.display(),
                    result.bytes,
                ),
                Err(stop_err) => log::warn!("start cleanup finalization failed: {stop_err}"),
            }
        }

        let detail = err.detail();
        log::warn!("recording start failed: {detail}");
        let error = ErrorState {
            kind: ErrorKind::Start,
            message_key: err.message_key().to_string(),
            detail: detail.clone(),
        };
        self.last_error = Some(error.clone());
        self.state = State::Error(error);
        self.resolved = None;
        self.video_info = None;
        self.encoders.clear();
        self.last_frame_at = None;
        self.last_disk_check = None;

        vec![
            SideEffect::Notify(Notification::StartFailed(detail)),
            SideEffect::OscRecord(false),
            SideEffect::SnapshotChanged,
        ]
    }

    fn stop(&mut self, origin: StopOrigin) -> Vec<SideEffect> {
        if !self.stop_allowed(origin) {
            log::info!("stop: ignored because immediate mode is on");
            return Vec::new();
        }

        self.last_frame_at = None;
        self.last_disk_check = None;
        self.video_info = None;
        self.encoders.clear();

        if !self.state.is_recording() && !self.engine.is_recording() {
            if matches!(&self.state, State::Starting(_)) {
                log::info!("stop: rejected because start is still running");
                return vec![SideEffect::Notify(Notification::Other(
                    self.localized("notify.busy"),
                ))];
            }
            return Vec::new();
        }

        // An automatic stop keeps immediate mode latched while the signal is
        // still present, so a persistent fault cannot restart in a loop.
        if matches!(origin, StopOrigin::Auto(_)) {
            self.latch_immediate_failure();
        }

        let reason = stop_reason(origin);
        log::info!("stop: requested (reason={reason:?})");
        self.state = State::Stopping(reason);

        match self.engine.stop(reason) {
            Ok(result) => {
                self.state = State::Idle;
                log::info!(
                    "recording stopped: path={} bytes={} reason={reason:?}",
                    result.path.display(),
                    result.bytes,
                );

                let mut effects = vec![SideEffect::OscRecord(false), SideEffect::SnapshotChanged];

                if origin != StopOrigin::AppExit {
                    if let Some(info) = self.queued_update.take() {
                        log::info!("applying the update queued during recording");
                        effects.extend(self.start_apply(info));
                    } else if self.queued_check {
                        self.queued_check = false;
                        self.apply_after_check = true;
                        log::info!("checking for the update queued during recording");
                        effects.extend(self.check_update(true));
                    }
                }

                effects
            }
            Err(err) => self.fail_finalize(err),
        }
    }

    fn fail_finalize(&mut self, err: FinalizeError) -> Vec<SideEffect> {
        self.fail_finalize_with_path(err, None)
    }

    /// Report a finalization failure, naming the file when it is known.
    ///
    /// A failed split keeps the old session path available; including it in
    /// the diagnostic lets the user find the file that may need repair.
    fn fail_finalize_with_path(
        &mut self,
        err: FinalizeError,
        path: Option<&Path>,
    ) -> Vec<SideEffect> {
        self.latch_immediate_failure();
        let detail = match path {
            Some(path) => format!("{err} (recording file: {})", path.display()),
            None => err.to_string(),
        };
        log::error!("recording finalization failed: {detail}");
        let error = ErrorState {
            kind: ErrorKind::Finalize,
            message_key: err.message_key().to_string(),
            detail: detail.clone(),
        };
        self.last_error = Some(error.clone());
        self.state = State::Error(error);

        vec![
            SideEffect::Notify(Notification::FinalizeFailed(detail)),
            SideEffect::OscRecord(false),
            SideEffect::SnapshotChanged,
        ]
    }

    fn quit(&mut self) -> Vec<SideEffect> {
        log::info!("quit: requested");
        let mut effects = if self.state.is_recording() || self.engine.is_recording() {
            self.stop(StopOrigin::AppExit)
        } else if matches!(&self.state, State::Starting(_) | State::Stopping(_)) {
            vec![SideEffect::Notify(Notification::Other(
                self.localized("notify.busy"),
            ))]
        } else {
            Vec::new()
        };
        effects.push(SideEffect::Quit);
        effects
    }

    fn tick(&mut self) -> Vec<SideEffect> {
        let mut effects = self.poll_update();
        effects.extend(self.maybe_auto_check());

        if !self.state.is_recording() {
            return effects;
        }

        for event in self.engine.poll_events() {
            match event {
                EngineEvent::Warning(detail) => {
                    log::warn!("recording engine warning: {detail}");
                }
                EngineEvent::Error(detail) => {
                    log::error!("recording engine error: {detail}");
                    effects.push(SideEffect::Notify(Notification::Other(detail)));
                    effects.extend(self.stop(StopOrigin::Auto(StopReason::PipelineError)));
                    return effects;
                }
                EngineEvent::ResolutionChanged { width, height } => {
                    log::info!("recording engine reported a resolution change to {width}x{height}");
                    effects.extend(self.split_resolution(width, height));
                    return effects;
                }
                EngineEvent::Eos => {
                    log::info!("recording engine reported end of stream");
                }
                EngineEvent::StateChanged(state) => {
                    log::info!("recording engine state changed to {state:?}");
                }
            }
        }

        let now = self.clock.now();

        if let Some(frame) = self.video.last_new_frame() {
            if self.last_frame_at.is_none_or(|last| frame > last) {
                self.last_frame_at = Some(frame);
            }
        }

        let since_last_frame = self
            .last_frame_at
            .and_then(|last| now.checked_duration_since(last))
            .unwrap_or_default();
        if since_last_frame >= INPUT_LOSS_TIMEOUT {
            effects.extend(self.auto_stop(StopReason::InputLost, Notification::InputLost));
            return effects;
        }

        let since_disk_check = self
            .last_disk_check
            .and_then(|last| now.checked_duration_since(last))
            .unwrap_or(DISK_CHECK_INTERVAL);
        if since_disk_check >= DISK_CHECK_INTERVAL {
            effects.extend(self.check_disk(now));
        }

        effects
    }

    /// Continue recording into a new file after the source resolution changed.
    fn split_resolution(&mut self, width: u32, height: u32) -> Vec<SideEffect> {
        log::info!("split: preparing a new file for {width}x{height}");
        let State::Recording(session) = &self.state else {
            return Vec::new();
        };
        let plan = session.plan.clone();
        let old_path = session.path.clone();
        let Some(stored_info) = self.video_info.clone() else {
            return self.split_preparation_failed(StartError::Other(
                "the video input info is unavailable".into(),
            ));
        };
        let encoders = self.encoders.clone();
        let audio_plan = plan.audio.clone();
        let output_dir = plan.output_dir.clone();
        let required_gb = self.config.system.disk_threshold_gb.saturating_add(1);
        let required_bytes = u64::from(required_gb) * GIB;
        let disk = self.disk.as_ref();
        let language = self.config.system.language;
        let os_locale = sys_locale::get_locale();
        let video_input = self.video.as_ref();
        let vrchat_input = self.vrchat_audio.as_ref();
        let mic_input = self.mic_audio.as_ref();
        let mut latest_info: Option<VideoInputInfo> = None;

        // `GstEngine::split_deferred` stops the old pipeline before calling
        // this closure, so the re-probe sees the source after finalization
        // instead of trusting a resolution event that may already be stale.
        let result = {
            let mut build = || -> Result<StartRequest, StartError> {
                // Match the normal start preflight before touching the source:
                // the old file is already finalized and a new one must not be
                // opened on a nearly full disk.
                std::fs::create_dir_all(&output_dir).map_err(|err| {
                    StartError::OutputDirUnavailable(format!("{}: {err}", output_dir.display()))
                })?;
                let available = disk.available(&output_dir).map_err(|err| {
                    StartError::Other(localized_tf_text(
                        language,
                        os_locale.as_deref(),
                        "notify.disk_check_failed",
                        &[("detail", &err.to_string())],
                    ))
                })?;
                if available < required_bytes {
                    return Err(StartError::DiskSpaceLow {
                        available_gb: available as f64 / GIB as f64,
                        required_gb,
                    });
                }

                let info = video_input.probe()?;
                let mut new_plan = plan.clone().with_source_size(info.width, info.height);
                let video = video_input.build_src(&info)?;

                let vrchat_cfg = audio_source_config(
                    audio_plan.vrchat_enabled,
                    audio_plan.vrchat_source.clone(),
                    audio_plan.vrchat_volume_db,
                    audio_plan.vrchat_system_audio,
                );
                let mic_cfg = audio_source_config(
                    audio_plan.mic_enabled,
                    audio_plan.mic_source.clone(),
                    audio_plan.mic_volume_db,
                    false,
                );
                let vrchat = if vrchat_cfg.enabled {
                    Some(vrchat_input.build_src(&vrchat_cfg)?)
                } else {
                    None
                };
                let mic = if mic_cfg.enabled {
                    Some(mic_input.build_src(&mic_cfg)?)
                } else {
                    None
                };
                let audio = build_audio_tracks(vrchat, mic, audio_plan.track_layout)?;

                // Stamp the start only after every fallible preparation step
                // succeeded, matching the normal start preflight.
                new_plan.started_at = chrono::Local::now();
                latest_info = Some(info);
                Ok(StartRequest {
                    plan: new_plan,
                    video,
                    audio,
                    encoders: encoders.clone(),
                    platform: host_platform(),
                })
            };
            self.engine.split_deferred(&mut build)
        };
        let latest_info = latest_info.unwrap_or(stored_info);

        match result {
            Ok(session) => {
                log::info!(
                    "split: recording continues at {} (split_index={})",
                    session.path.display(),
                    session.split_index,
                );
                self.last_error = None;
                self.resolved = Some(session.resolved.clone());
                self.state = State::Recording(session);
                self.video_info = Some(latest_info);
                self.encoders = encoders;
                let now = self.clock.now();
                self.last_frame_at = Some(now);
                self.last_disk_check = Some(now);
                vec![SideEffect::SnapshotChanged]
            }
            Err(SplitError::Finalize(err)) => {
                log::error!(
                    "split: finalizing the previous file {} failed",
                    old_path.display()
                );
                self.fail_finalize_with_path(err, Some(&old_path))
            }
            Err(SplitError::Start(err)) if self.engine.is_recording() => {
                self.split_preparation_failed(err)
            }
            Err(SplitError::Start(err)) => self.fail_start(err),
        }
    }

    /// Discard the old recording after a failed split preparation, then report
    /// the start error through the normal path.
    fn split_preparation_failed(&mut self, err: StartError) -> Vec<SideEffect> {
        log::warn!("split preparation failed: {}", err.detail());
        let _ = self.stop(StopOrigin::Auto(StopReason::ResolutionSplit));
        self.fail_start(err)
    }

    /// Stop an active recording automatically and notify the user.
    fn auto_stop(&mut self, reason: StopReason, notification: Notification) -> Vec<SideEffect> {
        log::info!("auto-stop: reason={reason:?}");
        let mut effects = vec![SideEffect::Notify(notification)];
        effects.extend(self.stop(StopOrigin::Auto(reason)));
        effects
    }

    /// Probe free space in the active session's output directory.
    fn check_disk(&mut self, now: Instant) -> Vec<SideEffect> {
        self.last_disk_check = Some(now);

        let State::Recording(session) = &self.state else {
            return Vec::new();
        };
        let output_dir = session.plan.output_dir.clone();

        match self.disk.available(&output_dir) {
            Ok(available) => {
                let threshold = u64::from(self.config.system.disk_threshold_gb) * GIB;
                if available < threshold {
                    let available_gb = available as f64 / GIB as f64;
                    log::warn!("disk check: {available_gb:.1} GiB is below the threshold");
                    self.auto_stop(StopReason::DiskLow, Notification::DiskLow { available_gb })
                } else {
                    Vec::new()
                }
            }
            Err(err) => {
                log::warn!("disk check failed: {err}");
                vec![SideEffect::Notify(Notification::Other(
                    self.disk_check_failed(&err),
                ))]
            }
        }
    }

    fn save_config(&mut self, config: Config) -> Vec<SideEffect> {
        let (outcome, effects) = self.save_config_transaction(config);
        match outcome {
            SaveConfigOutcome::Saved(_) => effects,
            SaveConfigOutcome::Rejected(errors) => {
                let detail = errors
                    .iter()
                    .map(|error| format!("{}: {}", error.field, error.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                vec![SideEffect::Notify(Notification::Other(format!(
                    "{}: {detail}",
                    self.localized("notify.invalid_config")
                )))]
            }
            SaveConfigOutcome::WriteFailed(message) => {
                vec![SideEffect::Notify(Notification::Other(format!(
                    "{}: {message}",
                    self.localized("notify.save_failed")
                )))]
            }
        }
    }

    /// Validate, atomically persist, and apply a config while returning an
    /// explicit outcome shared by legacy commands and IPC saves.
    fn save_config_transaction(&mut self, config: Config) -> (SaveConfigOutcome, Vec<SideEffect>) {
        if let Err(errors) = config.validate() {
            let detail = errors
                .iter()
                .map(|error| format!("{}: {}", error.field, error.message))
                .collect::<Vec<_>>()
                .join("; ");
            log::warn!("config rejected: {detail}");
            return (SaveConfigOutcome::Rejected(errors), Vec::new());
        }

        let path = self.paths.config_dir().join("config.toml");
        if let Err(err) = config.save_atomic(&path) {
            log::warn!("config save failed: {err}");
            return (SaveConfigOutcome::WriteFailed(err.to_string()), Vec::new());
        }

        log::info!("config saved: {}", path.display());
        let immediate_mode_before = self.config.system.immediate_mode;
        let auto_update_changed = self.config.system.auto_update != config.system.auto_update;
        self.config = config;
        let saved = self.config.clone();
        if auto_update_changed {
            self.reconfigure_update_schedule();
        }
        if !immediate_mode_before && self.immediate_mode_enabled() {
            log::info!("immediate mode enabled: start latch re-armed");
            self.immediate_latched = false;
        }

        let mut effects = vec![SideEffect::ConfigSaved];
        let start_effects = self.try_immediate_start();
        let start_changed_snapshot = start_effects.contains(&SideEffect::SnapshotChanged);
        effects.extend(start_effects);
        if !start_changed_snapshot {
            effects.push(SideEffect::SnapshotChanged);
        }
        (SaveConfigOutcome::Saved(saved), effects)
    }

    /// Start an update check on the updater worker.
    ///
    /// Automatic checks stay quiet on errors and when the application is
    /// already current; manual checks report both. Results arrive through
    /// [`Controller::poll_update`] on the next tick, so this call never blocks
    /// the controller worker on the network.
    fn check_update(&mut self, manual: bool) -> Vec<SideEffect> {
        let Some(service) = self.update.as_ref() else {
            return if manual {
                vec![SideEffect::Notify(Notification::Other(
                    self.localized("notify.update_unavailable"),
                ))]
            } else {
                Vec::new()
            };
        };

        if self.check_in_flight {
            if manual {
                // Do not lose a user request that raced an automatic check.
                self.rerun_manual_check = true;
            }
            log::info!("update check requested while one is already running");
            return Vec::new();
        }

        if !service.check(manual) {
            log::warn!("the updater worker is no longer available");
            return if manual {
                vec![SideEffect::Notify(Notification::Other(
                    self.localized("notify.update_unavailable"),
                ))]
            } else {
                Vec::new()
            };
        }

        self.check_in_flight = true;
        if manual {
            self.rerun_manual_check = false;
            log::info!("manual update check started");
        } else {
            log::info!("automatic update check started");
        }
        Vec::new()
    }

    /// Poll completed updater jobs and turn them into shell effects.
    fn poll_update(&mut self) -> Vec<SideEffect> {
        let Some(service) = self.update.as_ref() else {
            return Vec::new();
        };

        let mut outcomes = Vec::new();
        while let Some(outcome) = service.try_next() {
            outcomes.push(outcome);
        }

        let mut effects = Vec::new();
        for outcome in outcomes {
            match outcome {
                UpdateOutcome::Check { manual, result } => {
                    effects.extend(self.finish_check(manual, result));
                }
                UpdateOutcome::Apply { info, result } => {
                    effects.extend(self.finish_apply(info, result));
                }
            }
        }
        effects
    }

    /// Handle one completed manifest check.
    fn finish_check(
        &mut self,
        manual: bool,
        result: Result<Option<UpdateInfo>, vrc_updater::UpdateError>,
    ) -> Vec<SideEffect> {
        self.check_in_flight = false;
        self.record_update_check();
        // A queued apply request turns even an automatic check into a
        // user-visible result when no update exists.
        let report = manual || self.apply_after_check;

        let mut effects = Vec::new();
        match result {
            Ok(Some(info)) => {
                let version = info.version.to_string();
                log::info!("update available: {version}");
                self.available_update = Some(info.clone());
                effects.push(SideEffect::Notify(Notification::Other(
                    self.localized_tf("notify.update_available", &[("version", &version)]),
                )));
                effects.push(SideEffect::SnapshotChanged);

                if self.apply_after_check {
                    self.apply_after_check = false;
                    if matches!(&self.state, State::Idle | State::Error(_)) {
                        effects.extend(self.start_apply(info));
                    } else {
                        log::info!("update still queued because the recorder became busy");
                        self.queued_update = Some(info);
                    }
                }
            }
            Ok(None) => {
                log::info!("update check: the application is current");
                self.available_update = None;
                self.queued_update = None;
                self.apply_after_check = false;
                if report {
                    effects.push(SideEffect::Notify(Notification::Other(
                        self.localized("notify.update_up_to_date"),
                    )));
                    effects.push(SideEffect::SnapshotChanged);
                }
            }
            Err(err) => {
                log::warn!("update check failed: {err}");
                self.available_update = None;
                self.queued_update = None;
                self.apply_after_check = false;
                if report {
                    effects.push(SideEffect::Notify(Notification::Other(self.localized_tf(
                        "notify.update_check_failed",
                        &[("detail", &err.to_string())],
                    ))));
                    effects.push(SideEffect::SnapshotChanged);
                }
            }
        }

        if self.rerun_manual_check {
            self.rerun_manual_check = false;
            effects.extend(self.check_update(true));
        }
        effects
    }

    /// Handle one completed download/apply job, then quit so the new version
    /// can run.
    fn finish_apply(
        &mut self,
        info: UpdateInfo,
        result: Result<(), vrc_updater::UpdateError>,
    ) -> Vec<SideEffect> {
        self.apply_in_flight = false;
        let version = info.version.to_string();

        match result {
            Ok(()) => {
                self.available_update = None;
                self.queued_update = None;
                vec![
                    SideEffect::Notify(Notification::Other(
                        self.localized_tf("notify.update_applying", &[("version", &version)]),
                    )),
                    SideEffect::SnapshotChanged,
                    SideEffect::Quit,
                ]
            }
            Err(err) => {
                log::warn!("update apply failed: {err}");
                vec![
                    SideEffect::Notify(Notification::Other(
                        self.localized_tf("notify.update_failed", &[("detail", &err.to_string())]),
                    )),
                    SideEffect::SnapshotChanged,
                ]
            }
        }
    }

    /// Handle an explicit apply request without ever interrupting a recording.
    fn apply_update(&mut self) -> Vec<SideEffect> {
        if self.update.is_none() {
            return vec![SideEffect::Notify(Notification::Other(
                self.localized("notify.update_unavailable"),
            ))];
        }

        if matches!(&self.state, State::Starting(_) | State::Stopping(_)) {
            return vec![SideEffect::Notify(Notification::Other(
                self.localized("notify.update_busy"),
            ))];
        }

        if self.apply_in_flight {
            return vec![SideEffect::Notify(Notification::Other(
                self.localized("notify.update_busy"),
            ))];
        }

        if self.state.is_recording() {
            if self.available_update.is_none() {
                // Resolve the update only after the recording stops so the
                // controller never blocks an active pipeline on the network.
                self.queued_check = true;
                log::info!("update requested; checking after the recording stops");
            } else {
                self.queued_update = self.available_update.clone();
            }
            log::info!("update queued until the recording stops");
            return vec![
                SideEffect::Notify(Notification::Other(self.localized("notify.update_queued"))),
                SideEffect::SnapshotChanged,
            ];
        }

        if self.check_in_flight {
            // The updater worker serializes jobs; asking to apply while the
            // manifest is still being checked would either apply stale data or
            // silently queue behind it, so report busy instead.
            return vec![SideEffect::Notify(Notification::Other(
                self.localized("notify.update_busy"),
            ))];
        }

        let Some(info) = self.available_update.clone() else {
            return vec![
                SideEffect::Notify(Notification::Other(
                    self.localized("notify.update_up_to_date"),
                )),
                SideEffect::SnapshotChanged,
            ];
        };
        self.start_apply(info)
    }

    /// Submit a download/apply job to the updater worker.
    fn start_apply(&mut self, info: UpdateInfo) -> Vec<SideEffect> {
        let Some(service) = self.update.as_ref() else {
            return vec![SideEffect::Notify(Notification::Other(
                self.localized("notify.update_unavailable"),
            ))];
        };

        let version = info.version.to_string();
        if !service.apply(info) {
            log::warn!("the updater worker is no longer available");
            return vec![SideEffect::Notify(Notification::Other(
                self.localized("notify.update_unavailable"),
            ))];
        }

        self.apply_in_flight = true;
        self.queued_update = None;
        log::info!("downloading and applying update {version}");
        Vec::new()
    }

    /// Run the automatic 10-second/24-hour schedule from [`Command::Tick`].
    fn maybe_auto_check(&mut self) -> Vec<SideEffect> {
        if self.update.is_none() || !self.config.system.auto_update {
            return Vec::new();
        }
        if matches!(
            &self.state,
            State::Starting(_) | State::Recording(_) | State::Stopping(_)
        ) {
            // The check is synchronous; never block an active recording on the
            // network. It runs on the next tick after the recorder settles.
            return Vec::new();
        }
        let now = self.clock.now();
        if !self.next_update_check.is_some_and(|next| now >= next) {
            return Vec::new();
        }

        self.next_update_check = Some(now + UPDATE_CHECK_INTERVAL);
        self.check_update(false)
    }

    fn record_update_check(&mut self) {
        if let Err(err) = update::record_update_check(&self.update_state_dir) {
            log::warn!("failed to persist the update check time: {err}");
        }
        if self.config.system.auto_update && self.update.is_some() {
            self.next_update_check = Some(self.clock.now() + UPDATE_CHECK_INTERVAL);
        }
    }

    fn reconfigure_update_schedule(&mut self) {
        if self.config.system.auto_update && self.update.is_some() {
            let now = self.clock.now();
            let last = update::last_update_check(&self.update_state_dir);
            self.next_update_check =
                next_check_delay(last, std::time::SystemTime::now()).map(|delay| now + delay);
        } else {
            self.next_update_check = None;
        }
    }

    fn output_dir(&self) -> PathBuf {
        if self.config.output.dir.is_empty() {
            self.paths.default_videos_dir()
        } else {
            PathBuf::from(&self.config.output.dir)
        }
    }

    fn vrchat_config(&self) -> AudioSourceConfig {
        audio_source_config(
            self.config.audio.vrchat_enabled,
            self.config.audio.vrchat_source.clone(),
            self.config.audio.vrchat_volume_db,
            self.config.audio.vrchat_system_audio,
        )
    }

    fn mic_config(&self) -> AudioSourceConfig {
        audio_source_config(
            self.config.audio.mic_enabled,
            self.config.audio.mic_source.clone(),
            self.config.audio.mic_volume_db,
            false,
        )
    }

    fn localized(&self, key: &str) -> String {
        let os_locale = sys_locale::get_locale();
        localized_text(self.config.system.language, os_locale.as_deref(), key)
    }

    fn localized_tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let os_locale = sys_locale::get_locale();
        localized_tf_text(self.config.system.language, os_locale.as_deref(), key, args)
    }

    /// Localized diagnostic for a failed free-space probe.
    fn disk_check_failed(&self, err: &PlatformError) -> String {
        self.localized_tf("notify.disk_check_failed", &[("detail", &err.to_string())])
    }
}

/// Audio capture settings for one source.
fn audio_source_config(
    enabled: bool,
    source: String,
    volume_db: f32,
    system_audio: bool,
) -> AudioSourceConfig {
    AudioSourceConfig {
        enabled,
        source,
        volume_db,
        system_audio,
    }
}

/// Translate `key` using the configured language, resolving `Auto` against
/// the OS locale.
fn localized_text(language: Language, os_locale: Option<&str>, key: &str) -> String {
    let language = Language::resolve(language, os_locale);
    I18n::new(language).t(key).to_string()
}

/// Translate `key`, filling `{name}` placeholders with `args`, and resolve
/// `Auto` against the OS locale.
fn localized_tf_text(
    language: Language,
    os_locale: Option<&str>,
    key: &str,
    args: &[(&str, &str)],
) -> String {
    let language = Language::resolve(language, os_locale);
    I18n::new(language).tf(key, args)
}

/// Reason recorded in the state while stopping.
fn stop_reason(origin: StopOrigin) -> StopReason {
    match origin {
        StopOrigin::Tray | StopOrigin::Ui => StopReason::User,
        StopOrigin::Osc => StopReason::Osc,
        StopOrigin::AppExit => StopReason::AppExit,
        StopOrigin::Auto(reason) => reason,
    }
}

/// Platform the recording pipeline runs on.
fn host_platform() -> Platform {
    if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Linux
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_language_uses_the_os_locale() {
        assert_eq!(
            localized_text(Language::Auto, Some("ja_JP.UTF-8"), "tray.idle"),
            "待機中"
        );
    }

    #[test]
    fn auto_language_localizes_disk_check_failure() {
        assert!(
            localized_tf_text(
                Language::Auto,
                Some("ja_JP.UTF-8"),
                "notify.disk_check_failed",
                &[("detail", "x")],
            )
            .contains("空き容量を確認できませんでした")
        );
    }
}

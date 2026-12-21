// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings state, validation, and action plumbing for the settings window.
//!
//! The model is deliberately UI-toolkit free so it can be unit tested without
//! creating an egui context or a window.

use chrono::{DateTime, Local};
use crossbeam_channel::Sender;
use vrc_core::config::{Config, ConfigFieldError};
use vrc_core::state::{AppSnapshot, ResolvedPath, State};

use crate::state::{ConnectionState, GuiState, SaveStatus};

/// A settings field whose editability can depend on the recording state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    OutputDir,
    FilenameTemplate,
    Fps,
    ResolutionCap,
    ColorRange,
    Bitrate,
    Encoder,
    AudioEnabled,
    AudioSources,
    Volumes,
    TrackLayout,
    OscEnabled,
    OscPorts,
    OscParams,
    DiskThreshold,
    Autostart,
    AutoUpdate,
    ImmediateMode,
    Language,
}

impl Field {
    /// Every field, in the order it appears in the window.
    pub const ALL: &'static [Field] = &[
        Field::OutputDir,
        Field::FilenameTemplate,
        Field::Fps,
        Field::ResolutionCap,
        Field::ColorRange,
        Field::Bitrate,
        Field::Encoder,
        Field::AudioEnabled,
        Field::AudioSources,
        Field::Volumes,
        Field::TrackLayout,
        Field::OscEnabled,
        Field::OscPorts,
        Field::OscParams,
        Field::DiskThreshold,
        Field::Autostart,
        Field::AutoUpdate,
        Field::ImmediateMode,
        Field::Language,
    ];

    /// Whether editing this field requires rebuilding the running pipeline.
    fn is_pipeline_field(self) -> bool {
        matches!(
            self,
            Field::Fps
                | Field::ResolutionCap
                | Field::ColorRange
                | Field::Bitrate
                | Field::Encoder
                | Field::AudioSources
                | Field::Volumes
                | Field::TrackLayout
        )
    }
}

/// Commands the settings window sends to the application shell.
// The config payload is intentionally inline: actions are transient and the
// shell needs the full `Config`, not an extra allocation it must unwrap.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    Start,
    Stop,
    SaveConfig(Config),
    CheckUpdate,
    ApplyUpdate,
    OpenFolder,
    Reconnect,
    Close,
}

/// Editable state of the settings window.
///
/// `state_label` holds a locale key (not translated text) so the UI can follow
/// language changes without rebuilding the model.
#[derive(Debug, Clone)]
pub struct SettingsModel {
    pub draft: Config,
    pub errors: Vec<ConfigFieldError>,
    pub recording: bool,
    /// Pipeline-setting fields stay locked during Starting/Stopping too.
    pub pipeline_locked: bool,
    pub state_label: String,
    pub resolved_path: Option<ResolvedPath>,
    /// Whether the controller is in immediate Spout mode.
    pub immediate_mode: bool,
    /// Whether a stable Spout signal is currently present.
    pub immediate_signal: bool,
    /// Combined snapshot summary and recent diagnostics ring-buffer lines.
    pub diagnostics: String,
    pub update: Option<String>,
    /// Start time of the current recording, used for the elapsed-time header.
    pub started_at: Option<DateTime<Local>>,
    /// Connection state to the recording daemon.
    pub connection: ConnectionState,
    /// Status of the most recent save request.
    pub save_status: SaveStatus,
    /// Error from a failed save request, shown as a banner.
    pub save_error: Option<String>,
    /// Error from a non-save IPC operation.
    pub operation_error: Option<String>,
    /// Technical snapshot summary (error details, resolved elements, output).
    summary: String,
    /// Recent lines captured from the diagnostics ring buffer.
    log_text: String,
    last_saved: Config,
    config_revision: u64,
    config_epoch: u64,
    config_ready: bool,
    pending_save_config: Option<Config>,
}

impl SettingsModel {
    /// Create a model from the current configuration and recording flag.
    pub fn new(config: Config, recording: bool) -> SettingsModel {
        let errors = config.validate().err().unwrap_or_default();
        let immediate_mode = config.system.immediate_mode;
        let state_label = recording_state_label(immediate_mode, recording).to_string();
        SettingsModel {
            draft: config.clone(),
            errors,
            recording,
            pipeline_locked: recording,
            state_label,
            resolved_path: None,
            immediate_mode,
            immediate_signal: false,
            diagnostics: String::new(),
            update: None,
            started_at: None,
            connection: ConnectionState::Connected {
                daemon_pid: std::process::id(),
            },
            save_status: SaveStatus::Idle,
            save_error: None,
            operation_error: None,
            summary: String::new(),
            log_text: String::new(),
            last_saved: config,
            config_revision: 0,
            config_epoch: 0,
            config_ready: true,
            pending_save_config: None,
        }
    }

    /// Re-run configuration validation into [`Self::errors`].
    pub fn validate(&mut self) {
        self.errors = self.draft.validate().err().unwrap_or_default();
    }

    /// Whether the GUI is currently connected to the daemon.
    pub fn is_connected(&self) -> bool {
        matches!(self.connection, ConnectionState::Connected { .. })
    }

    /// Whether the current daemon connection has provided its config state.
    pub fn config_ready(&self) -> bool {
        self.config_ready && self.is_connected()
    }

    /// Whether a save request is waiting for its IPC response.
    pub fn save_pending(&self) -> bool {
        self.pending_save_config.is_some()
    }

    /// Whether the draft can be saved: connected, valid, and different from
    /// the last acknowledged save.
    pub fn can_save(&self) -> bool {
        self.is_connected() && self.errors.is_empty() && self.draft != self.last_saved
    }

    /// Send the draft to the GUI action path. The saved baseline only advances
    /// when the daemon acknowledgement arrives via [`SaveStatus::Succeeded`].
    pub fn save(&mut self, actions: &Sender<UiAction>) -> bool {
        self.validate();
        if !self.can_save() || self.pending_save_config.is_some() {
            return false;
        }

        let sent = self.draft.clone();
        if actions.send(UiAction::SaveConfig(sent.clone())).is_ok() {
            self.pending_save_config = Some(sent.clone());
            self.save_status = SaveStatus::Pending { config: sent };
            self.save_error = None;
            true
        } else {
            false
        }
    }

    /// Apply one local GUI state cache snapshot.
    pub fn apply_gui_state(&mut self, state: &GuiState) {
        self.connection = state.connection.clone();
        self.config_ready = state.config_received;
        self.operation_error = state.operation_error.clone();
        self.set_snapshot(&state.snapshot);
        self.set_diagnostics(state.diagnostics_text.clone());

        // A local save click may have been queued just as the connection was
        // lost. Resolve that local pending state instead of staying stuck.
        if !self.is_connected() && self.pending_save_config.is_some() {
            self.pending_save_config = None;
            let message = "connection to the recording daemon was lost".to_owned();
            self.save_status = SaveStatus::Failed {
                message: message.clone(),
            };
            self.save_error = Some(message);
        }

        let incoming = state.save_status.clone();
        if incoming != self.save_status {
            match &incoming {
                SaveStatus::Idle => {
                    self.pending_save_config = None;
                    self.save_error = None;
                    self.save_status = incoming;
                }
                SaveStatus::Pending { config } => {
                    self.pending_save_config = Some(config.clone());
                    self.save_error = None;
                    self.save_status = incoming;
                }
                SaveStatus::Succeeded { config, revision } => {
                    let matches = self
                        .pending_save_config
                        .as_ref()
                        .is_none_or(|sent| sent == config);
                    if matches {
                        self.last_saved = config.clone();
                        self.config_revision = *revision;
                        self.pending_save_config = None;
                        self.save_error = None;
                        self.errors.clear();
                        if self.draft != self.last_saved {
                            self.validate();
                        }
                        self.save_status = incoming;
                    } else {
                        let message =
                            "save acknowledgement did not match the pending settings".to_owned();
                        self.pending_save_config = None;
                        self.save_error = Some(message.clone());
                        self.save_status = SaveStatus::Failed { message };
                    }
                }
                SaveStatus::Rejected { errors } => {
                    self.errors = errors.clone();
                    self.pending_save_config = None;
                    self.save_error = None;
                    self.save_status = incoming;
                }
                SaveStatus::Failed { message } => {
                    self.save_error = Some(message.clone());
                    self.pending_save_config = None;
                    self.save_status = incoming;
                }
            }
        }

        if !matches!(state.save_status, SaveStatus::Pending { .. })
            && !matches!(self.save_status, SaveStatus::Pending { .. })
        {
            let epoch_reset = state.config_epoch != self.config_epoch;
            let initial_adopt = self.config_revision == 0
                && state.config_revision == 0
                && state.config != self.last_saved
                && self.draft == self.last_saved;
            if epoch_reset || state.config_revision > self.config_revision || initial_adopt {
                if self.draft == self.last_saved {
                    self.draft = state.config.clone();
                }
                self.last_saved = state.config.clone();
                self.config_revision = state.config_revision;
                self.config_epoch = state.config_epoch;
                self.validate();
            }
        }
    }

    /// Update the recording flag used for field gating and the matching
    /// recording/idle state label. Snapshots override the label with precise
    /// starting/stopping/error states.
    pub fn set_recording(&mut self, recording: bool) {
        self.recording = recording;
        self.pipeline_locked = recording;
        self.state_label = recording_state_label(self.immediate_mode, recording).to_string();
        if !recording {
            self.started_at = None;
        }
    }

    /// Whether the manual Start button is available.
    ///
    /// Immediate mode owns the recorder, so manual start is disabled while it
    /// is ON even when the recorder is idle or showing a start failure.
    pub fn can_start(&self) -> bool {
        self.is_connected()
            && !self.immediate_mode
            && matches!(
                self.state_label.as_str(),
                "settings.state.idle" | "settings.state.error"
            )
    }

    /// Whether the manual Stop button is available.
    ///
    /// Immediate mode owns the recorder, so manual stop is disabled while it
    /// is ON; turning the mode OFF leaves the current recording running.
    pub fn can_stop(&self) -> bool {
        self.is_connected() && !self.immediate_mode && self.recording
    }

    /// Replace the diagnostic log text taken from the shared ring buffer.
    ///
    /// Snapshot summaries and log text are combined; a snapshot refresh never
    /// clears the ring-buffer text.
    pub fn set_diagnostics(&mut self, log_text: String) {
        self.log_text = log_text;
        self.rebuild_diagnostics();
    }

    /// Apply the latest application snapshot.
    pub fn set_snapshot(&mut self, snapshot: &AppSnapshot) {
        self.recording = snapshot.state.is_recording();
        self.pipeline_locked = matches!(
            &snapshot.state,
            State::Starting(_) | State::Recording(_) | State::Stopping(_)
        );
        self.immediate_mode = snapshot.immediate_mode;
        self.immediate_signal = snapshot.immediate_signal;
        self.state_label = state_label(snapshot.immediate_mode, &snapshot.state).to_string();
        self.resolved_path = snapshot.resolved.clone();
        self.update = snapshot.pending_update.clone();
        self.started_at = match &snapshot.state {
            State::Recording(session) => Some(session.started_at),
            _ => None,
        };
        // OSC can toggle immediate mode while the settings window is open.
        // Sync the checkbox when the user has not edited it, even if other
        // fields are dirty, so a save cannot clobber the OSC change.
        if self.draft.system.immediate_mode == self.last_saved.system.immediate_mode {
            self.draft.system.immediate_mode = snapshot.immediate_mode;
            self.last_saved.system.immediate_mode = snapshot.immediate_mode;
        }
        // OSC can change the source while the settings window is open. Sync it
        // when the user has not edited the source combo itself, even if other
        // fields are dirty, so a save cannot clobber the OSC change.
        if self.draft.audio.vrchat_system_audio == self.last_saved.audio.vrchat_system_audio {
            self.draft.audio.vrchat_system_audio = snapshot.audio_vrchat_system_audio;
            self.last_saved.audio.vrchat_system_audio = snapshot.audio_vrchat_system_audio;
        }
        if self.draft.audio.vrchat_enabled == self.last_saved.audio.vrchat_enabled {
            self.draft.audio.vrchat_enabled = snapshot.audio_vrchat_enabled;
            self.last_saved.audio.vrchat_enabled = snapshot.audio_vrchat_enabled;
        }
        if self.draft.audio.mic_enabled == self.last_saved.audio.mic_enabled {
            self.draft.audio.mic_enabled = snapshot.audio_mic_enabled;
            self.last_saved.audio.mic_enabled = snapshot.audio_mic_enabled;
        }
        self.summary = build_diagnostics(snapshot);
        self.rebuild_diagnostics();
    }

    /// Whether `field` may be edited in the current recording state.
    pub fn is_pipeline_field_enabled(&self, field: Field) -> bool {
        self.config_ready() && (!self.pipeline_locked || !field.is_pipeline_field())
    }

    /// Whether the application-only VRChat source selector is editable.
    ///
    /// The field is unused when all system audio is captured, and it is locked
    /// while the audio pipeline is locked like the other source fields.
    pub fn vrchat_source_enabled(&self) -> bool {
        self.is_pipeline_field_enabled(Field::AudioSources) && !self.draft.audio.vrchat_system_audio
    }

    fn rebuild_diagnostics(&mut self) {
        self.diagnostics = match (self.summary.is_empty(), self.log_text.is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.summary.clone(),
            (true, false) => self.log_text.clone(),
            (false, false) => format!("{}\n\n{}", self.summary, self.log_text),
        };
    }
}

fn state_label(immediate_mode: bool, state: &State) -> &'static str {
    if immediate_mode {
        return match state {
            State::Recording(_) => "settings.state.immediate_recording",
            State::Error(_) => "settings.state.immediate_failed",
            State::Idle | State::Starting(_) | State::Stopping(_) => {
                "settings.state.immediate_waiting"
            }
        };
    }

    match state {
        State::Idle => "settings.state.idle",
        State::Starting(_) => "settings.state.starting",
        State::Recording(_) => "settings.state.recording",
        State::Stopping(_) => "settings.state.stopping",
        State::Error(_) => "settings.state.error",
    }
}

fn recording_state_label(immediate_mode: bool, recording: bool) -> &'static str {
    match (immediate_mode, recording) {
        (true, true) => "settings.state.immediate_recording",
        (true, false) => "settings.state.immediate_waiting",
        (false, true) => "settings.state.recording",
        (false, false) => "settings.state.idle",
    }
}

fn build_diagnostics(snapshot: &AppSnapshot) -> String {
    let mut lines = Vec::new();

    if let Some(error) = &snapshot.last_error {
        lines.push(format!("error={} ({})", error.message_key, error.detail));
    }
    if let Some(resolved) = &snapshot.resolved {
        lines.push(format!("video={}", resolved.video));
        lines.push(format!("convert={}", resolved.convert));
        lines.push(format!("encoder={}", resolved.encoder));
        lines.push(format!("zero_copy={}", resolved.zero_copy));
        lines.push(format!("cpu_fallback={}", resolved.cpu_fallback));
    }
    if let State::Recording(session) = &snapshot.state {
        lines.push(format!("output={}", session.path.display()));
        lines.push(format!("split_index={}", session.split_index));
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, RwLock};

    use chrono::Local;
    use crossbeam_channel::unbounded;
    use vrc_core::config::{Config, Fps, Language};
    use vrc_core::i18n::I18n;
    use vrc_core::plan::RecordingPlan;
    use vrc_core::state::{AppSnapshot, RecordingSession, ResolvedPath, State};

    use super::*;

    fn recording_snapshot() -> AppSnapshot {
        let plan = RecordingPlan::from_config(
            &Config::default(),
            Local::now(),
            Path::new("/tmp/vrc-ui-test"),
        );
        AppSnapshot {
            state: State::Recording(RecordingSession {
                path: PathBuf::from("/tmp/vrc-ui-test/out.mp4"),
                started_at: Local::now(),
                plan,
                resolved: ResolvedPath {
                    video: "pipewiresrc".into(),
                    convert: "vapostproc".into(),
                    encoder: "vah264enc".into(),
                    zero_copy: true,
                    cpu_fallback: false,
                },
                split_index: 0,
            }),
            last_error: None,
            resolved: Some(ResolvedPath {
                video: "pipewiresrc".into(),
                convert: "vapostproc".into(),
                encoder: "vah264enc".into(),
                zero_copy: true,
                cpu_fallback: false,
            }),
            language: Language::Auto,
            pending_update: Some("0.2.0".into()),
            audio_vrchat_system_audio: false,
            audio_vrchat_enabled: true,
            audio_mic_enabled: true,
            immediate_mode: false,
            immediate_signal: false,
        }
    }

    #[test]
    fn pipeline_fields_are_disabled_while_recording() {
        let mut m = SettingsModel::new(Config::default(), false);
        assert!(m.is_pipeline_field_enabled(Field::Fps));
        m.set_recording(true);
        assert!(!m.is_pipeline_field_enabled(Field::Fps));
        assert!(!m.is_pipeline_field_enabled(Field::Encoder));
        assert!(m.is_pipeline_field_enabled(Field::OutputDir));
        assert!(m.is_pipeline_field_enabled(Field::FilenameTemplate));
        assert!(m.is_pipeline_field_enabled(Field::DiskThreshold));
        assert!(m.is_pipeline_field_enabled(Field::Language));
        assert_eq!(m.state_label, "settings.state.recording");
        m.set_recording(false);
        assert!(m.is_pipeline_field_enabled(Field::Fps));
        assert_eq!(m.state_label, "settings.state.idle");
    }

    #[test]
    fn every_field_is_enabled_when_idle() {
        let m = SettingsModel::new(Config::default(), false);
        for field in Field::ALL {
            assert!(
                m.is_pipeline_field_enabled(*field),
                "{field:?} must be enabled while idle"
            );
        }
    }

    #[test]
    fn field_gating_includes_audio_osc_and_system_exceptions() {
        let mut m = SettingsModel::new(Config::default(), false);
        m.set_recording(true);

        for field in [
            Field::Fps,
            Field::ResolutionCap,
            Field::ColorRange,
            Field::Bitrate,
            Field::Encoder,
            Field::AudioSources,
            Field::Volumes,
            Field::TrackLayout,
        ] {
            assert!(
                !m.is_pipeline_field_enabled(field),
                "{field:?} must be locked while recording"
            );
        }

        for field in [
            Field::OutputDir,
            Field::FilenameTemplate,
            Field::AudioEnabled,
            Field::OscEnabled,
            Field::OscPorts,
            Field::OscParams,
            Field::DiskThreshold,
            Field::Autostart,
            Field::AutoUpdate,
            Field::ImmediateMode,
            Field::Language,
        ] {
            assert!(
                m.is_pipeline_field_enabled(field),
                "{field:?} must stay editable while recording"
            );
        }
    }

    #[test]
    fn immediate_mode_field_is_editable_while_recording() {
        let mut m = SettingsModel::new(Config::default(), false);
        m.set_recording(true);

        assert!(
            m.is_pipeline_field_enabled(Field::ImmediateMode),
            "immediate mode must be editable while recording"
        );
        assert!(Field::ALL.contains(&Field::ImmediateMode));
    }

    #[test]
    fn snapshot_updates_immediate_fields_and_disables_manual_controls() {
        let mut m = SettingsModel::new(Config::default(), false);
        m.set_snapshot(&recording_snapshot());
        assert!(
            m.can_stop(),
            "manual stop is available without immediate mode"
        );
        assert!(!m.can_start());

        let mut snapshot = recording_snapshot();
        snapshot.immediate_mode = true;
        snapshot.immediate_signal = true;
        m.set_snapshot(&snapshot);
        assert!(m.immediate_mode);
        assert!(m.immediate_signal);
        assert!(!m.can_start(), "manual start is disabled in immediate mode");
        assert!(!m.can_stop(), "manual stop is disabled in immediate mode");
        assert_eq!(m.state_label, "settings.state.immediate_recording");

        snapshot.state = State::Idle;
        snapshot.immediate_mode = false;
        snapshot.immediate_signal = false;
        m.set_snapshot(&snapshot);
        assert!(!m.immediate_mode, "OFF returns manual controls");
        assert!(!m.immediate_signal);
        assert!(m.can_start());
        assert!(!m.can_stop());
        assert_eq!(m.state_label, "settings.state.idle");
    }

    #[test]
    fn immediate_mode_state_labels_match_recording_error_and_waiting() {
        let mut m = SettingsModel::new(Config::default(), false);

        let mut snapshot = AppSnapshot {
            immediate_mode: true,
            ..AppSnapshot::default()
        };
        m.set_snapshot(&snapshot);
        assert_eq!(m.state_label, "settings.state.immediate_waiting");
        assert!(!m.can_start());
        assert!(!m.can_stop());

        snapshot.immediate_signal = true;
        m.set_snapshot(&snapshot);
        assert_eq!(m.state_label, "settings.state.immediate_waiting");

        snapshot.state = State::Error(vrc_core::state::ErrorState {
            kind: vrc_core::state::ErrorKind::Start,
            message_key: "error.other".to_string(),
            detail: "boom".into(),
        });
        m.set_snapshot(&snapshot);
        assert_eq!(m.state_label, "settings.state.immediate_failed");
        assert!(!m.can_start());
        assert!(!m.can_stop());

        snapshot.state = recording_snapshot().state;
        m.set_snapshot(&snapshot);
        assert_eq!(m.state_label, "settings.state.immediate_recording");
        assert!(!m.can_start());
        assert!(!m.can_stop());
    }

    #[test]
    fn immediate_mode_state_and_control_labels_exist_in_both_languages() {
        for language in [Language::En, Language::Ja] {
            let i18n = I18n::new(language);
            for key in [
                "settings.system.immediate_mode",
                "settings.system.immediate_mode_hint",
                "settings.osc.immediate_mode_param",
                "settings.state.immediate_waiting",
                "settings.state.immediate_recording",
                "settings.state.immediate_failed",
            ] {
                assert_ne!(i18n.t(key), key, "{key} is missing for {language:?}");
            }
        }
    }

    #[test]
    fn chatbox_field_and_locale_keys_are_absent() {
        let field_names = format!("{:?}", Field::ALL);
        assert!(!field_names.contains("Chatbox"), "{field_names}");

        for language in [Language::En, Language::Ja] {
            let i18n = I18n::new(language);
            assert!(
                !i18n
                    .keys()
                    .any(|key| key.to_ascii_lowercase().contains("chatbox")),
                "chatbox keys must be removed"
            );
        }
    }

    #[test]
    fn osc_immediate_mode_parameter_is_editable_and_saved() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);
        assert_eq!(
            m.draft.osc.immediate_mode_param,
            "VRCStreamCam_ImmediateMode"
        );

        m.draft.osc.immediate_mode_param = "CustomImmediate".into();
        m.validate();
        assert!(m.errors.is_empty());
        assert!(m.can_save());
        assert!(m.save(&actions));

        match rx.try_recv() {
            Ok(UiAction::SaveConfig(config)) => {
                assert_eq!(config.osc.immediate_mode_param, "CustomImmediate");
            }
            other => panic!("expected SaveConfig, got {other:?}"),
        }
    }

    #[test]
    fn snapshot_syncs_immediate_mode_when_the_draft_is_clean() {
        let mut m = SettingsModel::new(Config::default(), false);
        assert!(!m.draft.system.immediate_mode);

        m.set_snapshot(&AppSnapshot {
            immediate_mode: true,
            ..AppSnapshot::default()
        });
        assert!(m.draft.system.immediate_mode);
        assert!(m.last_saved.system.immediate_mode);
        assert!(!m.can_save(), "syncing must not mark the model dirty");

        m.draft.system.immediate_mode = false;
        m.set_snapshot(&AppSnapshot {
            immediate_mode: true,
            ..AppSnapshot::default()
        });
        assert!(
            !m.draft.system.immediate_mode,
            "an explicit checkbox edit wins"
        );
        assert!(m.can_save());
    }

    #[test]
    fn system_audio_mode_disables_the_app_only_source_field() {
        let mut m = SettingsModel::new(Config::default(), false);
        assert!(!m.draft.audio.vrchat_system_audio);
        assert!(m.vrchat_source_enabled());

        m.draft.audio.vrchat_system_audio = true;
        assert!(!m.vrchat_source_enabled());

        m.draft.audio.vrchat_system_audio = false;
        assert!(m.vrchat_source_enabled());

        m.draft.audio.vrchat_system_audio = true;
        m.set_recording(true);
        assert!(!m.vrchat_source_enabled());
        assert!(!m.is_pipeline_field_enabled(Field::AudioSources));

        m.draft.audio.vrchat_system_audio = false;
        assert!(!m.vrchat_source_enabled());
    }

    #[test]
    fn invalid_draft_cannot_be_saved() {
        let mut m = SettingsModel::new(Config::default(), false);
        m.draft.osc.listen_port = 9000;
        m.validate();
        assert!(!m.can_save());
        assert!(m.errors.iter().any(|e| e.field == "osc.listen_port"));
    }

    #[test]
    fn language_switch_updates_i18n() {
        let i18n = Arc::new(RwLock::new(I18n::new(Language::En)));
        i18n.write().unwrap().set_language(Language::Ja);
        assert_eq!(i18n.read().unwrap().t("tray.idle"), "待機中");
    }

    #[test]
    fn dirty_tracking_and_save_emits_the_config() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);

        assert!(!m.can_save(), "an unchanged draft is not dirty");
        m.draft.output.fps = Fps::Fps30;
        m.validate();
        assert!(m.can_save());
        assert!(m.save(&actions));
        assert!(
            m.save_pending(),
            "the save must stay pending until the daemon acknowledges it"
        );

        match rx.try_recv() {
            Ok(UiAction::SaveConfig(config)) => assert_eq!(config.output.fps, Fps::Fps30),
            other => panic!("expected SaveConfig, got {other:?}"),
        }
    }

    #[test]
    fn save_is_not_marked_saved_until_daemon_ack() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);
        m.draft.output.fps = Fps::Fps30;
        m.validate();
        let saved = m.draft.clone();
        assert!(m.save(&actions));
        assert_eq!(
            m.save_status,
            SaveStatus::Pending {
                config: saved.clone()
            }
        );
        assert!(m.can_save(), "the saved baseline must not advance yet");
        assert!(!m.save(&actions), "a pending save must not be duplicated");
        let _ = rx.try_recv().unwrap();

        m.apply_gui_state(&GuiState {
            config: saved.clone(),
            config_revision: 1,
            connection: ConnectionState::Connected { daemon_pid: 1 },
            save_status: SaveStatus::Succeeded {
                config: saved.clone(),
                revision: 1,
            },
            ..GuiState::default()
        });
        assert!(!m.save_pending());
        assert!(!m.can_save(), "acknowledged config is the new baseline");
        assert_eq!(
            m.save_status,
            SaveStatus::Succeeded {
                config: saved,
                revision: 1
            }
        );
    }

    #[test]
    fn rejected_save_shows_field_errors_and_keeps_unsaved_state() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);
        m.draft.output.fps = Fps::Fps30;
        m.validate();
        let submitted = m.draft.clone();
        assert!(m.save(&actions));
        let _ = rx.try_recv().unwrap();
        let errors = vec![ConfigFieldError {
            field: "output.fps".into(),
            message: "rejected by daemon".into(),
        }];
        m.apply_gui_state(&GuiState {
            config: Config::default(),
            config_revision: 0,
            connection: ConnectionState::Connected { daemon_pid: 1 },
            save_status: SaveStatus::Rejected {
                errors: errors.clone(),
            },
            ..GuiState::default()
        });
        assert_eq!(m.errors, errors);
        assert_eq!(m.draft, submitted, "the unsaved draft must be preserved");
        assert!(!m.save_pending());
        assert!(m.save_error.is_none());
        assert_eq!(m.last_saved, Config::default());
    }

    #[test]
    fn failed_save_shows_banner_and_keeps_draft() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);
        m.draft.output.fps = Fps::Fps30;
        m.validate();
        let submitted = m.draft.clone();
        assert!(m.save(&actions));
        let _ = rx.try_recv().unwrap();
        m.apply_gui_state(&GuiState {
            config: Config::default(),
            config_revision: 0,
            connection: ConnectionState::Connected { daemon_pid: 1 },
            save_status: SaveStatus::Failed {
                message: "disk full".into(),
            },
            ..GuiState::default()
        });
        assert_eq!(m.save_error.as_deref(), Some("disk full"));
        assert_eq!(m.draft, submitted);
        assert_eq!(m.last_saved, Config::default());
        assert!(m.can_save(), "a failed save must leave the draft retryable");
        assert!(!m.save_pending());
    }

    #[test]
    fn remote_config_revision_updates_clean_draft_and_preserves_unsaved_draft() {
        let mut clean = SettingsModel::new(Config::default(), false);
        let mut remote = Config::default();
        remote.output.fps = Fps::Fps30;
        clean.apply_gui_state(&GuiState {
            config: remote.clone(),
            config_revision: 1,
            connection: ConnectionState::Connected { daemon_pid: 1 },
            ..GuiState::default()
        });
        assert_eq!(clean.draft, remote);
        assert_eq!(clean.last_saved, remote);
        assert!(!clean.can_save());

        let mut dirty = SettingsModel::new(Config::default(), false);
        dirty.draft.output.dir = "/tmp/unsaved".into();
        dirty.validate();
        dirty.apply_gui_state(&GuiState {
            config: remote.clone(),
            config_revision: 1,
            connection: ConnectionState::Connected { daemon_pid: 1 },
            ..GuiState::default()
        });
        assert_eq!(dirty.draft.output.dir, "/tmp/unsaved");
        assert_eq!(dirty.last_saved, remote);
        assert!(dirty.can_save(), "the preserved draft remains unsaved");
    }

    #[test]
    fn reconnect_to_restarted_daemon_resets_baseline_even_with_lower_revision() {
        let mut m = SettingsModel::new(Config::default(), false);
        let mut first_daemon = Config::default();
        first_daemon.output.fps = Fps::Fps30;
        m.apply_gui_state(&GuiState {
            config: first_daemon.clone(),
            config_revision: 5,
            config_epoch: 1,
            config_received: true,
            connection: ConnectionState::Connected { daemon_pid: 10 },
            ..GuiState::default()
        });
        assert_eq!(m.draft, first_daemon);
        assert_eq!(m.last_saved, first_daemon);

        m.apply_gui_state(&GuiState {
            config: first_daemon.clone(),
            config_revision: 5,
            config_epoch: 1,
            config_received: false,
            connection: ConnectionState::Disconnected {
                reason: "daemon exited".into(),
            },
            ..GuiState::default()
        });
        let mut restarted = Config::default();
        restarted.output.fps = Fps::Fps30;
        restarted.output.dir = "/tmp/restarted-daemon".into();
        m.apply_gui_state(&GuiState {
            config: restarted.clone(),
            config_revision: 0,
            config_epoch: 2,
            config_received: true,
            connection: ConnectionState::Connected { daemon_pid: 11 },
            ..GuiState::default()
        });
        assert_eq!(m.draft, restarted, "new daemon state must be adopted");
        assert_eq!(m.last_saved, restarted);
        assert_eq!(m.config_revision, 0);
        assert!(!m.can_save());
    }

    #[test]
    fn fields_stay_disabled_until_first_daemon_state_and_baseline_resets() {
        let mut m = SettingsModel::new(Config::default(), false);
        m.apply_gui_state(&GuiState {
            config: Config::default(),
            config_revision: 2,
            config_epoch: 0,
            config_received: false,
            connection: ConnectionState::Connecting,
            ..GuiState::default()
        });
        assert!(!m.is_pipeline_field_enabled(Field::OutputDir));
        assert!(!m.is_pipeline_field_enabled(Field::Language));
        assert!(!m.config_ready());

        let mut daemon_config = Config::default();
        daemon_config.output.dir = "/tmp/existing-daemon".into();
        m.apply_gui_state(&GuiState {
            config: daemon_config.clone(),
            config_revision: 0,
            config_epoch: 1,
            config_received: true,
            connection: ConnectionState::Connected { daemon_pid: 7 },
            ..GuiState::default()
        });
        assert_eq!(m.draft, daemon_config);
        assert_eq!(m.last_saved, daemon_config);
        assert!(m.is_pipeline_field_enabled(Field::OutputDir));
        assert!(m.config_ready());
    }

    #[test]
    fn disconnect_clears_local_pending_save_and_allows_retry_after_reconnect() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);
        m.draft.output.fps = Fps::Fps30;
        m.validate();
        assert!(m.save(&actions));
        let _ = rx.try_recv().unwrap();
        assert!(m.save_pending());

        m.apply_gui_state(&GuiState {
            config: Config::default(),
            config_revision: 0,
            config_epoch: 1,
            config_received: false,
            connection: ConnectionState::Disconnected {
                reason: "connection reset".into(),
            },
            save_status: SaveStatus::Failed {
                message: "connection lost before settings were saved".into(),
            },
            ..GuiState::default()
        });
        assert!(!m.save_pending(), "pending state must clear on disconnect");
        assert_eq!(m.draft.output.fps, Fps::Fps30);
        assert!(m.save_error.is_some());
        assert!(!m.can_save());

        m.apply_gui_state(&GuiState {
            config: Config::default(),
            config_revision: 0,
            config_epoch: 2,
            config_received: true,
            connection: ConnectionState::Connected { daemon_pid: 9 },
            save_status: SaveStatus::Failed {
                message: "connection lost before settings were saved".into(),
            },
            ..GuiState::default()
        });
        assert!(m.config_ready());
        assert!(m.can_save(), "draft must be retryable after reconnect");
        assert!(m.save(&actions));
    }

    #[test]
    fn mismatched_success_clears_pending_as_failure() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);
        m.draft.output.fps = Fps::Fps30;
        m.validate();
        assert!(m.save(&actions));
        let _ = rx.try_recv().unwrap();
        m.apply_gui_state(&GuiState {
            config: Config::default(),
            config_revision: 0,
            config_epoch: 1,
            config_received: true,
            connection: ConnectionState::Connected { daemon_pid: 1 },
            save_status: SaveStatus::Succeeded {
                config: Config::default(),
                revision: 1,
            },
            ..GuiState::default()
        });
        assert!(!m.save_pending());
        assert!(matches!(m.save_status, SaveStatus::Failed { .. }));
        assert!(m.save_error.is_some());
        assert_eq!(m.last_saved, Config::default());
        assert!(m.can_save(), "the draft remains retryable");
    }

    #[test]
    fn disconnected_state_disables_recording_and_save_actions_but_allows_close_and_copy() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), true);
        m.apply_gui_state(&GuiState {
            snapshot: recording_snapshot(),
            config: Config::default(),
            config_revision: 0,
            connection: ConnectionState::Disconnected {
                reason: "daemon gone".into(),
            },
            diagnostics_text: "cached diagnostics".into(),
            ..GuiState::default()
        });
        assert!(!m.can_start());
        assert!(!m.can_stop());
        assert!(!m.is_connected());
        assert!(m.diagnostics.contains("cached diagnostics"));
        m.draft.output.dir = "/tmp/changed".into();
        m.validate();
        assert!(!m.can_save());
        assert!(!m.save(&actions));
        assert!(
            rx.is_empty(),
            "disconnected GUI must not emit a save request"
        );
        assert_eq!(m.draft.output.dir, "/tmp/changed");
    }

    #[test]
    fn failed_send_keeps_the_draft_dirty() {
        let (actions, rx) = unbounded::<UiAction>();
        drop(rx);
        let mut m = SettingsModel::new(Config::default(), false);
        m.draft.output.fps = Fps::Fps30;
        m.validate();

        assert!(!m.save(&actions));
        assert!(m.can_save(), "the last-saved snapshot must not change");
    }

    #[test]
    fn invalid_draft_does_not_emit_a_save_action() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);
        m.draft.osc.listen_port = 9000;
        m.validate();

        assert!(!m.save(&actions));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn snapshot_updates_status_and_diagnostics() {
        let mut m = SettingsModel::new(Config::default(), false);
        let mut snapshot = recording_snapshot();
        m.set_snapshot(&snapshot);

        assert!(m.recording);
        assert_eq!(m.state_label, "settings.state.recording");
        assert_eq!(m.resolved_path.as_ref().unwrap().encoder, "vah264enc");
        assert_eq!(m.update.as_deref(), Some("0.2.0"));
        assert!(m.started_at.is_some());
        assert!(m.diagnostics.contains("vah264enc"), "{}", m.diagnostics);
        assert!(m.diagnostics.contains("vapostproc"), "{}", m.diagnostics);

        snapshot.state = State::Idle;
        snapshot.resolved = None;
        snapshot.pending_update = None;
        m.set_snapshot(&snapshot);

        assert!(!m.recording);
        assert_eq!(m.state_label, "settings.state.idle");
        assert!(m.resolved_path.is_none());
        assert!(m.update.is_none());
        assert!(m.started_at.is_none());
    }

    #[test]
    fn diagnostics_ring_buffer_survives_snapshot_refresh() {
        let mut m = SettingsModel::new(Config::default(), false);
        m.set_diagnostics("dropped frame".to_string());

        m.set_snapshot(&recording_snapshot());
        assert!(m.diagnostics.contains("dropped frame"), "{}", m.diagnostics);
        assert!(m.diagnostics.contains("vah264enc"), "{}", m.diagnostics);

        m.set_snapshot(&AppSnapshot::default());
        assert!(m.diagnostics.contains("dropped frame"), "{}", m.diagnostics);
        assert!(!m.diagnostics.contains("vah264enc"), "{}", m.diagnostics);
    }

    #[test]
    fn snapshot_starting_and_stopping_states_are_not_recording() {
        let mut m = SettingsModel::new(Config::default(), false);
        m.set_recording(true);

        let start = AppSnapshot {
            state: State::Starting(vrc_core::state::StartStep::CheckVideo),
            ..AppSnapshot::default()
        };
        m.set_snapshot(&start);
        assert!(!m.recording);
        assert_eq!(m.state_label, "settings.state.starting");
        assert!(!m.is_pipeline_field_enabled(Field::Fps));
        assert!(!m.is_pipeline_field_enabled(Field::Encoder));
        assert!(m.is_pipeline_field_enabled(Field::Language));

        let stop = AppSnapshot {
            state: State::Stopping(vrc_core::state::StopReason::User),
            ..AppSnapshot::default()
        };
        m.set_snapshot(&stop);
        assert!(!m.recording);
        assert_eq!(m.state_label, "settings.state.stopping");
        assert!(!m.is_pipeline_field_enabled(Field::Fps));
        assert!(!m.is_pipeline_field_enabled(Field::Encoder));

        m.set_snapshot(&AppSnapshot::default());
        assert!(m.is_pipeline_field_enabled(Field::Fps));
        assert!(m.is_pipeline_field_enabled(Field::Encoder));
    }

    #[test]
    fn new_preserves_the_supplied_config() {
        let mut config = Config::default();
        config.output.fps = Fps::Fps30;
        let m = SettingsModel::new(config.clone(), false);
        assert_eq!(m.draft, config);
        assert!(m.errors.is_empty());
        assert!(!m.can_save());
    }

    #[test]
    fn snapshot_syncs_the_audio_source_only_when_the_source_field_is_clean() {
        let mut m = SettingsModel::new(Config::default(), false);

        m.set_snapshot(&AppSnapshot {
            audio_vrchat_system_audio: true,
            ..AppSnapshot::default()
        });
        assert!(m.draft.audio.vrchat_system_audio);
        assert!(m.last_saved.audio.vrchat_system_audio);
        assert!(!m.can_save(), "syncing must not mark the model dirty");

        // Other pending edits must not block the source sync.
        m.draft.output.dir = "/tmp/pending-edit".into();
        m.set_snapshot(&AppSnapshot {
            audio_vrchat_system_audio: false,
            ..AppSnapshot::default()
        });
        assert!(!m.draft.audio.vrchat_system_audio);
        assert!(!m.last_saved.audio.vrchat_system_audio);
        assert_eq!(m.draft.output.dir, "/tmp/pending-edit");
        assert!(m.can_save());

        // An explicit source edit is preserved even when OSC reports another
        // value.
        m.draft.audio.vrchat_system_audio = true;
        m.set_snapshot(&AppSnapshot {
            audio_vrchat_system_audio: false,
            ..AppSnapshot::default()
        });
        assert!(m.draft.audio.vrchat_system_audio);
        assert!(!m.last_saved.audio.vrchat_system_audio);
        assert!(m.can_save());
    }

    #[test]
    fn snapshot_syncs_audio_toggles_only_when_clean() {
        let (actions, rx) = unbounded();
        let mut m = SettingsModel::new(Config::default(), false);

        m.set_snapshot(&AppSnapshot {
            audio_vrchat_enabled: false,
            audio_mic_enabled: false,
            ..AppSnapshot::default()
        });
        assert!(!m.draft.audio.vrchat_enabled);
        assert!(!m.draft.audio.mic_enabled);
        assert!(!m.last_saved.audio.vrchat_enabled);
        assert!(!m.last_saved.audio.mic_enabled);
        assert!(!m.can_save(), "syncing must not mark the model dirty");

        // Other pending edits must not block either toggle sync.
        m.draft.output.fps = Fps::Fps30;
        m.set_snapshot(&AppSnapshot {
            audio_vrchat_enabled: true,
            audio_mic_enabled: true,
            ..AppSnapshot::default()
        });
        assert!(m.draft.audio.vrchat_enabled);
        assert!(m.draft.audio.mic_enabled);
        assert!(m.can_save());

        // An explicit mic edit survives a later OSC snapshot, and a settings
        // save keeps both the OSC change and the explicit edit.
        m.draft.audio.mic_enabled = false;
        m.set_snapshot(&AppSnapshot {
            audio_vrchat_enabled: false,
            audio_mic_enabled: true,
            ..AppSnapshot::default()
        });
        assert!(!m.draft.audio.mic_enabled, "the explicit edit wins");
        assert!(!m.draft.audio.vrchat_enabled, "the clean toggle syncs");
        assert!(m.last_saved.audio.mic_enabled);
        assert!(!m.last_saved.audio.vrchat_enabled);

        assert!(m.save(&actions));
        match rx.try_recv() {
            Ok(UiAction::SaveConfig(config)) => {
                assert!(!config.audio.mic_enabled);
                assert!(!config.audio.vrchat_enabled);
            }
            other => panic!("expected SaveConfig, got {other:?}"),
        }
    }
}

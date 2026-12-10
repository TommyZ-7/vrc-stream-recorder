// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings state, validation, and action plumbing for the settings window.
//!
//! The model is deliberately UI-toolkit free so it can be unit tested without
//! creating an egui context or a window.

use chrono::{DateTime, Local};
use crossbeam_channel::Sender;
use vrc_core::config::{Config, ConfigFieldError};
use vrc_core::state::{AppSnapshot, ResolvedPath, State};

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
    /// Combined snapshot summary and recent diagnostics ring-buffer lines.
    pub diagnostics: String,
    pub update: Option<String>,
    /// Start time of the current recording, used for the elapsed-time header.
    pub started_at: Option<DateTime<Local>>,
    /// Technical snapshot summary (error details, resolved elements, output).
    summary: String,
    /// Recent lines captured from the diagnostics ring buffer.
    log_text: String,
    last_saved: Config,
}

impl SettingsModel {
    /// Create a model from the current configuration and recording flag.
    pub fn new(config: Config, recording: bool) -> SettingsModel {
        let errors = config.validate().err().unwrap_or_default();
        let state_label = if recording {
            "settings.state.recording"
        } else {
            "settings.state.idle"
        }
        .to_string();
        SettingsModel {
            draft: config.clone(),
            errors,
            recording,
            pipeline_locked: recording,
            state_label,
            resolved_path: None,
            diagnostics: String::new(),
            update: None,
            started_at: None,
            summary: String::new(),
            log_text: String::new(),
            last_saved: config,
        }
    }

    /// Re-run configuration validation into [`Self::errors`].
    pub fn validate(&mut self) {
        self.errors = self.draft.validate().err().unwrap_or_default();
    }

    /// Whether the draft can be saved: valid and different from the last save.
    pub fn can_save(&self) -> bool {
        self.errors.is_empty() && self.draft != self.last_saved
    }

    /// Send the draft to the shell. The last-saved snapshot only advances when
    /// the action channel accepted the message.
    pub fn save(&mut self, actions: &Sender<UiAction>) -> bool {
        self.validate();
        if !self.can_save() {
            return false;
        }

        if actions
            .send(UiAction::SaveConfig(self.draft.clone()))
            .is_ok()
        {
            self.last_saved = self.draft.clone();
            true
        } else {
            false
        }
    }

    /// Update the recording flag used for field gating and the matching
    /// recording/idle state label. Snapshots override the label with precise
    /// starting/stopping/error states.
    pub fn set_recording(&mut self, recording: bool) {
        self.recording = recording;
        self.pipeline_locked = recording;
        self.state_label = if recording {
            "settings.state.recording"
        } else {
            "settings.state.idle"
        }
        .to_string();
        if !recording {
            self.started_at = None;
        }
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
        self.state_label = match snapshot.state {
            State::Idle => "settings.state.idle",
            State::Starting(_) => "settings.state.starting",
            State::Recording(_) => "settings.state.recording",
            State::Stopping(_) => "settings.state.stopping",
            State::Error(_) => "settings.state.error",
        }
        .to_string();
        self.resolved_path = snapshot.resolved.clone();
        self.update = snapshot.pending_update.clone();
        self.started_at = match &snapshot.state {
            State::Recording(session) => Some(session.started_at),
            _ => None,
        };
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
        !self.pipeline_locked || !field.is_pipeline_field()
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
    use log::Level;
    use vrc_core::config::{Config, Fps, Language};
    use vrc_core::i18n::I18n;
    use vrc_core::plan::RecordingPlan;
    use vrc_core::state::{AppSnapshot, RecordingSession, ResolvedPath, State};
    use vrc_diagnostics::Diagnostics;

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
            Field::Language,
        ] {
            assert!(
                m.is_pipeline_field_enabled(field),
                "{field:?} must stay editable while recording"
            );
        }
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
        assert!(!m.can_save(), "a successful save clears the dirty state");

        match rx.try_recv() {
            Ok(UiAction::SaveConfig(config)) => assert_eq!(config.output.fps, Fps::Fps30),
            other => panic!("expected SaveConfig, got {other:?}"),
        }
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
        let diag = Diagnostics::new(8);
        diag.push(Level::Warn, "gst", "dropped frame");
        let mut m = SettingsModel::new(Config::default(), false);
        m.set_diagnostics(diag.snapshot());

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

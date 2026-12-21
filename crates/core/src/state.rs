// SPDX-License-Identifier: GPL-3.0-or-later

//! Recording state machine values and the snapshot shared with the UI.
//!
//! [`AppSnapshot`] is the read-only view the controller publishes for the tray
//! and the settings screen. It clones cheaply enough for every update and is
//! plain data, so it can be sent across threads without GStreamer types.

use std::path::PathBuf;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::config::Language;
use crate::plan::RecordingPlan;

/// High-level state of the recorder.
// The recording variant carries the full plan so elapsed time and resolved
// elements survive snapshot clones. Boxing it would add an allocation on every
// update and complicate the public shape; the enum is not stored in bulk.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum State {
    Idle,
    Starting(StartStep),
    Recording(RecordingSession),
    Stopping(StopReason),
    Error(ErrorState),
}

impl State {
    /// Whether a recording is currently running. Only [`State::Recording`]
    /// counts; starting and stopping are transitional.
    pub fn is_recording(&self) -> bool {
        matches!(self, State::Recording(_))
    }
}

/// Progress step shown while a recording starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartStep {
    CheckVideo,
    CheckAudio,
    CheckDisk,
    ProbeEncoder,
    BuildPipeline,
    OpenFile,
    Preroll,
    Play,
}

impl StartStep {
    /// Locale key for the user-facing step label.
    pub fn display_key(self) -> &'static str {
        match self {
            StartStep::CheckVideo => "start.check_video",
            StartStep::CheckAudio => "start.check_audio",
            StartStep::CheckDisk => "start.check_disk",
            StartStep::ProbeEncoder => "start.probe_encoder",
            StartStep::BuildPipeline => "start.build_pipeline",
            StartStep::OpenFile => "start.open_file",
            StartStep::Preroll => "start.preroll",
            StartStep::Play => "start.play",
        }
    }
}

/// Why a recording stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    User,
    Osc,
    AppExit,
    InputLost,
    DiskLow,
    ResolutionSplit,
    AudioLost,
    PipelineError,
    FinalizeError,
}

/// Category of an error shown in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorKind {
    Start,
    Runtime,
    Finalize,
    Update,
}

/// A user-facing error: a locale key for the summary plus diagnostic detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorState {
    pub kind: ErrorKind,
    pub message_key: String,
    pub detail: String,
}

/// One recording file in progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingSession {
    pub path: PathBuf,
    pub started_at: DateTime<Local>,
    pub plan: RecordingPlan,
    pub resolved: ResolvedPath,
    pub split_index: u32,
}

/// Elements chosen at start time and shown in the settings status area.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPath {
    pub video: String,
    pub convert: String,
    pub encoder: String,
    pub zero_copy: bool,
    pub cpu_fallback: bool,
}

/// Snapshot of the recorder state for the tray and the settings window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub state: State,
    pub last_error: Option<ErrorState>,
    pub resolved: Option<ResolvedPath>,
    pub language: Language,
    pub pending_update: Option<String>,
    /// Whether the next recording captures system-wide VRChat audio.
    pub audio_vrchat_system_audio: bool,
    /// Whether VRChat audio is enabled for the next recording.
    pub audio_vrchat_enabled: bool,
    /// Whether the microphone is enabled for the next recording.
    pub audio_mic_enabled: bool,
    /// Whether immediate Spout recording is enabled.
    pub immediate_mode: bool,
    /// Whether a stable Spout signal is currently present.
    pub immediate_signal: bool,
}

impl Default for AppSnapshot {
    fn default() -> Self {
        Self {
            state: State::Idle,
            last_error: None,
            resolved: None,
            language: Language::Auto,
            pending_update: None,
            audio_vrchat_system_audio: false,
            audio_vrchat_enabled: true,
            audio_mic_enabled: true,
            immediate_mode: false,
            immediate_signal: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Language};
    use crate::plan::RecordingPlan;
    use std::path::{Path, PathBuf};

    #[test]
    fn non_recording_states_report_false() {
        assert!(!State::Idle.is_recording());
        assert!(!State::Starting(StartStep::CheckVideo).is_recording());
        assert!(!State::Stopping(StopReason::User).is_recording());
    }

    #[test]
    fn recording_state_reports_true() {
        let plan =
            RecordingPlan::from_config(&Config::default(), chrono::Local::now(), Path::new("/tmp"));
        let state = State::Recording(RecordingSession {
            path: PathBuf::from("/tmp/out.mp4"),
            started_at: chrono::Local::now(),
            plan,
            resolved: ResolvedPath {
                video: "pipewiresrc".into(),
                convert: "vapostproc".into(),
                encoder: "vah264enc".into(),
                zero_copy: true,
                cpu_fallback: false,
            },
            split_index: 0,
        });
        assert!(state.is_recording());
    }

    #[test]
    fn start_step_display_keys_match_locale_keys() {
        let steps = [
            (StartStep::CheckVideo, "start.check_video"),
            (StartStep::CheckAudio, "start.check_audio"),
            (StartStep::CheckDisk, "start.check_disk"),
            (StartStep::ProbeEncoder, "start.probe_encoder"),
            (StartStep::BuildPipeline, "start.build_pipeline"),
            (StartStep::OpenFile, "start.open_file"),
            (StartStep::Preroll, "start.preroll"),
            (StartStep::Play, "start.play"),
        ];

        let en = crate::i18n::I18n::new(Language::En);
        let ja = crate::i18n::I18n::new(Language::Ja);
        for (step, key) in steps {
            assert_eq!(step.display_key(), key);
            assert_ne!(en.t(key), key, "{key} is missing from en.toml");
            assert_ne!(ja.t(key), key, "{key} is missing from ja.toml");
        }
    }

    #[test]
    fn app_snapshot_defaults_to_idle() {
        let snapshot = AppSnapshot::default();
        assert_eq!(snapshot.state, State::Idle);
        assert!(snapshot.last_error.is_none());
        assert!(snapshot.resolved.is_none());
        assert_eq!(snapshot.language, Language::Auto);
        assert!(snapshot.pending_update.is_none());
        assert!(!snapshot.audio_vrchat_system_audio);
        assert!(snapshot.audio_vrchat_enabled);
        assert!(snapshot.audio_mic_enabled);
        assert!(!snapshot.immediate_mode);
        assert!(!snapshot.immediate_signal);
    }

    #[test]
    fn error_state_keeps_kind_key_and_detail() {
        let error = ErrorState {
            kind: ErrorKind::Start,
            message_key: "error.video_unavailable".to_string(),
            detail: "VRCSender1 is unavailable".into(),
        };
        assert_eq!(error.kind, ErrorKind::Start);
        assert_eq!(error.message_key, "error.video_unavailable");
        assert!(error.detail.contains("VRCSender1"));
    }
}

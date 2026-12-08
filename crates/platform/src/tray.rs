// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared tray model, commands, and backend contract.
//!
//! The types here are OS-neutral so the Windows implementation can reuse the
//! same model. Linux rendering lives in `vrc-platform-linux`.

/// High-level visual state of the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    /// No recording is running.
    Idle,
    /// A recording is in progress.
    Recording,
    /// The last operation failed.
    Error,
}

/// Localized labels for the tray menu.
///
/// The application fills these from the active [`I18n`](vrc_core::i18n::I18n)
/// so the menu follows the UI language. [`TrayLabels::default`] provides
/// English text for callers that have no locale yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayLabels {
    /// Start-recording action.
    pub start: String,
    /// Stop-recording action.
    pub stop: String,
    /// Open the settings window.
    pub settings: String,
    /// Open the recordings folder.
    pub open_folder: String,
    /// Check for application updates.
    pub check_update: String,
    /// Quit the application.
    pub quit: String,
}

impl Default for TrayLabels {
    fn default() -> Self {
        Self {
            start: "Start Recording".to_owned(),
            stop: "Stop Recording".to_owned(),
            settings: "Settings...".to_owned(),
            open_folder: "Open Recordings Folder".to_owned(),
            check_update: "Check for Updates...".to_owned(),
            quit: "Quit".to_owned(),
        }
    }
}

/// Everything a tray implementation needs to render itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayModel {
    /// Visual state of the tray icon.
    pub state: TrayState,
    /// Localized state text, such as "Idle" or "Recording".
    pub state_label: String,
    /// Elapsed recording time, when a recording is running.
    pub recording_time: Option<String>,
    /// Whether the start action can be triggered.
    pub can_start: bool,
    /// Whether the stop action can be triggered.
    pub can_stop: bool,
    /// Localized "update available" label, shown when an update is known.
    pub update_label: Option<String>,
    /// Labels for the menu actions.
    pub labels: TrayLabels,
}

impl TrayModel {
    /// Build an idle model with English labels.
    pub fn idle(state_label: impl Into<String>) -> Self {
        Self {
            state: TrayState::Idle,
            state_label: state_label.into(),
            recording_time: None,
            can_start: true,
            can_stop: false,
            update_label: None,
            labels: TrayLabels::default(),
        }
    }

    /// Build a recording model with English labels.
    pub fn recording(state_label: impl Into<String>, elapsed: impl Into<String>) -> Self {
        Self {
            state: TrayState::Recording,
            state_label: state_label.into(),
            recording_time: Some(elapsed.into()),
            can_start: false,
            can_stop: true,
            update_label: None,
            labels: TrayLabels::default(),
        }
    }

    /// Build an error model with English labels.
    pub fn error(state_label: impl Into<String>) -> Self {
        Self {
            state: TrayState::Error,
            state_label: state_label.into(),
            recording_time: None,
            can_start: true,
            can_stop: false,
            update_label: None,
            labels: TrayLabels::default(),
        }
    }

    /// Replace the English default labels with localized ones.
    pub fn with_labels(mut self, labels: TrayLabels) -> Self {
        self.labels = labels;
        self
    }

    /// Attach the localized "update available" label.
    pub fn with_update_label(mut self, label: impl Into<String>) -> Self {
        self.update_label = Some(label.into());
        self
    }
}

/// Action requested by the user through the tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// Start a recording.
    Start,
    /// Stop the running recording.
    Stop,
    /// Show the settings window.
    OpenSettings,
    /// Open the recordings folder.
    OpenFolder,
    /// Check for updates.
    CheckUpdate,
    /// Quit the application.
    Quit,
}

/// Renders the application's tray icon and menu.
pub trait TrayBackend: Send + Sync {
    /// Replace the model shown by the tray.
    fn set_model(&self, model: TrayModel);
}

/// ARGB32 pixel data for a solid tray icon.
///
/// `size` is the width and height in pixels. The returned buffer holds
/// `size * size * 4` bytes in alpha, red, green, blue (network byte) order,
/// which is what StatusNotifierItem pixmaps expect. Icons are generated
/// instead of decoded so the tray has no image-file dependency.
pub fn icon_argb(state: TrayState, size: u32) -> Vec<u8> {
    let (red, green, blue) = match state {
        TrayState::Idle => (0x9e, 0x9e, 0x9e),
        TrayState::Recording => (0xd9, 0x3b, 0x3b),
        TrayState::Error => (0xf0, 0x9f, 0x1a),
    };

    let size = size.max(1);
    let center = (size as f32 - 1.0) / 2.0;
    let radius = size as f32 / 2.0 - 0.5;
    let mut data = Vec::with_capacity((size * size * 4) as usize);

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let distance = (dx * dx + dy * dy).sqrt();
            let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
            let alpha = (coverage * 255.0).round() as u8;
            data.extend_from_slice(&[alpha, red, green, blue]);
        }
    }

    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_enables_start_when_idle_and_stop_when_recording() {
        let idle = TrayModel::idle("待機中");
        assert!(idle.can_start);
        assert!(!idle.can_stop);
        assert_eq!(idle.state, TrayState::Idle);
        assert_eq!(idle.state_label, "待機中");
        assert!(idle.recording_time.is_none());

        let rec = TrayModel::recording("録画中", "00:01:23");
        assert!(!rec.can_start);
        assert!(rec.can_stop);
        assert_eq!(rec.state, TrayState::Recording);
        assert_eq!(rec.recording_time.as_deref(), Some("00:01:23"));
    }

    #[test]
    fn error_and_update_states_are_representable() {
        let err = TrayModel::error("エラー");
        assert_eq!(err.state, TrayState::Error);
        assert!(err.can_start);
        assert!(!err.can_stop);
        assert!(err.recording_time.is_none());

        let updated = TrayModel::idle("待機中").with_update_label("更新あり");
        assert_eq!(updated.update_label.as_deref(), Some("更新あり"));
    }

    #[test]
    fn default_labels_are_non_empty_english_text() {
        let labels = TrayLabels::default();
        for (name, label) in [
            ("start", &labels.start),
            ("stop", &labels.stop),
            ("settings", &labels.settings),
            ("open_folder", &labels.open_folder),
            ("check_update", &labels.check_update),
            ("quit", &labels.quit),
        ] {
            assert!(!label.is_empty(), "{name} label is empty");
        }
        assert_eq!(labels.start, "Start Recording");
    }

    #[test]
    fn localized_labels_replace_the_defaults() {
        let labels = TrayLabels {
            start: "録画を開始".to_owned(),
            stop: "録画を停止".to_owned(),
            settings: "設定...".to_owned(),
            open_folder: "録画フォルダーを開く".to_owned(),
            check_update: "アップデートを確認...".to_owned(),
            quit: "終了".to_owned(),
        };

        let model = TrayModel::recording("録画中", "00:00:05").with_labels(labels.clone());
        assert_eq!(model.labels, labels);
        assert_eq!(model.labels.start, "録画を開始");
    }

    #[test]
    fn icon_helpers_produce_argb_pixels_for_every_state_and_size() {
        for state in [TrayState::Idle, TrayState::Recording, TrayState::Error] {
            for size in [16_u32, 32] {
                let data = icon_argb(state, size);
                assert_eq!(
                    data.len(),
                    (size * size * 4) as usize,
                    "{state:?} {size}px icon has the wrong byte count"
                );
                assert!(
                    data.chunks_exact(4).any(|pixel| pixel[0] != 0),
                    "{state:?} {size}px icon is fully transparent"
                );
            }
        }
    }

    #[test]
    fn icon_states_use_distinct_colors() {
        let center = |state| {
            let data = icon_argb(state, 16);
            let offset = (8 * 16 + 8) * 4;
            [data[offset + 1], data[offset + 2], data[offset + 3]]
        };

        assert_ne!(center(TrayState::Idle), center(TrayState::Recording));
        assert_ne!(center(TrayState::Recording), center(TrayState::Error));
        assert_ne!(center(TrayState::Idle), center(TrayState::Error));
    }

    #[test]
    fn commands_are_comparable() {
        assert_eq!(TrayCommand::Start, TrayCommand::Start);
        assert_ne!(TrayCommand::Start, TrayCommand::Stop);
    }
}

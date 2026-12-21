// SPDX-License-Identifier: GPL-3.0-or-later

//! Configuration model, validation, and atomic persistence.
//!
//! The on-disk format is TOML with a schema version. Numeric enums (`fps`,
//! `resolution_cap`, `track_layout`) are stored as bare integers; the remaining
//! enums are stored as short strings so that the file stays readable and
//! forward-compatible.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_repr::{Deserialize_repr, Serialize_repr};

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_FILENAME_TEMPLATE: &str = "VRChat_%Y%m%d_%H%M%S.mp4";

const MIN_BITRATE_MBPS: f32 = 1.0;
const MAX_BITRATE_MBPS: f32 = 200.0;
const MIN_VOLUME_DB: f32 = -60.0;
const MAX_VOLUME_DB: f32 = 12.0;
const MIN_DISK_THRESHOLD_GB: u32 = 1;
const MAX_DISK_THRESHOLD_GB: u32 = 1000;

/// Top-level application configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub schema_version: u32,
    pub output: OutputConfig,
    pub audio: AudioConfig,
    pub osc: OscConfig,
    pub system: SystemConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            output: OutputConfig::default(),
            audio: AudioConfig::default(),
            osc: OscConfig::default(),
            system: SystemConfig::default(),
        }
    }
}

/// Recording output settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    /// Output directory. An empty string means the OS default.
    pub dir: String,
    pub filename_template: String,
    pub fps: Fps,
    pub resolution_cap: ResolutionCap,
    pub color_range: ColorRange,
    pub bitrate_mode: BitrateMode,
    pub bitrate_mbps: f32,
    pub encoder: EncoderId,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            dir: String::new(),
            filename_template: DEFAULT_FILENAME_TEMPLATE.to_string(),
            fps: Fps::default(),
            resolution_cap: ResolutionCap::default(),
            color_range: ColorRange::default(),
            bitrate_mode: BitrateMode::default(),
            bitrate_mbps: 40.0,
            encoder: EncoderId::default(),
        }
    }
}

/// Audio capture settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub vrchat_enabled: bool,
    pub mic_enabled: bool,
    /// Capture all system audio instead of only the VRChat application.
    pub vrchat_system_audio: bool,
    /// Application-only VRChat source selector; unused in system mode.
    pub vrchat_source: String,
    pub mic_source: String,
    pub vrchat_volume_db: f32,
    pub mic_volume_db: f32,
    pub track_layout: TrackLayout,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            vrchat_enabled: true,
            mic_enabled: true,
            vrchat_system_audio: false,
            vrchat_source: "auto".to_string(),
            mic_source: "auto".to_string(),
            vrchat_volume_db: 0.0,
            mic_volume_db: 0.0,
            track_layout: TrackLayout::default(),
        }
    }
}

/// OSC control settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OscConfig {
    pub enabled: bool,
    /// Port the application sends to (VRChat input), 9000 by default.
    pub vrchat_input_port: u16,
    /// Port the application listens on (VRChat output), 9001 by default.
    pub listen_port: u16,
    pub record_param: String,
    pub mic_param: String,
    pub vrchat_audio_param: String,
    /// Selects app-only (`false`) or system-wide (`true`) VRChat audio.
    pub vrchat_audio_source_param: String,
    /// Toggles immediate Spout recording from a VRChat avatar parameter.
    pub immediate_mode_param: String,
}

impl Default for OscConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            vrchat_input_port: 9000,
            listen_port: 9001,
            record_param: "VRCStreamCam_Record".to_string(),
            mic_param: "VRCStreamCam_Mic".to_string(),
            vrchat_audio_param: "VRCStreamCam_VRChatAudio".to_string(),
            vrchat_audio_source_param: "VRCStreamCam_SystemAudio".to_string(),
            immediate_mode_param: "VRCStreamCam_ImmediateMode".to_string(),
        }
    }
}

/// System integration settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemConfig {
    pub disk_threshold_gb: u32,
    pub autostart: bool,
    pub auto_update: bool,
    pub language: Language,
    /// Automatically starts after a stable Spout2 signal and disables manual
    /// start/stop while enabled.
    pub immediate_mode: bool,
}

impl Default for SystemConfig {
    fn default() -> Self {
        Self {
            disk_threshold_gb: 5,
            autostart: false,
            auto_update: true,
            language: Language::default(),
            immediate_mode: false,
        }
    }
}

/// Frames per second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize_repr, Deserialize_repr)]
#[repr(u8)]
pub enum Fps {
    Fps30 = 30,
    #[default]
    Fps60 = 60,
}

impl Fps {
    pub fn as_u32(self) -> u32 {
        match self {
            Fps::Fps30 => 30,
            Fps::Fps60 => 60,
        }
    }

    /// Frame rate as a GStreamer fraction (numerator, denominator).
    pub fn gst_fraction(self) -> (i32, i32) {
        (self.as_u32() as i32, 1)
    }
}

/// Upper bound for the output resolution. The source aspect ratio is kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize_repr, Deserialize_repr)]
#[repr(u16)]
pub enum ResolutionCap {
    P720 = 720,
    P1080 = 1080,
    P1440 = 1440,
    #[default]
    P2160 = 2160,
}

impl ResolutionCap {
    /// Maximum output dimensions `(width, height)` for this cap.
    pub fn bounds(self) -> (u32, u32) {
        match self {
            ResolutionCap::P720 => (1280, 720),
            ResolutionCap::P1080 => (1920, 1080),
            ResolutionCap::P1440 => (2560, 1440),
            ResolutionCap::P2160 => (3840, 2160),
        }
    }

    pub fn height(self) -> u32 {
        self.bounds().1
    }
}

/// Output color range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorRange {
    #[default]
    #[serde(rename = "limited")]
    Limited,
    #[serde(rename = "full")]
    Full,
}

impl ColorRange {
    pub fn as_gst_str(self) -> &'static str {
        match self {
            ColorRange::Limited => "limited",
            ColorRange::Full => "full",
        }
    }
}

/// How the video bitrate is chosen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BitrateMode {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "manual")]
    Manual,
}

/// Hardware or software encoder selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderId {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "x264")]
    X264,
    #[serde(rename = "va")]
    Va,
    #[serde(rename = "nv")]
    Nv,
    #[serde(rename = "vulkan")]
    Vulkan,
    #[serde(rename = "nvd3d11")]
    NvD3d11,
    #[serde(rename = "amf")]
    Amf,
    #[serde(rename = "qsv")]
    Qsv,
    #[serde(rename = "mf")]
    Mf,
}

impl EncoderId {
    /// GStreamer factory name, or `None` when the encoder is chosen
    /// automatically at recording start.
    pub fn factory(self) -> Option<&'static str> {
        match self {
            EncoderId::Auto => None,
            EncoderId::X264 => Some("x264enc"),
            EncoderId::Va => Some("vah264enc"),
            EncoderId::Nv => Some("nvh264enc"),
            EncoderId::Vulkan => Some("vulkanh264enc"),
            EncoderId::NvD3d11 => Some("nvd3d11h264enc"),
            EncoderId::Amf => Some("amfh264enc"),
            EncoderId::Qsv => Some("qsvh264enc"),
            EncoderId::Mf => Some("mfh264enc"),
        }
    }

    pub fn is_auto(self) -> bool {
        self == EncoderId::Auto
    }
}

/// Number of audio tracks in the output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize_repr, Deserialize_repr)]
#[repr(u8)]
pub enum TrackLayout {
    #[default]
    One = 1,
    Two = 2,
    Three = 3,
}

/// UI language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "ja")]
    Ja,
    #[serde(rename = "en")]
    En,
}

/// A single validation failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFieldError {
    pub field: String,
    pub message: String,
}

impl ConfigFieldError {
    fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

/// Configuration load/save failure.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config io: {0}")]
    Io(#[from] std::io::Error),
    #[error("config parse: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("config serialize: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("invalid config: {0:?}")]
    Invalid(Vec<ConfigFieldError>),
}

impl Config {
    /// Load and validate a configuration file.
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path)?;
        let config: Config = toml::from_str(&text)?;
        config.validate().map_err(ConfigError::Invalid)?;
        Ok(config)
    }

    /// Load a configuration file, falling back to defaults on any failure.
    ///
    /// A missing file is not an error. Parse and validation failures are
    /// returned alongside the defaults so the caller can log them.
    pub fn load_or_default(path: &Path) -> (Config, Option<ConfigError>) {
        match Self::load(path) {
            Ok(config) => (config, None),
            Err(ConfigError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                (Config::default(), None)
            }
            Err(err) => (Config::default(), Some(err)),
        }
    }

    /// Serialize the configuration to TOML.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Atomically write the configuration file.
    ///
    /// Parent directories are created as needed. The contents are written to a
    /// sibling temporary file, synced, and renamed over the destination so a
    /// crash cannot leave a partially written config behind.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let text = self.to_toml()?;
        let file_name = path.file_name().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "config path has no file name",
            )
        })?;
        // A fixed `<name>.tmp` lets two processes (or two saves in one process)
        // overwrite each other's partial file. Use a unique sibling instead.
        static TEMP_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = TEMP_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_file_name(format!(
            ".{}.{}.{}.tmp",
            file_name.to_string_lossy(),
            std::process::id(),
            sequence
        ));

        {
            use std::io::Write;

            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            if let Err(err) = file
                .write_all(text.as_bytes())
                .and_then(|()| file.sync_all())
            {
                let _ = std::fs::remove_file(&tmp);
                return Err(err.into());
            }
        }

        match std::fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(rename_err) => {
                // Windows refuses to rename over an existing file. Remove the
                // destination and retry once; report the original error when
                // there was nothing to replace.
                if path.exists() {
                    std::fs::remove_file(path)?;
                    std::fs::rename(&tmp, path)?;
                    Ok(())
                } else {
                    let _ = std::fs::remove_file(&tmp);
                    Err(rename_err.into())
                }
            }
        }
    }

    /// Validate all settings, returning every failure at once.
    pub fn validate(&self) -> Result<(), Vec<ConfigFieldError>> {
        let mut errors = Vec::new();

        if self.schema_version != SCHEMA_VERSION {
            errors.push(ConfigFieldError::new(
                "schema_version",
                format!(
                    "unsupported schema version {} (expected {SCHEMA_VERSION})",
                    self.schema_version
                ),
            ));
        }

        if self.output.bitrate_mode == BitrateMode::Manual
            && !(MIN_BITRATE_MBPS..=MAX_BITRATE_MBPS).contains(&self.output.bitrate_mbps)
        {
            errors.push(ConfigFieldError::new(
                "output.bitrate_mbps",
                format!(
                    "manual bitrate must be between {MIN_BITRATE_MBPS} and {MAX_BITRATE_MBPS} Mbps"
                ),
            ));
        }

        for (field, value) in [
            ("audio.vrchat_volume_db", self.audio.vrchat_volume_db),
            ("audio.mic_volume_db", self.audio.mic_volume_db),
        ] {
            if !(MIN_VOLUME_DB..=MAX_VOLUME_DB).contains(&value) {
                errors.push(ConfigFieldError::new(
                    field,
                    format!(
                        "volume must be between {MIN_VOLUME_DB} and {MAX_VOLUME_DB} dB (got {value})"
                    ),
                ));
            }
        }

        if !(MIN_DISK_THRESHOLD_GB..=MAX_DISK_THRESHOLD_GB).contains(&self.system.disk_threshold_gb)
        {
            errors.push(ConfigFieldError::new(
                "system.disk_threshold_gb",
                format!(
                    "disk threshold must be between {MIN_DISK_THRESHOLD_GB} and \
                     {MAX_DISK_THRESHOLD_GB} GB (got {})",
                    self.system.disk_threshold_gb
                ),
            ));
        }

        if self.osc.vrchat_input_port == 0 {
            errors.push(ConfigFieldError::new(
                "osc.vrchat_input_port",
                "port must be between 1 and 65535",
            ));
        }
        if self.osc.listen_port == 0 {
            errors.push(ConfigFieldError::new(
                "osc.listen_port",
                "port must be between 1 and 65535",
            ));
        }
        if self.osc.vrchat_input_port == self.osc.listen_port {
            errors.push(ConfigFieldError::new(
                "osc.listen_port",
                "send and listen ports must differ",
            ));
        }

        let parameters = [
            ("osc.record_param", &self.osc.record_param),
            ("osc.mic_param", &self.osc.mic_param),
            ("osc.vrchat_audio_param", &self.osc.vrchat_audio_param),
            (
                "osc.vrchat_audio_source_param",
                &self.osc.vrchat_audio_source_param,
            ),
            ("osc.immediate_mode_param", &self.osc.immediate_mode_param),
        ];

        for (index, (field, value)) in parameters.iter().enumerate() {
            if !is_valid_param_name(value) {
                errors.push(ConfigFieldError::new(
                    *field,
                    "parameter name must match [A-Za-z0-9_]+",
                ));
            }
            if parameters[..index]
                .iter()
                .any(|(_, previous)| *previous == *value)
            {
                errors.push(ConfigFieldError::new(
                    *field,
                    format!("parameter names must be unique (duplicate `{value}`)"),
                ));
            }
        }

        if let Err(err) = crate::filename::validate_template(&self.output.filename_template) {
            errors.push(ConfigFieldError::new(
                "output.filename_template",
                err.to_string(),
            ));
        }

        if self.output.dir.contains("..") {
            errors.push(ConfigFieldError::new(
                "output.dir",
                "output directory must not contain `..`",
            ));
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn is_valid_param_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn defaults_match_spec() {
        let c = Config::default();
        assert_eq!(c.schema_version, 1);
        assert_eq!(c.output.fps, Fps::Fps60);
        assert_eq!(c.output.resolution_cap, ResolutionCap::P2160);
        assert_eq!(c.output.color_range, ColorRange::Limited);
        assert_eq!(c.output.bitrate_mode, BitrateMode::Auto);
        assert_eq!(c.output.encoder, EncoderId::Auto);
        assert!(c.audio.vrchat_enabled);
        assert!(c.audio.mic_enabled);
        assert!(!c.audio.vrchat_system_audio);
        assert_eq!(c.audio.track_layout, TrackLayout::One);
        assert_eq!(c.audio.vrchat_volume_db, 0.0);
        assert_eq!(c.osc.vrchat_input_port, 9000);
        assert_eq!(c.osc.listen_port, 9001);
        assert_eq!(c.osc.vrchat_audio_source_param, "VRCStreamCam_SystemAudio");
        assert!(c.osc.enabled);
        assert_eq!(c.system.disk_threshold_gb, 5);
        assert!(!c.system.autostart);
        assert!(c.system.auto_update);
        assert_eq!(c.system.language, Language::Auto);
    }

    #[test]
    fn toml_roundtrip_preserves_values() {
        let mut c = Config::default();
        c.output.fps = Fps::Fps30;
        c.output.resolution_cap = ResolutionCap::P1080;
        c.audio.track_layout = TrackLayout::Three;
        c.osc.record_param = "MyRecord".into();
        c.osc.vrchat_audio_source_param = "MyAudioSource".into();
        c.osc.immediate_mode_param = "MyImmediateMode".into();
        c.system.immediate_mode = true;
        let text = c.to_toml().unwrap();
        let loaded: Config = toml::from_str(&text).unwrap();
        assert_eq!(loaded, c);
    }

    #[test]
    fn system_audio_setting_round_trips_and_defaults_to_app_only() {
        let default = Config::default();
        assert!(!default.audio.vrchat_system_audio);
        assert!(
            default
                .to_toml()
                .unwrap()
                .contains("vrchat_system_audio = false")
        );

        let mut c = Config::default();
        c.audio.vrchat_system_audio = true;
        let text = c.to_toml().unwrap();
        assert!(text.contains("vrchat_system_audio = true"), "{text}");

        let loaded: Config = toml::from_str(&text).unwrap();
        assert!(loaded.audio.vrchat_system_audio);
        assert_eq!(loaded, c);
        assert!(loaded.validate().is_ok());
    }

    #[test]
    fn missing_system_audio_key_keeps_the_app_only_default() {
        let text = Config::default()
            .to_toml()
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with("vrchat_system_audio"))
            .collect::<Vec<_>>()
            .join("\n");
        let loaded: Config = toml::from_str(&text).unwrap();

        assert!(!loaded.audio.vrchat_system_audio);
    }

    #[test]
    fn missing_audio_source_param_keeps_the_default() {
        let text = Config::default()
            .to_toml()
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with("vrchat_audio_source_param"))
            .collect::<Vec<_>>()
            .join("\n");
        let loaded: Config = toml::from_str(&text).unwrap();

        assert_eq!(
            loaded.osc.vrchat_audio_source_param,
            "VRCStreamCam_SystemAudio"
        );
        assert!(loaded.validate().is_ok());
    }

    #[test]
    fn duplicate_osc_parameter_names_are_rejected() {
        let mut c = Config::default();
        c.osc.vrchat_audio_source_param = c.osc.record_param.clone();

        let errors = c.validate().unwrap_err();
        assert!(
            errors.iter().any(|e| {
                e.field == "osc.vrchat_audio_source_param" && e.message.contains("must be unique")
            }),
            "{errors:?}"
        );
    }

    #[test]
    fn audio_source_param_defaults_and_validates() {
        let default = Config::default();
        assert_eq!(
            default.osc.vrchat_audio_source_param,
            "VRCStreamCam_SystemAudio"
        );
        assert!(default.validate().is_ok());

        let mut c = Config::default();
        c.osc.vrchat_audio_source_param = "not valid!".into();
        let errors = c.validate().unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.field == "osc.vrchat_audio_source_param"),
            "{errors:?}"
        );
    }

    #[test]
    fn immediate_mode_defaults_are_off() {
        let c = Config::default();
        assert!(!c.system.immediate_mode);
        assert_eq!(c.osc.immediate_mode_param, "VRCStreamCam_ImmediateMode");
    }

    #[test]
    fn immediate_mode_fields_are_serialized() {
        let text = Config::default().to_toml().unwrap();
        assert!(text.contains("immediate_mode = false"), "{text}");
        assert!(
            text.contains("immediate_mode_param = \"VRCStreamCam_ImmediateMode\""),
            "{text}"
        );
    }

    #[test]
    fn legacy_chatbox_key_is_ignored() {
        for value in ["true", "false"] {
            let text = Config::default()
                .to_toml()
                .unwrap()
                .replace("[osc]\n", &format!("[osc]\nchatbox = {value}\n"));
            let loaded: Config = toml::from_str(&text).unwrap();

            assert_eq!(loaded, Config::default(), "chatbox = {value}");
            assert!(loaded.validate().is_ok(), "chatbox = {value}");
        }
    }

    #[test]
    fn missing_immediate_mode_keys_keep_defaults() {
        let text = Config::default()
            .to_toml()
            .unwrap()
            .lines()
            .filter(|line| {
                !line.starts_with("immediate_mode ") && !line.starts_with("immediate_mode_param")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let loaded: Config = toml::from_str(&text).unwrap();

        assert!(!loaded.system.immediate_mode);
        assert_eq!(
            loaded.osc.immediate_mode_param,
            "VRCStreamCam_ImmediateMode"
        );
        assert!(loaded.validate().is_ok());
    }

    #[test]
    fn duplicate_immediate_mode_param_is_rejected() {
        let base = Config::default();
        let existing = [
            base.osc.record_param,
            base.osc.mic_param,
            base.osc.vrchat_audio_param,
            base.osc.vrchat_audio_source_param,
        ];
        for value in existing {
            let mut c = Config::default();
            c.osc.immediate_mode_param = value.clone();
            let errors = c.validate().unwrap_err();
            assert!(
                errors.iter().any(|e| {
                    e.field == "osc.immediate_mode_param" && e.message.contains("must be unique")
                }),
                "duplicate `{value}`: {errors:?}"
            );
        }
    }

    #[test]
    fn immediate_mode_param_defaults_and_validates() {
        let default = Config::default();
        assert_eq!(
            default.osc.immediate_mode_param,
            "VRCStreamCam_ImmediateMode"
        );
        assert!(default.validate().is_ok());

        let mut c = Config::default();
        c.osc.immediate_mode_param = "not valid!".into();
        let errors = c.validate().unwrap_err();
        assert!(
            errors.iter().any(|e| e.field == "osc.immediate_mode_param"),
            "{errors:?}"
        );
    }

    #[test]
    fn existing_parameter_defaults_remain_valid() {
        let c = Config::default();
        for param in [
            &c.osc.record_param,
            &c.osc.mic_param,
            &c.osc.vrchat_audio_param,
            &c.osc.vrchat_audio_source_param,
        ] {
            assert!(is_valid_param_name(param), "{param}");
        }
        assert!(c.validate().is_ok());
    }

    #[test]
    fn numeric_enums_serialize_as_bare_integers() {
        let text = Config::default().to_toml().unwrap();
        assert!(text.contains("fps = 60"), "{text}");
        assert!(text.contains("resolution_cap = 2160"), "{text}");
        assert!(text.contains("track_layout = 1"), "{text}");

        let mut c = Config::default();
        c.output.fps = Fps::Fps30;
        c.output.resolution_cap = ResolutionCap::P1080;
        c.audio.track_layout = TrackLayout::Two;
        let text = c.to_toml().unwrap();
        assert!(text.contains("fps = 30"), "{text}");
        assert!(text.contains("resolution_cap = 1080"), "{text}");
        assert!(text.contains("track_layout = 2"), "{text}");
    }

    #[test]
    fn invalid_values_are_rejected() {
        let mut c = Config::default();
        c.osc.listen_port = 9000;
        c.output.filename_template = "../escape.mp4".into();
        c.audio.vrchat_volume_db = 99.0;
        c.system.disk_threshold_gb = 0;
        let errors = c.validate().unwrap_err();
        assert!(errors.iter().any(|e| e.field == "osc.listen_port"));
        assert!(errors.iter().any(|e| e.field == "output.filename_template"));
        assert!(errors.iter().any(|e| e.field == "audio.vrchat_volume_db"));
        assert!(errors.iter().any(|e| e.field == "system.disk_threshold_gb"));
    }

    #[test]
    fn missing_file_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, err) = Config::load_or_default(&dir.path().join("config.toml"));
        assert!(err.is_none());
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn save_creates_parent_and_is_reloadable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        let c = Config::default();
        c.save_atomic(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("schema_version = 1")
        );
        assert!(
            fs::read_dir(path.parent().unwrap())
                .unwrap()
                .all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")),
            "a successful save must not leave a temporary file behind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_saves_use_unique_temporary_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| Config::default().save_atomic(&path).unwrap());
            }
        });

        assert_eq!(Config::load(&path).unwrap(), Config::default());
        assert!(
            fs::read_dir(dir.path()).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")),
            "concurrent saves must not collide on a fixed temp name"
        );
    }
}

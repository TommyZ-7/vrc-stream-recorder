// SPDX-License-Identifier: GPL-3.0-or-later

//! Immutable recording plan.
//!
//! A [`RecordingPlan`] is a snapshot of the configuration taken when recording
//! starts. It is built with [`RecordingPlan::from_config`] before the source
//! size is known and completed with [`RecordingPlan::with_source_size`] once
//! the video input has been probed. Keeping it immutable makes it safe to
//! share with the engine and the UI snapshot.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::bitrate::{auto_bitrate_kbps, output_dimensions};
use crate::config::{
    AudioConfig, BitrateMode, ColorRange, Config, DEFAULT_FILENAME_TEMPLATE, EncoderId, Fps,
    ResolutionCap, TrackLayout,
};

/// Audio settings captured for one recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioPlan {
    pub vrchat_enabled: bool,
    pub mic_enabled: bool,
    pub vrchat_system_audio: bool,
    pub vrchat_source: String,
    pub mic_source: String,
    pub vrchat_volume_db: f32,
    pub mic_volume_db: f32,
    pub track_layout: TrackLayout,
}

impl AudioPlan {
    fn from_config(config: &AudioConfig) -> AudioPlan {
        AudioPlan {
            vrchat_enabled: config.vrchat_enabled,
            mic_enabled: config.mic_enabled,
            vrchat_system_audio: config.vrchat_system_audio,
            vrchat_source: config.vrchat_source.clone(),
            mic_source: config.mic_source.clone(),
            vrchat_volume_db: config.vrchat_volume_db,
            mic_volume_db: config.mic_volume_db,
            track_layout: config.track_layout,
        }
    }
}

/// Everything the pipeline needs to record one file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingPlan {
    pub output_dir: PathBuf,
    pub filename_template: String,
    pub fps: Fps,
    pub resolution_cap: ResolutionCap,
    pub color_range: ColorRange,
    pub bitrate_kbps: u32,
    pub encoder: EncoderId,
    pub audio: AudioPlan,
    pub started_at: DateTime<Local>,
    pub output_width: u32,
    pub output_height: u32,
    /// Internal: decides whether [`RecordingPlan::with_source_size`] recomputes
    /// the bitrate. Needed because the plan does not expose the raw Mbps value.
    bitrate_mode: BitrateMode,
}

impl RecordingPlan {
    /// Snapshot `config` for a recording that starts at `started_at`.
    ///
    /// An empty `config.output.dir` resolves to `default_output_dir`. The
    /// filename template is validated here; an invalid one (which
    /// [`Config::validate`] should have rejected earlier) falls back to
    /// [`DEFAULT_FILENAME_TEMPLATE`] rather than failing the start. The output
    /// dimensions stay `0x0` until [`RecordingPlan::with_source_size`] runs.
    pub fn from_config(
        config: &Config,
        started_at: DateTime<Local>,
        default_output_dir: &Path,
    ) -> RecordingPlan {
        let output_dir = if config.output.dir.is_empty() {
            default_output_dir.to_path_buf()
        } else {
            PathBuf::from(&config.output.dir)
        };

        let filename_template =
            if crate::filename::validate_template(&config.output.filename_template).is_ok() {
                config.output.filename_template.clone()
            } else {
                DEFAULT_FILENAME_TEMPLATE.to_string()
            };

        let bitrate_kbps = match config.output.bitrate_mode {
            BitrateMode::Auto => auto_bitrate_kbps(
                config.output.resolution_cap.height(),
                config.output.fps.as_u32(),
            ),
            BitrateMode::Manual => (config.output.bitrate_mbps * 1000.0).round() as u32,
        };

        RecordingPlan {
            output_dir,
            filename_template,
            fps: config.output.fps,
            resolution_cap: config.output.resolution_cap,
            color_range: config.output.color_range,
            bitrate_kbps,
            encoder: config.output.encoder,
            audio: AudioPlan::from_config(&config.audio),
            started_at,
            output_width: 0,
            output_height: 0,
            bitrate_mode: config.output.bitrate_mode,
        }
    }

    /// Complete the plan with the probed source size.
    ///
    /// The output is scaled into the configured [`ResolutionCap`] preserving
    /// the aspect ratio. In automatic mode the bitrate is recomputed from the
    /// actual output height and frame rate; a manual bitrate is left alone.
    pub fn with_source_size(mut self, src_w: u32, src_h: u32) -> RecordingPlan {
        let (width, height) = output_dimensions(src_w, src_h, self.resolution_cap);
        self.output_width = width;
        self.output_height = height;
        if self.bitrate_mode == BitrateMode::Auto {
            self.bitrate_kbps = auto_bitrate_kbps(height, self.fps.as_u32());
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        BitrateMode, ColorRange, Config, EncoderId, Fps, ResolutionCap, TrackLayout,
    };
    use std::path::Path;

    #[test]
    fn plan_uses_cap_bitrate_before_source_size() {
        let plan = RecordingPlan::from_config(
            &Config::default(),
            chrono::Local::now(),
            std::path::Path::new("/tmp"),
        );
        assert_eq!(plan.output_width, 0);
        assert_eq!(plan.output_height, 0);
        assert_eq!(plan.bitrate_kbps, 40_000);
    }

    #[test]
    fn plan_applies_actual_source_size_and_auto_bitrate() {
        let plan = RecordingPlan::from_config(
            &Config::default(),
            chrono::Local::now(),
            std::path::Path::new("/tmp"),
        )
        .with_source_size(1920, 1080);
        assert_eq!((plan.output_width, plan.output_height), (1920, 1080));
        assert_eq!(plan.bitrate_kbps, 10_000);
    }

    #[test]
    fn manual_bitrate_overrides_auto() {
        let mut cfg = Config::default();
        cfg.output.bitrate_mode = crate::config::BitrateMode::Manual;
        cfg.output.bitrate_mbps = 25.0;
        let plan =
            RecordingPlan::from_config(&cfg, chrono::Local::now(), std::path::Path::new("/tmp"))
                .with_source_size(1280, 720);
        assert_eq!(plan.bitrate_kbps, 25_000);
    }

    #[test]
    fn manual_bitrate_rounds_mbps_to_kbps() {
        let mut cfg = Config::default();
        cfg.output.bitrate_mode = BitrateMode::Manual;
        cfg.output.bitrate_mbps = 25.5;
        let plan = RecordingPlan::from_config(&cfg, chrono::Local::now(), Path::new("/tmp"));
        assert_eq!(plan.bitrate_kbps, 25_500);
    }

    #[test]
    fn output_dir_falls_back_to_the_default() {
        let plan = RecordingPlan::from_config(
            &Config::default(),
            chrono::Local::now(),
            Path::new("/tmp/default"),
        );
        assert_eq!(plan.output_dir, Path::new("/tmp/default"));
    }

    #[test]
    fn configured_output_dir_wins_over_the_default() {
        let mut cfg = Config::default();
        cfg.output.dir = "/recordings".into();
        let plan =
            RecordingPlan::from_config(&cfg, chrono::Local::now(), Path::new("/tmp/default"));
        assert_eq!(plan.output_dir, Path::new("/recordings"));
    }

    #[test]
    fn invalid_filename_template_falls_back_to_the_default() {
        let mut cfg = Config::default();
        cfg.output.filename_template = "../escape.mp4".into();
        let plan = RecordingPlan::from_config(&cfg, chrono::Local::now(), Path::new("/tmp"));
        assert_eq!(
            plan.filename_template,
            crate::config::DEFAULT_FILENAME_TEMPLATE
        );
    }

    #[test]
    fn plan_snapshots_the_configuration() {
        let mut cfg = Config::default();
        cfg.output.filename_template = "clip_%Y%m%d.mp4".into();
        cfg.output.fps = Fps::Fps30;
        cfg.output.resolution_cap = ResolutionCap::P1080;
        cfg.output.color_range = ColorRange::Full;
        cfg.output.encoder = EncoderId::Va;
        cfg.audio.vrchat_enabled = false;
        cfg.audio.mic_enabled = true;
        cfg.audio.vrchat_system_audio = true;
        cfg.audio.vrchat_source = "app:VRChat".into();
        cfg.audio.mic_source = "mic:1".into();
        cfg.audio.vrchat_volume_db = -6.0;
        cfg.audio.mic_volume_db = 3.0;
        cfg.audio.track_layout = TrackLayout::Two;

        let started_at = chrono::Local::now();
        let plan = RecordingPlan::from_config(&cfg, started_at, Path::new("/tmp"));

        assert_eq!(plan.filename_template, "clip_%Y%m%d.mp4");
        assert_eq!(plan.fps, Fps::Fps30);
        assert_eq!(plan.resolution_cap, ResolutionCap::P1080);
        assert_eq!(plan.color_range, ColorRange::Full);
        assert_eq!(plan.encoder, EncoderId::Va);
        assert_eq!(plan.started_at, started_at);
        assert!(!plan.audio.vrchat_enabled);
        assert!(plan.audio.mic_enabled);
        assert!(plan.audio.vrchat_system_audio);
        assert_eq!(plan.audio.vrchat_source, "app:VRChat");
        assert_eq!(plan.audio.mic_source, "mic:1");
        assert_eq!(plan.audio.vrchat_volume_db, -6.0);
        assert_eq!(plan.audio.mic_volume_db, 3.0);
        assert_eq!(plan.audio.track_layout, TrackLayout::Two);
        assert_eq!(plan.bitrate_kbps, 6_000);
    }

    #[test]
    fn source_size_is_scaled_into_the_cap() {
        let mut cfg = Config::default();
        cfg.output.resolution_cap = ResolutionCap::P1080;
        let plan = RecordingPlan::from_config(&cfg, chrono::Local::now(), Path::new("/tmp"))
            .with_source_size(3840, 2160);
        assert_eq!((plan.output_width, plan.output_height), (1920, 1080));
        assert_eq!(plan.bitrate_kbps, 10_000);
    }

    #[test]
    fn source_size_never_upscales() {
        let plan =
            RecordingPlan::from_config(&Config::default(), chrono::Local::now(), Path::new("/tmp"))
                .with_source_size(1280, 720);
        assert_eq!((plan.output_width, plan.output_height), (1280, 720));
        assert_eq!(plan.bitrate_kbps, 6_000);
    }
}

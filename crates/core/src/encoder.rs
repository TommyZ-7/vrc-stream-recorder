// SPDX-License-Identifier: GPL-3.0-or-later

//! H.264 encoder specifications and platform-aware candidate selection.
//!
//! [`ENCODERS`] is the single source of truth for how each supported GStreamer
//! encoder is configured: bitrate property and unit, keyframe or GOP property,
//! hardware/zero-copy capabilities, and the platform it runs on. Encoders are
//! kept in preference order so [`candidates`] can return them as an ordered
//! fallback list.

use crate::config::EncoderId;

/// Platform an encoder factory is available on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Windows,
    /// Available on every supported platform.
    All,
}

/// Unit of an encoder's bitrate property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitrateUnit {
    /// Kilobits per second.
    Kbps,
    /// Bits per second.
    Bps,
}

/// Static description of a GStreamer H.264 encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSpec {
    /// Stable identifier used in the configuration file.
    pub id: EncoderId,
    /// GStreamer element factory name.
    pub factory: &'static str,
    /// Property that sets the target bitrate.
    pub bitrate_property: &'static str,
    /// Unit expected by `bitrate_property`.
    pub bitrate_unit: BitrateUnit,
    /// Property that sets the keyframe interval, when the encoder uses one.
    pub keyframe_property: Option<&'static str>,
    /// Property that sets the GOP size, when the encoder uses one.
    pub gop_property: Option<&'static str>,
    /// Property selecting the rate-control mode, when the encoder needs it to
    /// honor the target bitrate instead of its constant-quality default.
    pub rate_control_property: Option<&'static str>,
    /// Value for [`Self::rate_control_property`] that enables VBR/bitrate
    /// targeting.
    pub rate_control_value: Option<&'static str>,
    /// Whether [`Self::rate_control_property`] must exist.
    ///
    /// Hardware encoders whose default rate-control mode does not honor the
    /// target bitrate set this to `true`; a missing property fails the encoder
    /// instead of silently recording at a constant quality. Encoders whose
    /// factory default already targets the bitrate (NVENC, QSV, Media
    /// Foundation) leave it `false` so an unavailable property is harmless.
    pub rate_control_required: bool,
    /// Property that sets the maximum number of B-frames, when exposed.
    pub bframes_property: Option<&'static str>,
    /// Whether the encoder is hardware accelerated.
    pub hardware: bool,
    /// Whether the encoder can consume GPU buffers without a download.
    pub zero_copy: bool,
    /// Platform the factory is available on.
    pub platform: Platform,
}

/// Supported encoders in preference order.
pub const ENCODERS: &[EncoderSpec] = &[
    EncoderSpec {
        id: EncoderId::NvD3d11,
        factory: "nvd3d11h264enc",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: None,
        gop_property: Some("gop-size"),
        rate_control_property: Some("rc-mode"),
        rate_control_value: Some("vbr"),
        // NVENC's `default` rc-mode maps to VBR, so a missing property is safe.
        // Older GStreamer/nvcodec runtimes do not expose `rc-mode` on
        // nvd3d11h264enc; the encoder still probes and records with its
        // default VBR mode. Keeping this optional avoids rejecting a working
        // encoder on those runtimes.
        rate_control_required: false,
        bframes_property: Some("bframes"),
        hardware: true,
        zero_copy: true,
        platform: Platform::Windows,
    },
    EncoderSpec {
        id: EncoderId::Amf,
        factory: "amfh264enc",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: None,
        gop_property: Some("gop-size"),
        rate_control_property: Some("rate-control"),
        rate_control_value: Some("vbr"),
        // AMF's default rate-control method depends on `usage`; require the
        // property so the VBR bitrate target is never silently ignored.
        rate_control_required: true,
        bframes_property: Some("max-b-frames"),
        hardware: true,
        zero_copy: true,
        platform: Platform::Windows,
    },
    EncoderSpec {
        id: EncoderId::Qsv,
        factory: "qsvh264enc",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: None,
        gop_property: Some("gop-size"),
        rate_control_property: Some("rate-control"),
        rate_control_value: Some("vbr"),
        // QSV defaults to VBR.
        rate_control_required: false,
        bframes_property: Some("b-frames"),
        hardware: true,
        zero_copy: true,
        platform: Platform::Windows,
    },
    EncoderSpec {
        id: EncoderId::Mf,
        factory: "mfh264enc",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: None,
        gop_property: Some("gop-size"),
        rate_control_property: Some("rc-mode"),
        rate_control_value: Some("uvbr"),
        // Media Foundation's default is unconstrained VBR.
        rate_control_required: false,
        bframes_property: Some("bframes"),
        hardware: true,
        zero_copy: true,
        platform: Platform::Windows,
    },
    EncoderSpec {
        id: EncoderId::Va,
        factory: "vah264enc",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: Some("key-int-max"),
        gop_property: None,
        rate_control_property: Some("rate-control"),
        rate_control_value: Some("vbr"),
        rate_control_required: false,
        bframes_property: None,
        hardware: true,
        zero_copy: true,
        platform: Platform::Linux,
    },
    EncoderSpec {
        id: EncoderId::Nv,
        factory: "nvh264enc",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: None,
        gop_property: Some("gop-size"),
        rate_control_property: Some("rc-mode"),
        rate_control_value: Some("vbr"),
        rate_control_required: false,
        bframes_property: None,
        hardware: true,
        zero_copy: false,
        platform: Platform::Linux,
    },
    EncoderSpec {
        id: EncoderId::Vulkan,
        factory: "vulkanh264enc",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: Some("idr-period"),
        gop_property: None,
        rate_control_property: Some("rate-control"),
        rate_control_value: Some("vbr"),
        rate_control_required: false,
        bframes_property: None,
        hardware: true,
        zero_copy: true,
        platform: Platform::Linux,
    },
    EncoderSpec {
        id: EncoderId::X264,
        factory: "x264enc",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: Some("key-int-max"),
        gop_property: None,
        rate_control_property: None,
        rate_control_value: None,
        rate_control_required: false,
        bframes_property: Some("bframes"),
        hardware: false,
        zero_copy: false,
        platform: Platform::All,
    },
];

/// Encoders for `platform` whose factory satisfies `available`, in table order.
///
/// Specs marked [`Platform::All`] are candidates on every platform. The
/// returned list doubles as the fallback order used at recording start.
pub fn candidates(
    platform: Platform,
    available: impl Fn(&str) -> bool,
) -> Vec<&'static EncoderSpec> {
    ENCODERS
        .iter()
        .filter(|spec| spec.platform == platform || spec.platform == Platform::All)
        .filter(|spec| available(spec.factory))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_candidate_order_is_va_nv_vulkan_x264() {
        let ids: Vec<_> = candidates(Platform::Linux, |_| true)
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(
            ids,
            vec![
                EncoderId::Va,
                EncoderId::Nv,
                EncoderId::Vulkan,
                EncoderId::X264
            ]
        );
    }

    #[test]
    fn windows_candidate_order_is_nvd3d11_amf_qsv_mf_x264() {
        let ids: Vec<_> = candidates(Platform::Windows, |_| true)
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(
            ids,
            vec![
                EncoderId::NvD3d11,
                EncoderId::Amf,
                EncoderId::Qsv,
                EncoderId::Mf,
                EncoderId::X264
            ]
        );
    }

    #[test]
    fn missing_factories_are_filtered() {
        let ids: Vec<_> = candidates(Platform::Linux, |f| f == "x264enc")
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, vec![EncoderId::X264]);
    }

    #[test]
    fn encoder_specs_have_kbps_units() {
        for spec in ENCODERS {
            assert_eq!(spec.bitrate_unit, BitrateUnit::Kbps, "{}", spec.factory);
            assert!(!spec.bitrate_property.is_empty());
        }
    }

    #[test]
    fn table_rows_match_requirements() {
        let rows: Vec<_> = ENCODERS
            .iter()
            .map(|s| {
                (
                    s.id,
                    s.factory,
                    s.bitrate_property,
                    s.keyframe_property,
                    s.gop_property,
                    s.rate_control_property,
                    s.rate_control_value,
                    s.rate_control_required,
                    s.bframes_property,
                    s.platform,
                    s.hardware,
                    s.zero_copy,
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    EncoderId::NvD3d11,
                    "nvd3d11h264enc",
                    "bitrate",
                    None,
                    Some("gop-size"),
                    Some("rc-mode"),
                    Some("vbr"),
                    false,
                    Some("bframes"),
                    Platform::Windows,
                    true,
                    true
                ),
                (
                    EncoderId::Amf,
                    "amfh264enc",
                    "bitrate",
                    None,
                    Some("gop-size"),
                    Some("rate-control"),
                    Some("vbr"),
                    true,
                    Some("max-b-frames"),
                    Platform::Windows,
                    true,
                    true
                ),
                (
                    EncoderId::Qsv,
                    "qsvh264enc",
                    "bitrate",
                    None,
                    Some("gop-size"),
                    Some("rate-control"),
                    Some("vbr"),
                    false,
                    Some("b-frames"),
                    Platform::Windows,
                    true,
                    true
                ),
                (
                    EncoderId::Mf,
                    "mfh264enc",
                    "bitrate",
                    None,
                    Some("gop-size"),
                    Some("rc-mode"),
                    Some("uvbr"),
                    false,
                    Some("bframes"),
                    Platform::Windows,
                    true,
                    true
                ),
                (
                    EncoderId::Va,
                    "vah264enc",
                    "bitrate",
                    Some("key-int-max"),
                    None,
                    Some("rate-control"),
                    Some("vbr"),
                    false,
                    None,
                    Platform::Linux,
                    true,
                    true
                ),
                (
                    EncoderId::Nv,
                    "nvh264enc",
                    "bitrate",
                    None,
                    Some("gop-size"),
                    Some("rc-mode"),
                    Some("vbr"),
                    false,
                    None,
                    Platform::Linux,
                    true,
                    false
                ),
                (
                    EncoderId::Vulkan,
                    "vulkanh264enc",
                    "bitrate",
                    Some("idr-period"),
                    None,
                    Some("rate-control"),
                    Some("vbr"),
                    false,
                    None,
                    Platform::Linux,
                    true,
                    true
                ),
                (
                    EncoderId::X264,
                    "x264enc",
                    "bitrate",
                    Some("key-int-max"),
                    None,
                    None,
                    None,
                    false,
                    Some("bframes"),
                    Platform::All,
                    false,
                    false
                ),
            ]
        );
    }

    #[test]
    fn nvd3d11_rc_mode_stays_optional_for_older_runtimes() {
        let spec = ENCODERS
            .iter()
            .find(|spec| spec.id == EncoderId::NvD3d11)
            .expect("nvd3d11h264enc row");
        assert_eq!(spec.rate_control_property, Some("rc-mode"));
        assert!(
            !spec.rate_control_required,
            "a runtime without nvd3d11h264enc.rc-mode must still be a candidate"
        );
    }

    #[test]
    fn windows_hardware_specs_target_bitrate_and_disable_b_frames() {
        for spec in ENCODERS
            .iter()
            .filter(|spec| spec.platform == Platform::Windows)
        {
            assert!(
                spec.rate_control_property.is_some() && spec.rate_control_value.is_some(),
                "{} must select a bitrate-targeting rate-control mode",
                spec.factory
            );
            assert!(
                spec.bframes_property.is_some(),
                "{} must disable B-frames for low latency",
                spec.factory
            );
            assert!(spec.gop_property.is_some(), "{}", spec.factory);
        }
    }

    #[test]
    fn filtering_preserves_table_order() {
        let ids: Vec<_> = candidates(Platform::Windows, |f| {
            f == "x264enc" || f == "amfh264enc" || f == "mfh264enc"
        })
        .iter()
        .map(|s| s.id)
        .collect();
        assert_eq!(ids, vec![EncoderId::Amf, EncoderId::Mf, EncoderId::X264]);
    }

    #[test]
    fn no_available_factory_returns_empty() {
        assert!(candidates(Platform::Linux, |_| false).is_empty());
        assert!(candidates(Platform::Windows, |_| false).is_empty());
    }

    #[test]
    fn platform_all_encoders_appear_on_both_platforms() {
        for platform in [Platform::Linux, Platform::Windows] {
            let ids: Vec<_> = candidates(platform, |_| true)
                .iter()
                .map(|s| s.id)
                .collect();
            assert!(ids.contains(&EncoderId::X264), "{platform:?}");
        }
    }
}

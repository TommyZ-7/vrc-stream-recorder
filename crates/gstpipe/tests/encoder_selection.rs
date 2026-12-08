// SPDX-License-Identifier: GPL-3.0-or-later

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::{Config, EncoderId, OutputConfig};
use vrc_core::encoder::{BitrateUnit, ENCODERS, EncoderSpec, Platform};
use vrc_core::error::StartError;
use vrc_core::plan::RecordingPlan;
use vrc_gstpipe::encoder::{
    apply_encoder_properties, probe_encoder, resolve_encoder, resolve_encoders,
};
use vrc_platform::VideoInputInfo;
use vrc_test_support::element;

fn input_info(zero_copy: bool) -> VideoInputInfo {
    VideoInputInfo {
        width: 1280,
        height: 720,
        format: "BGRA".into(),
        node_id: None,
        zero_copy,
    }
}

fn plan_1080p60() -> RecordingPlan {
    let cfg = Config::default();
    RecordingPlan::from_config(&cfg, chrono::Local::now(), std::path::Path::new("/tmp"))
        .with_source_size(1920, 1080)
}

#[test]
fn manual_x264_is_selected_exactly() {
    vrc_gstpipe::init().unwrap();
    let cfg = OutputConfig {
        encoder: EncoderId::X264,
        ..OutputConfig::default()
    };
    let info = input_info(false);
    let r = resolve_encoder(&cfg, &info, Platform::Linux).unwrap();
    assert_eq!(r.spec.factory, "x264enc");
    assert!(!r.zero_copy);
}

#[test]
fn manual_unavailable_encoder_fails_without_fallback() {
    vrc_gstpipe::init().unwrap();
    let cfg = OutputConfig {
        encoder: EncoderId::Amf, // Windows-only on Linux
        ..OutputConfig::default()
    };
    let info = input_info(false);
    let error = resolve_encoder(&cfg, &info, Platform::Linux).unwrap_err();
    assert!(matches!(error, StartError::EncoderUnavailable(_)));
    assert!(error.detail().contains("Amf"));
}

#[test]
fn x264_properties_use_kbps_and_two_second_gop() {
    vrc_gstpipe::init().unwrap();
    let spec = ENCODERS.iter().find(|e| e.factory == "x264enc").unwrap();
    let el = element("x264enc", &[]);
    let plan = plan_1080p60();
    apply_encoder_properties(&el, spec, &plan).unwrap();
    assert_eq!(el.property::<u32>("bitrate"), 10_000);
    assert_eq!(el.property::<u32>("key-int-max"), 120);
    assert_eq!(el.property::<u32>("bframes"), 0);
    assert_eq!(el.property::<i32>("rc-lookahead"), 0);
}

#[test]
fn auto_selection_prefers_va_when_available() {
    vrc_gstpipe::init().unwrap();
    let cfg = OutputConfig::default();
    let info = input_info(true);
    let results = resolve_encoders(&cfg, &info, Platform::Linux);

    let has_va = results.iter().any(|r| r.spec.factory == "vah264enc");
    let has_x264 = results.iter().any(|r| r.spec.factory == "x264enc");
    if !has_va && !has_x264 {
        // Neither hardware VA nor software x264 could be probed here.
        return;
    }

    if has_va {
        assert_eq!(results[0].spec.factory, "vah264enc");
        assert!(results[0].zero_copy);
    }
    assert!(has_x264);
}

#[test]
fn va_properties_enable_vbr_and_full_target() {
    vrc_gstpipe::init().unwrap();
    if gst::ElementFactory::find("vah264enc").is_none() {
        return;
    }
    let spec = ENCODERS.iter().find(|e| e.factory == "vah264enc").unwrap();
    let el = element("vah264enc", &[]);
    if el.find_property("rate-control").is_none() || el.find_property("target-percentage").is_none()
    {
        return;
    }

    let plan = plan_1080p60();
    apply_encoder_properties(&el, spec, &plan).unwrap();
    assert_eq!(el.property::<u32>("bitrate"), 10_000);
    assert_eq!(el.property::<u32>("key-int-max"), 120);
    assert_eq!(el.property::<u32>("target-percentage"), 100);

    // GLib renders the enum's display name; older versions may return the nick.
    let rate_control = el
        .property_value("rate-control")
        .transform::<String>()
        .expect("rate-control should be readable as a string")
        .get::<String>()
        .unwrap();
    assert!(
        rate_control == "vbr" || rate_control == "Variable Bitrate",
        "unexpected rate-control: {rate_control}"
    );
}

#[test]
fn vulkan_properties_enable_vbr_before_bitrate() {
    vrc_gstpipe::init().unwrap();
    if gst::ElementFactory::find("vulkanh264enc").is_none() {
        return;
    }
    let spec = ENCODERS
        .iter()
        .find(|e| e.factory == "vulkanh264enc")
        .unwrap();
    let el = element("vulkanh264enc", &[]);
    if el.find_property("rate-control").is_none() {
        return;
    }

    let plan = plan_1080p60();
    apply_encoder_properties(&el, spec, &plan).unwrap();
    assert_eq!(el.property::<u32>("bitrate"), 10_000);
    assert_eq!(el.property::<u32>("idr-period"), 120);

    let rate_control = el
        .property_value("rate-control")
        .transform::<String>()
        .expect("rate-control should be readable as a string")
        .get::<String>()
        .unwrap();
    assert!(
        rate_control == "vbr" || rate_control == "Variable bitrate",
        "vulkanh264enc must use VBR so bitrate is honored, got {rate_control}"
    );
}

#[test]
fn nvenc_properties_enable_vbr_before_bitrate() {
    vrc_gstpipe::init().unwrap();
    if gst::ElementFactory::find("nvh264enc").is_none() {
        return;
    }
    let spec = ENCODERS.iter().find(|e| e.factory == "nvh264enc").unwrap();
    let el = element("nvh264enc", &[]);
    if el.find_property("rc-mode").is_none() {
        return;
    }

    let plan = plan_1080p60();
    apply_encoder_properties(&el, spec, &plan).unwrap();
    assert_eq!(el.property::<u32>("bitrate"), 10_000);
    assert_eq!(el.property::<i32>("gop-size"), 120);

    let rc_mode = el
        .property_value("rc-mode")
        .transform::<String>()
        .expect("rc-mode should be readable as a string")
        .get::<String>()
        .unwrap();
    assert!(
        rc_mode == "vbr" || rc_mode == "Variable Bit Rate",
        "nvh264enc must use VBR so bitrate is honored, got {rc_mode}"
    );
}

#[test]
fn probe_failure_is_encoder_init_failed() {
    vrc_gstpipe::init().unwrap();
    static FAKE_SPEC: EncoderSpec = EncoderSpec {
        id: EncoderId::X264,
        factory: "definitely-not-a-gst-element",
        bitrate_property: "bitrate",
        bitrate_unit: BitrateUnit::Kbps,
        keyframe_property: Some("key-int-max"),
        gop_property: None,
        rate_control_property: None,
        rate_control_value: None,
        rate_control_required: false,
        bframes_property: None,
        hardware: false,
        zero_copy: false,
        platform: Platform::All,
    };

    let error = probe_encoder(&FAKE_SPEC, &input_info(false)).unwrap_err();
    assert!(matches!(
        error,
        StartError::EncoderUnavailable(ref name) if name == "definitely-not-a-gst-element"
    ));
}

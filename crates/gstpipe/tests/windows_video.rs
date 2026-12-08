// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows D3D11 video-chain tests.
//!
//! The hardware tests are ignored by default: they need an AMD GPU plus a
//! `spout2-test-sender` publishing `VRCSender1`. The compile and property tests
//! are CI-safe and do not need a sender or a GPU.

#![cfg(windows)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::{ColorRange, Config, EncoderId, Fps, ResolutionCap};
use vrc_core::encoder::{ENCODERS, Platform};
use vrc_core::plan::RecordingPlan;
use vrc_gstpipe::encoder::resolve_encoder;
use vrc_gstpipe::video::build_video_chain;
use vrc_platform::VideoInputInfo;
use vrc_test_support::{element, ffprobe_json};

/// CI-safe check that the Windows encoder table keeps its hardware entries and
/// the x264 fallback. No GStreamer initialization or GPU access.
#[test]
fn windows_encoder_table_has_hardware_and_cpu_fallbacks() {
    let factories: Vec<_> = ENCODERS
        .iter()
        .filter(|spec| matches!(spec.platform, Platform::Windows | Platform::All))
        .map(|spec| spec.factory)
        .collect();

    assert!(factories.contains(&"nvd3d11h264enc"));
    assert!(factories.contains(&"amfh264enc"));
    assert!(factories.contains(&"qsvh264enc"));
    assert!(factories.contains(&"mfh264enc"));
    assert!(factories.contains(&"x264enc"));
}

/// The plan frame rate reaches `spout2src.framerate` before the source starts.
///
/// This only creates and links the chain; it never starts a pipeline, so no
/// Spout sender is required. The test is a no-op when the test runner has not
/// exposed the `spout2src` plugin.
#[test]
fn spout_source_framerate_follows_the_plan() {
    vrc_gstpipe::init().unwrap();
    if gst::ElementFactory::find("spout2src").is_none() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.output.fps = Fps::Fps30;
    config.output.resolution_cap = ResolutionCap::P1080;
    let plan = RecordingPlan::from_config(&config, chrono::Local::now(), dir.path())
        .with_source_size(1920, 1080);
    let encoder = ENCODERS
        .iter()
        .find(|spec| spec.id == EncoderId::X264)
        .unwrap();

    let src = gst::ElementFactory::make("spout2src")
        .property("sender-name", "VRCSender1")
        .build()
        .unwrap();
    let configured = src.clone();

    // Linking needs the d3d11 download path and may fail on a runner without
    // the D3D11 plugin; the framerate property is set before conversion.
    let _ = build_video_chain(src, &plan, encoder, Platform::Windows);
    assert_eq!(configured.property::<u32>("framerate"), 30);
}

/// End-to-end AMD acceptance test at 60 fps.
///
/// Run on the AMD Windows machine with `spout2-test-sender` publishing
/// `VRCSender1`:
///
/// ```text
/// cargo test -p vrc-gstpipe --test windows_video -- --ignored
/// ```
#[test]
#[ignore = "requires an AMD GPU and spout2-test-sender publishing VRCSender1"]
fn windows_amd_video_chain_records_1080p60() {
    run_amd_acceptance(Fps::Fps60, "60/1", 120, "amd-1080p60.mp4");
}

/// End-to-end AMD acceptance test at 30 fps.
#[test]
#[ignore = "requires an AMD GPU and spout2-test-sender publishing VRCSender1"]
fn windows_amd_video_chain_records_1080p30() {
    run_amd_acceptance(Fps::Fps30, "30/1", 60, "amd-1080p30.mp4");
}

fn run_amd_acceptance(fps: Fps, expected_rate: &str, frames: usize, filename: &str) {
    vrc_gstpipe::init().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.output.fps = fps;
    config.output.resolution_cap = ResolutionCap::P1080;
    config.output.color_range = ColorRange::Limited;
    config.output.encoder = EncoderId::Amf;

    let plan = RecordingPlan::from_config(&config, chrono::Local::now(), dir.path())
        .with_source_size(1920, 1080);
    assert_eq!((plan.output_width, plan.output_height), (1920, 1080));

    let source = VideoInputInfo {
        width: 1920,
        height: 1080,
        format: "BGRA".into(),
        node_id: None,
        zero_copy: true,
    };
    let resolved = resolve_encoder(&config.output, &source, Platform::Windows)
        .expect("amfh264enc must probe successfully on the AMD acceptance machine");
    assert_eq!(resolved.spec.factory, "amfh264enc");

    let src = gst::ElementFactory::make("spout2src")
        .property("sender-name", "VRCSender1")
        .build()
        .expect("spout2src is required for the AMD acceptance test");
    let configured_source = src.clone();
    let chain = build_video_chain(src, &plan, resolved.spec, Platform::Windows)
        .expect("the AMD D3D11 video chain must build");

    // The plan frame rate must be applied before the source starts.
    assert_eq!(configured_source.property::<u32>("framerate"), fps.as_u32());

    let pipeline = gst::Pipeline::new();
    let mux = element(
        "mp4mux",
        &[
            ("fragment-duration", 5000u32.into()),
            ("streamable", true.into()),
        ],
    );
    let output = dir.path().join(filename);
    let sink = element(
        "filesink",
        &[("location", gst::glib::Value::from(output.to_str().unwrap()))],
    );
    pipeline.add(&chain.bin).unwrap();
    pipeline.add_many([&mux, &sink]).unwrap();
    gst::Element::link_many([chain.bin.upcast_ref(), &mux, &sink]).unwrap();

    // `spout2src` is live, so stop after the requested encoded frames.
    let count = Arc::new(AtomicUsize::new(0));
    let eos_sent = Arc::new(AtomicBool::new(false));
    let pipeline_weak = pipeline.downgrade();
    let probe_count = Arc::clone(&count);
    let probe_eos_sent = Arc::clone(&eos_sent);
    let pad = chain.bin.static_pad("src").unwrap();
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        let encoded = probe_count.fetch_add(1, Ordering::SeqCst) + 1;
        if encoded >= frames && !probe_eos_sent.swap(true, Ordering::SeqCst) {
            if let Some(pipeline) = pipeline_weak.upgrade() {
                let _ = pipeline.send_event(gst::event::Eos::new());
            }
        }
        gst::PadProbeReturn::Ok
    });

    pipeline.set_state(gst::State::Playing).unwrap();
    let bus = pipeline.bus().unwrap();
    let message = bus
        .timed_pop_filtered(
            30 * gst::ClockTime::SECOND,
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
        .expect("the AMD chain should reach EOS");
    assert_eq!(message.type_(), gst::MessageType::Eos);
    pipeline.set_state(gst::State::Null).unwrap();
    assert!(
        count.load(Ordering::SeqCst) >= frames,
        "the chain must encode at least {frames} frames"
    );

    let json = ffprobe_json(&output);
    let video = &json["streams"][0];
    assert_eq!(video["codec_name"], "h264");
    assert_eq!(video["profile"], "High");
    assert_eq!(video["width"], 1920);
    assert_eq!(video["height"], 1080);
    assert_eq!(video["r_frame_rate"], expected_rate);
    assert_eq!(video["color_space"], "bt709");
    assert_eq!(video["color_range"], "tv");
}

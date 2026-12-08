// SPDX-License-Identifier: GPL-3.0-or-later

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::Config;
use vrc_core::plan::RecordingPlan;
use vrc_gstpipe::video::build_video_chain;
use vrc_test_support::{element, ffprobe_json};

#[test]
fn x264_video_chain_writes_high_profile_bt709_60fps() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.output.fps = vrc_core::config::Fps::Fps60;
    cfg.output.resolution_cap = vrc_core::config::ResolutionCap::P1080;
    let plan = RecordingPlan::from_config(&cfg, chrono::Local::now(), dir.path())
        .with_source_size(1280, 720);
    let encoder = vrc_core::encoder::ENCODERS
        .iter()
        .find(|e| e.factory == "x264enc")
        .unwrap();

    let src = element(
        "videotestsrc",
        &[("num-buffers", 120i32.into()), ("is-live", false.into())],
    );
    let chain = build_video_chain(src, &plan, encoder, vrc_core::encoder::Platform::Linux).unwrap();
    let pipeline = gst::Pipeline::new();
    let sink = element(
        "filesink",
        &[(
            "location",
            gst::glib::Value::from(dir.path().join("out.mp4").to_str().unwrap()),
        )],
    );
    let mux = element(
        "mp4mux",
        &[
            ("fragment-duration", 5000u32.into()),
            ("streamable", true.into()),
        ],
    );
    pipeline.add(&chain.bin).unwrap();
    pipeline.add_many([&mux, &sink]).unwrap();
    gst::Element::link_many([chain.bin.upcast_ref(), &mux, &sink]).unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    let bus = pipeline.bus().unwrap();
    let msg = bus
        .timed_pop_filtered(
            10 * gst::ClockTime::SECOND,
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
        .unwrap();
    assert_eq!(msg.type_(), gst::MessageType::Eos);
    pipeline.set_state(gst::State::Null).unwrap();
    assert!(chain.last_frame.lock().unwrap().is_some());

    let json = ffprobe_json(&dir.path().join("out.mp4"));
    let v = &json["streams"][0];
    assert_eq!(v["codec_name"], "h264");
    assert_eq!(v["profile"], "High");
    assert_eq!(v["width"], 1280);
    assert_eq!(v["height"], 720);
    assert_eq!(v["r_frame_rate"], "60/1");
    assert_eq!(v["color_space"], "bt709");
    assert_eq!(v["color_range"], "tv");
}

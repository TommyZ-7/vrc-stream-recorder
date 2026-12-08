// SPDX-License-Identifier: GPL-3.0-or-later

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::TrackLayout;
use vrc_gstpipe::audio::build_audio_chain;
use vrc_test_support::{element, ffprobe_json, link};

#[test]
fn one_track_mix_is_aac_lc_48k_stereo_192k() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let vrchat = vrc_gstpipe::audio::test_source("vrchat", 440.0);
    let mic = vrc_gstpipe::audio::test_source("mic", 880.0);
    let chain = build_audio_chain(Some(vrchat), Some(mic), TrackLayout::One).unwrap();
    let pipeline = gst::Pipeline::new();
    let sink = element(
        "filesink",
        &[(
            "location",
            gst::glib::Value::from(dir.path().join("a.m4a").to_str().unwrap()),
        )],
    );
    let mux = element(
        "mp4mux",
        &[
            ("fragment-duration", 5000u32.into()),
            ("streamable", true.into()),
        ],
    );
    pipeline
        .add_many([chain.bin.upcast_ref(), &mux, &sink])
        .unwrap();
    link(&chain.bin, &mux);
    gst::Element::link_many([&mux, &sink]).unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    // run 2 seconds, send EOS, wait for EOS
    std::thread::sleep(std::time::Duration::from_secs(2));
    pipeline.send_event(gst::event::Eos::new());
    let bus = pipeline.bus().unwrap();
    let msg = bus
        .timed_pop_filtered(
            10 * gst::ClockTime::SECOND,
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
        .unwrap();
    assert_eq!(msg.type_(), gst::MessageType::Eos);
    pipeline.set_state(gst::State::Null).unwrap();

    let json = ffprobe_json(&dir.path().join("a.m4a"));
    assert_eq!(json["streams"].as_array().unwrap().len(), 1);
    let a = &json["streams"][0];
    assert_eq!(a["codec_name"], "aac");
    assert_eq!(a["profile"], "LC");
    assert_eq!(a["sample_rate"], "48000");
    assert_eq!(a["channels"], 2);
    let bit_rate: u64 = a["bit_rate"]
        .as_str()
        .expect("bit_rate must be a string")
        .parse()
        .expect("bit_rate must be an integer");
    assert!(
        (180_000..=200_000).contains(&bit_rate),
        "unexpected AAC bit rate: {bit_rate}"
    );
}

// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::TrackLayout;
use vrc_gstpipe::audio::{AudioTrackSet, build_audio_tracks};
use vrc_test_support::{element, ffprobe_json};

fn mux_track_set_to_file(set: AudioTrackSet, path: PathBuf) -> serde_json::Value {
    let pipeline = gst::Pipeline::new();
    let mux = element(
        "mp4mux",
        &[
            ("fragment-duration", 5000u32.into()),
            ("streamable", true.into()),
        ],
    );
    let sink = element(
        "filesink",
        &[("location", gst::glib::Value::from(path.to_str().unwrap()))],
    );
    pipeline
        .add_many([set.bin.upcast_ref(), &mux, &sink])
        .unwrap();

    for (index, src) in set.src_pads.iter().enumerate() {
        let sink_pad = mux
            .request_pad_simple("audio_%u")
            .unwrap_or_else(|| panic!("failed to request mp4mux `audio_%u` pad {index}"));
        src.link(&sink_pad)
            .unwrap_or_else(|err| panic!("failed to link audio track {index} to mp4mux: {err}"));
    }

    gst::Element::link_many([&mux, &sink]).unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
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

    ffprobe_json(&path)
}

#[test]
fn layout_two_with_mic_disabled_keeps_two_tracks_one_silent() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let vrchat = vrc_gstpipe::audio::test_source("vrchat", 440.0);
    let set = build_audio_tracks(Some(vrchat), None, TrackLayout::Two).unwrap();
    assert_eq!(set.src_pads.len(), 2);
    let json = mux_track_set_to_file(set, dir.path().join("two.mp4"));
    assert_eq!(json["streams"].as_array().unwrap().len(), 2);
}

#[test]
fn layout_three_has_three_tracks_and_shares_sources() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let vrchat = vrc_gstpipe::audio::test_source("vrchat", 440.0);
    let mic = vrc_gstpipe::audio::test_source("mic", 880.0);
    let set = build_audio_tracks(Some(vrchat), Some(mic), TrackLayout::Three).unwrap();
    assert_eq!(set.src_pads.len(), 3);
    let json = mux_track_set_to_file(set, dir.path().join("three.mp4"));
    assert_eq!(json["streams"].as_array().unwrap().len(), 3);
}

#[test]
fn disabled_source_uses_silence_not_failure() {
    vrc_gstpipe::init().unwrap();
    let set = build_audio_tracks(None, None, TrackLayout::Two).unwrap();
    assert_eq!(set.src_pads.len(), 2);
}

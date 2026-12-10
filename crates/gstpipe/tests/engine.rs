// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::time::Duration;

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::{Config, EncoderId, Fps, ResolutionCap, TrackLayout};
use vrc_core::encoder::{ENCODERS, Platform};
use vrc_core::plan::RecordingPlan;
use vrc_core::state::StopReason;
use vrc_gstpipe::audio::{build_audio_tracks, test_source};
use vrc_gstpipe::encoder::ResolvedEncoder;
use vrc_gstpipe::engine::{EngineEvent, GstEngine, RecordingEngine, StartRequest};
use vrc_test_support::{element, ffprobe_json};

fn test_request(dir: &Path, _duration: Duration) -> StartRequest {
    let mut config = Config::default();
    config.output.dir = dir.to_string_lossy().into_owned();
    config.output.filename_template = "out".into();
    config.output.fps = Fps::Fps60;
    config.output.resolution_cap = ResolutionCap::P1080;
    config.output.encoder = EncoderId::X264;
    let plan =
        RecordingPlan::from_config(&config, chrono::Local::now(), dir).with_source_size(1280, 720);

    let video = element(
        "videotestsrc",
        &[("is-live", true.into()), ("num-buffers", (-1i32).into())],
    );
    video.set_property_from_str("pattern", "smpte");
    let audio =
        build_audio_tracks(Some(test_source("vrchat", 440.0)), None, TrackLayout::One).unwrap();
    let spec = ENCODERS
        .iter()
        .find(|spec| spec.id == EncoderId::X264)
        .unwrap();

    StartRequest {
        plan,
        video,
        audio,
        encoders: vec![ResolvedEncoder {
            spec,
            zero_copy: false,
            detail: "x264 probe passed".into(),
        }],
        platform: Platform::Linux,
    }
}

fn test_request_with_bad_encoder(dir: &Path) -> StartRequest {
    let mut request = test_request(dir, Duration::from_secs(6));
    let spec = ENCODERS
        .iter()
        .find(|spec| spec.id == EncoderId::Amf)
        .unwrap();
    request.encoders = vec![ResolvedEncoder {
        spec,
        zero_copy: false,
        detail: "amfh264enc unavailable".into(),
    }];
    request
}

#[test]
fn start_and_stop_finalizes_playable_file() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let req = test_request(dir.path(), std::time::Duration::from_secs(6));
    let mut engine = GstEngine::new().unwrap();
    let _session = engine.start(req).unwrap();
    assert!(engine.is_recording());
    std::thread::sleep(std::time::Duration::from_secs(6));
    let result = engine.stop(StopReason::User).unwrap();
    assert!(result.bytes > 0);
    let json = ffprobe_json(&result.path);
    assert_eq!(json["streams"][0]["codec_name"], "h264");
}

#[test]
fn start_failure_leaves_no_file() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let req = test_request_with_bad_encoder(dir.path());
    let mut engine = GstEngine::new().unwrap();
    assert!(engine.start(req).is_err());
    assert!(!dir.path().join("out.mp4").exists());
}

#[test]
fn stop_after_terminal_eos_finalizes_without_waiting_for_another_eos() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut req = test_request(dir.path(), Duration::from_secs(1));

    // Both live sources end on their own so the whole pipeline posts a
    // terminal EOS while the engine is still active.
    req.video.set_property("is-live", false);
    req.video.set_property("num-buffers", 20i32);
    let audio = test_source("vrchat", 440.0);
    audio.element.set_property("is-live", false);
    audio.element.set_property("num-buffers", 200i32);
    req.audio = build_audio_tracks(Some(audio), None, TrackLayout::One).unwrap();

    let mut engine = GstEngine::new().unwrap();
    engine.start(req).unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut saw_eos = false;
    while std::time::Instant::now() < deadline && !saw_eos {
        saw_eos = engine
            .poll_events()
            .into_iter()
            .any(|event| matches!(event, EngineEvent::Eos));
        if !saw_eos {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    assert!(saw_eos, "the finite pipeline must reach EOS");

    let started = std::time::Instant::now();
    let result = engine
        .stop(StopReason::User)
        .expect("EOS must finalize the already written file");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "stop must not wait for a second EOS after observing the first"
    );
    assert!(result.bytes > 0);
}

#[test]
fn stop_without_recording_returns_error() {
    vrc_gstpipe::init().unwrap();
    let mut engine = GstEngine::new().unwrap();
    assert!(engine.stop(StopReason::User).is_err());
}

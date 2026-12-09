// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(target_os = "linux")]

//! Live PipeWire capture test for the VRChat audio input.
//!
//! This test is ignored by default because it needs a running PipeWire
//! session, audio playback, and ffmpeg. Run it with:
//!
//! ```text
//! PIPEWIRE_TEST=1 cargo test -p vrc-platform-linux --test vrchat_audio_pw -- --ignored --nocapture
//! ```

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use vrc_core::error::StartError;
use vrc_platform::audio::{AudioInput, AudioSourceConfig};
use vrc_platform_linux::vrchat_audio::{LinuxVrchatInput, PipeWireAppCapture, VrchatAudioNode};

const TEST_APP: &str = "VRChat";

struct ChildGuard(Child);

impl ChildGuard {
    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command_exists(program: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {program}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn prerequisites_met() -> bool {
    if std::env::var("PIPEWIRE_TEST").as_deref() != Ok("1") {
        eprintln!("skipping: set PIPEWIRE_TEST=1 to run the live PipeWire capture test");
        return false;
    }

    for program in ["pw-play", "pw-dump", "ffmpeg", "ffprobe"] {
        if !command_exists(program) {
            eprintln!("skipping: {program} is not installed");
            return false;
        }
    }

    match Command::new("pw-dump").output() {
        Ok(output) if output.status.success() => true,
        _ => {
            eprintln!("skipping: no live PipeWire server");
            false
        }
    }
}

#[test]
#[ignore = "requires PIPEWIRE_TEST=1, pw-play, pw-dump, ffmpeg, ffprobe, and a live PipeWire server"]
fn captures_vrchat_app_audio_into_a_muxed_file() {
    if !prerequisites_met() {
        return;
    }

    gst::init().expect("GStreamer initialization failed");
    for element in [
        "appsrc",
        "audioconvert",
        "audioresample",
        "wavenc",
        "filesink",
    ] {
        if gst::ElementFactory::find(element).is_none() {
            eprintln!("skipping: the {element} element is not installed");
            return;
        }
    }

    let dir = tempfile::tempdir().expect("failed to create the test directory");
    let tone = dir.path().join("tone.wav");
    let output = dir.path().join("capture.wav");

    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=20",
            "-ac",
            "2",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&tone)
        .status()
        .expect("failed to run ffmpeg");
    assert!(status.success(), "ffmpeg failed to generate the test tone");

    let play = Command::new("pw-play")
        .args([
            "-P",
            "application.name=VRChat application.process.binary=VRChat.exe",
        ])
        .arg(&tone)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start pw-play");
    let _play = ChildGuard(play);

    let input = LinuxVrchatInput::for_test_app(TEST_APP);
    let cfg = AudioSourceConfig {
        enabled: true,
        source: "auto".to_owned(),
        volume_db: 0.0,
        system_audio: false,
    };

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match input.probe(&cfg) {
            Ok(probe) => {
                eprintln!("capture source: {}", probe.description);
                break;
            }
            Err(error) if Instant::now() < deadline => {
                eprintln!("waiting for VRChat playback: {error}");
                thread::sleep(Duration::from_millis(200));
            }
            Err(error) => panic!("VRChat playback never appeared: {error}"),
        }
    }

    let spec = input
        .build_src(&cfg)
        .expect("failed to build the VRChat capture source");
    let mut handle = spec.handle;

    let pipeline = gst::Pipeline::new();
    let convert = gst::ElementFactory::make("audioconvert")
        .build()
        .expect("failed to create audioconvert");
    let resample = gst::ElementFactory::make("audioresample")
        .build()
        .expect("failed to create audioresample");
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "S16LE")
        .field("rate", 48_000i32)
        .field("channels", 2i32)
        .field("layout", "interleaved")
        .build();
    let filter = gst::ElementFactory::make("capsfilter")
        .property("caps", &caps)
        .build()
        .expect("failed to create capsfilter");
    let encoder = gst::ElementFactory::make("wavenc")
        .build()
        .expect("failed to create wavenc");
    let sink = gst::ElementFactory::make("filesink")
        .property("location", output.to_string_lossy().as_ref())
        .build()
        .expect("failed to create filesink");

    pipeline
        .add_many([&spec.element, &convert, &resample, &filter, &encoder, &sink])
        .expect("failed to add the capture elements");
    gst::Element::link_many([&spec.element, &convert, &resample, &filter, &encoder, &sink])
        .expect("failed to link the capture elements");

    pipeline
        .set_state(gst::State::Playing)
        .expect("failed to start the capture pipeline");

    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if file_has_audio_data(&output) {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    let _ = pipeline.set_state(gst::State::Null);
    drop(handle.take());
    drop(pipeline);

    assert!(
        file_has_audio_data(&output),
        "the capture pipeline produced no audio data"
    );

    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_type,channels,sample_rate,duration",
            "-of",
            "json",
        ])
        .arg(&output)
        .output()
        .expect("failed to run ffprobe");
    assert!(probe.status.success(), "ffprobe rejected the captured file");

    let json: serde_json::Value =
        serde_json::from_slice(&probe.stdout).expect("ffprobe returned invalid JSON");
    let stream = json["streams"]
        .get(0)
        .expect("the captured file has no audio stream");
    assert_eq!(stream["codec_type"], "audio");
    assert_eq!(stream["channels"], 2);
    assert_eq!(stream["sample_rate"], "48000");
    let duration = stream["duration"]
        .as_str()
        .and_then(|duration| duration.parse::<f64>().ok())
        .unwrap_or_default();
    assert!(duration > 0.4, "captured only {duration} s of audio");

    let volume = Command::new("ffmpeg")
        .args(["-hide_banner", "-i"])
        .arg(&output)
        .args(["-af", "volumedetect", "-f", "null", "-"])
        .output()
        .expect("failed to run ffmpeg volumedetect");
    assert!(
        volume.status.success(),
        "ffmpeg could not analyze the file: {}",
        String::from_utf8_lossy(&volume.stderr)
    );
    let stderr = String::from_utf8_lossy(&volume.stderr);
    let mean_volume = stderr
        .split("mean_volume:")
        .nth(1)
        .and_then(|value| value.split("dB").next())
        .and_then(|value| value.trim().parse::<f64>().ok());
    assert!(
        mean_volume.is_some_and(|db| db > -60.0),
        "captured audio is silent: {stderr}"
    );
    eprintln!("captured {duration} s of audio at {mean_volume:?} dB mean volume");
}

fn file_has_audio_data(path: &Path) -> bool {
    // 96 KiB of S16LE stereo at 48 kHz is about 0.5 s of captured audio; the
    // WAV header alone is much smaller.
    std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > 96 * 1024)
}

#[test]
#[ignore = "requires PIPEWIRE_TEST=1 and a live PipeWire server"]
fn losing_vrchat_posts_an_error_on_the_capture_bus() {
    if !prerequisites_met() {
        return;
    }

    gst::init().expect("GStreamer initialization failed");
    let dir = tempfile::tempdir().expect("failed to create the test directory");
    let tone = dir.path().join("tone.wav");

    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=20",
            "-ac",
            "2",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&tone)
        .status()
        .expect("failed to run ffmpeg");
    assert!(status.success(), "ffmpeg failed to generate the test tone");

    let play = Command::new("pw-play")
        .args([
            "-P",
            "application.name=VRChat application.process.binary=VRChat.exe",
        ])
        .arg(&tone)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start pw-play");
    let mut play = ChildGuard(play);

    let input = LinuxVrchatInput::for_test_app(TEST_APP);
    let cfg = AudioSourceConfig {
        enabled: true,
        source: "auto".to_owned(),
        volume_db: 0.0,
        system_audio: false,
    };

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match input.probe(&cfg) {
            Ok(_) => break,
            Err(error) if Instant::now() < deadline => {
                eprintln!("waiting for VRChat playback: {error}");
                thread::sleep(Duration::from_millis(200));
            }
            Err(error) => panic!("VRChat playback never appeared: {error}"),
        }
    }

    let spec = input
        .build_src(&cfg)
        .expect("failed to build the VRChat capture source");
    let mut handle = spec.handle;

    let pipeline = gst::Pipeline::new();
    let convert = gst::ElementFactory::make("audioconvert")
        .build()
        .expect("failed to create audioconvert");
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
        .expect("failed to create fakesink");
    pipeline
        .add_many([&spec.element, &convert, &sink])
        .expect("failed to add the test pipeline");
    gst::Element::link_many([&spec.element, &convert, &sink])
        .expect("failed to link the test pipeline");
    pipeline
        .set_state(gst::State::Playing)
        .expect("failed to start the test pipeline");

    // Give the live pipeline a moment to consume captured buffers before the
    // playback node disappears.
    thread::sleep(Duration::from_millis(500));
    play.kill();

    let bus = pipeline.bus().expect("the test pipeline has no bus");
    let message = bus.timed_pop_filtered(
        gst::ClockTime::from_seconds(8),
        &[gst::MessageType::Error, gst::MessageType::Eos],
    );

    let failed = match message {
        Some(message) => match message.view() {
            gst::MessageView::Error(error) => {
                let detail = error.error().message().to_string();
                eprintln!("capture loss surfaced as: {detail}");
                detail.contains("VRChat")
            }
            gst::MessageView::Eos(_) => false,
            _ => false,
        },
        None => false,
    };

    let _ = pipeline.set_state(gst::State::Null);
    drop(handle.take());

    assert!(
        failed,
        "losing the VRChat node did not post a capture error on the bus"
    );
}

#[test]
#[ignore = "requires PIPEWIRE_TEST=1 and a live PipeWire server"]
fn a_missing_playback_node_is_audio_unavailable() {
    if !prerequisites_met() {
        return;
    }

    gst::init().expect("GStreamer initialization failed");
    let appsrc = gst::ElementFactory::make("appsrc")
        .build()
        .expect("failed to create appsrc")
        .downcast::<gst_app::AppSrc>()
        .expect("appsrc is not an AppSrc");
    let node = VrchatAudioNode {
        node_id: 999_999,
        client_id: 0,
        name: "missing".to_owned(),
        app: "VRChat.exe".to_owned(),
    };

    let result = PipeWireAppCapture::start(node, appsrc);

    assert!(
        matches!(result, Err(StartError::AudioUnavailable(_))),
        "unexpected result: {:?}",
        result.err()
    );
}

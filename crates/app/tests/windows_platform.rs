// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows-only integration checks for the app platform bundle.
//!
//! These tests run on the Windows CI job with a full GStreamer installation
//! and the freshly built `gstspout2.dll` on `GST_PLUGIN_PATH`. They do not
//! require a real Spout2 sender, VRChat, or an AMD GPU; those paths remain
//! manual acceptance checks.

#![cfg(windows)]

use vrc_core::config::Config;
use vrc_core::encoder::Platform;
use vrc_platform_windows::WindowsPaths;

#[test]
fn check_reports_windows_elements() {
    vrc_gstpipe::init().unwrap();

    let report = vrc_gstpipe::check(Platform::Windows);

    assert!(report.gstreamer_version.starts_with("1."));
    assert!(
        report.missing_required.is_empty(),
        "required Windows elements are missing: {:?}",
        report.missing_required
    );
    for element in vrc_gstpipe::required_elements(Platform::Windows) {
        assert!(
            !report.missing_required.contains(&element.to_string()),
            "documented required element `{element}` is missing"
        );
    }
    for encoder in ["mfh264enc", "x264enc"] {
        assert!(
            report.encoders.iter().any(|available| available == encoder),
            "encoder `{encoder}` was not reported in Encoders: {:?}",
            report.encoders
        );
    }
    // amfh264enc is optional: it is absent on non-AMD runners and the app
    // falls back to Media Foundation or x264.
    if let Some(factory) = report.aac.as_deref() {
        assert!(
            matches!(
                factory,
                "aacenc" | "mfaacenc" | "fdkaacenc" | "voaacenc" | "avenc_aac"
            ),
            "unexpected AAC factory: {factory}"
        );
    }
}

#[test]
fn build_platform_selects_windows_inputs_without_probing_hardware() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let paths = WindowsPaths::for_test(dir.path());

    let deps = vrc_app::platform_windows::build_platform(paths, Config::default(), false)
        .expect("the Windows bundle must build without a VRChat instance");

    drop(deps);
}

#[cfg(feature = "test-source")]
#[test]
fn test_sources_are_available_without_vrchat() {
    use vrc_platform::VideoInput;
    use vrc_platform::audio::AudioInput;
    use vrc_platform::audio::AudioSourceConfig;
    use vrc_platform_windows::{WindowsTestAudioInput, WindowsTestVideoInput};

    vrc_gstpipe::init().unwrap();
    let video = WindowsTestVideoInput::new();
    let info = video.probe().unwrap();
    assert_eq!((info.width, info.height), (1920, 1080));
    assert!(!info.zero_copy);
    let video_src = video.build_src(&info).unwrap();
    drop(video_src);

    let audio = WindowsTestAudioInput::new("vrchat");
    let cfg = AudioSourceConfig {
        enabled: true,
        source: "auto".into(),
        volume_db: 0.0,
    };
    assert!(audio.probe(&cfg).unwrap().available);
    let audio_spec = audio.build_src(&cfg).unwrap();
    assert_eq!(audio_spec.name, "vrchat");
    drop(audio_spec);
}

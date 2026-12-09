// SPDX-License-Identifier: GPL-3.0-or-later

//! PulseAudio microphone input for Linux.
//!
//! Device discovery uses GStreamer's `Audio/Source` device class, which lists
//! PipeWire's PulseAudio-compatible sources in addition to native PulseAudio
//! ones. Capture itself runs through `pulsesrc`, which PipeWire serves through
//! its PulseAudio compatibility layer, so the same `node.name` the monitor
//! reports can be passed back as the `pulsesrc device` property.

use std::io;

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::error::StartError;
use vrc_platform::PlatformError;
use vrc_platform::audio::{AudioInput, AudioProbe, AudioSourceConfig, AudioSourceSpec};

/// Selector that keeps `pulsesrc` on the server's default source.
const AUTO_DEVICE: &str = "auto";

/// Device class reported for capture-capable audio sources.
const AUDIO_SOURCE_CLASS: &str = "Audio/Source";

/// Maximum time `probe` waits for one buffer from the configured source.
const PROBE_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(5);

/// An audio capture device reported by GStreamer's device monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    /// Device identifier accepted by the `pulsesrc device` property.
    pub id: String,
    /// Human-readable device name.
    pub name: String,
    /// Whether the audio server marks this device as the default source.
    pub is_default: bool,
}

/// Lists PulseAudio-compatible capture devices, defaults first.
///
/// The returned ids are the devices' `node.name` properties, the values
/// `pulsesrc device=` accepts through PipeWire-Pulse. Devices without that
/// property fall back to their display name.
pub fn list_input_devices() -> Result<Vec<AudioDevice>, PlatformError> {
    init_discovery()?;

    let monitor = gst::DeviceMonitor::new();
    if monitor.add_filter(Some(AUDIO_SOURCE_CLASS), None).is_none() {
        return Err(PlatformError::Io(io::Error::other(
            "failed to add the Audio/Source device filter",
        )));
    }
    monitor.start().map_err(|err| {
        PlatformError::Io(io::Error::other(format!(
            "failed to start the audio device monitor: {err}"
        )))
    })?;

    let gst_devices: Vec<gst::Device> = monitor.devices().into_iter().collect();
    monitor.stop();

    let mut devices: Vec<AudioDevice> = gst_devices.iter().map(audio_device).collect();
    sort_devices(&mut devices);

    Ok(devices)
}

/// Builds the `pulsesrc` element for `device`.
///
/// `auto` leaves the `device` property untouched so `pulsesrc` follows the
/// server's default source.
pub fn build_mic_source(device: &str) -> Result<gst::Element, StartError> {
    ensure_gst()?;

    let builder = gst::ElementFactory::make("pulsesrc");
    let builder = if device == AUTO_DEVICE {
        builder
    } else {
        builder.property("device", device)
    };

    builder
        .build()
        .map_err(|err| unavailable(format!("pulsesrc: {err}")))
}

/// PulseAudio-backed microphone input.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxMicInput;

impl AudioInput for LinuxMicInput {
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        if cfg.source == AUTO_DEVICE {
            probe_auto()
        } else {
            probe_named(&cfg.source)
        }
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        let element = build_mic_source(&cfg.source)?;

        Ok(AudioSourceSpec {
            element,
            volume_db: cfg.volume_db,
            enabled: cfg.enabled,
            name: "mic",
            handle: None,
        })
    }
}

/// Proves that the default source can actually deliver a buffer.
fn probe_auto() -> Result<AudioProbe, StartError> {
    probe_device(None)?;

    Ok(AudioProbe {
        available: true,
        description: "PulseAudio default microphone".to_owned(),
    })
}

/// Matches a configured id against the monitor and proves it can capture.
///
/// The device list alone is not enough: `Audio/Source` can include PipeWire,
/// ALSA, and OSS devices that `pulsesrc` cannot capture when the PulseAudio
/// compatibility server is absent. Only a live capture tells whether the
/// configured id is usable through `pulsesrc`.
fn probe_named(device: &str) -> Result<AudioProbe, StartError> {
    let devices = list_input_devices().map_err(|err| unavailable(format!("{device}: {err}")))?;
    let selected = select_device(&devices, device).ok_or_else(|| unavailable(device))?;
    let description = selected.name.clone();

    probe_device(Some(device)).map_err(|err| match err {
        StartError::AudioUnavailable(detail) => unavailable(format!("{device}: {detail}")),
        other => other,
    })?;

    Ok(AudioProbe {
        available: true,
        description,
    })
}

/// Captures one buffer through `pulsesrc` from `device`, or the server default.
///
/// `num-buffers=1` makes `pulsesrc` post EOS after the first buffer, so the
/// probe does not depend on wall-clock timing or on how long the user speaks.
pub(crate) fn probe_device(device: Option<&str>) -> Result<(), StartError> {
    ensure_gst()?;

    let mut builder = gst::ElementFactory::make("pulsesrc").property("num-buffers", 1);
    if let Some(device) = device {
        builder = builder.property("device", device);
    }
    let src = builder
        .build()
        .map_err(|err| unavailable(format!("pulsesrc: {err}")))?;
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
        .map_err(|err| unavailable(format!("fakesink: {err}")))?;

    let pipeline = gst::Pipeline::new();
    pipeline
        .add_many([&src, &sink])
        .map_err(|err| unavailable(format!("probe pipeline: {err}")))?;
    gst::Element::link_many([&src, &sink])
        .map_err(|err| unavailable(format!("probe pipeline: {err}")))?;

    let result = run_probe(&pipeline);
    let _ = pipeline.set_state(gst::State::Null);
    result
}

/// Runs the probe pipeline until EOS, error, or timeout.
fn run_probe(pipeline: &gst::Pipeline) -> Result<(), StartError> {
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|err| unavailable(format!("probe pipeline failed to start: {err}")))?;
    let bus = pipeline
        .bus()
        .ok_or_else(|| unavailable("probe pipeline has no bus"))?;

    let message = bus.timed_pop_filtered(
        PROBE_TIMEOUT,
        &[gst::MessageType::Eos, gst::MessageType::Error],
    );

    match message {
        Some(message) => {
            if let gst::MessageView::Error(error) = message.view() {
                return Err(unavailable(format!("pulsesrc: {}", error.error())));
            }
            Ok(())
        }
        None => Err(unavailable(format!(
            "timed out after {PROBE_TIMEOUT} waiting for an audio buffer"
        ))),
    }
}

/// Sorts devices for the settings list: defaults first, then name and id.
fn sort_devices(devices: &mut [AudioDevice]) {
    devices.sort_by(|left, right| {
        right
            .is_default
            .cmp(&left.is_default)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.cmp(&right.id))
    });
}

/// Finds a device by its exact id.
fn select_device<'a>(devices: &'a [AudioDevice], id: &str) -> Option<&'a AudioDevice> {
    devices.iter().find(|candidate| candidate.id == id)
}

/// Maps one GStreamer device to the UI-facing device record.
fn audio_device(device: &gst::Device) -> AudioDevice {
    let properties = device.properties();
    let name = device.display_name().to_string();
    let id = properties
        .as_ref()
        .and_then(|properties| properties.get::<&str>("node.name").ok())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| name.clone());
    let is_default = properties
        .as_ref()
        .and_then(|properties| properties.get::<bool>("is-default").ok())
        .unwrap_or(false);

    AudioDevice {
        id,
        name,
        is_default,
    }
}

fn init_discovery() -> Result<(), PlatformError> {
    gst::init().map_err(|err| {
        PlatformError::Io(io::Error::other(format!(
            "GStreamer initialization failed: {err}"
        )))
    })
}

fn ensure_gst() -> Result<(), StartError> {
    gst::init().map_err(|err| StartError::GstInitFailed(err.to_string()))
}

fn unavailable(detail: impl std::fmt::Display) -> StartError {
    StartError::AudioUnavailable(detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str, is_default: bool) -> AudioDevice {
        AudioDevice {
            id: id.to_owned(),
            name: name.to_owned(),
            is_default,
        }
    }

    #[test]
    fn auto_device_builds_default_pulsesrc() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pulsesrc").is_none() {
            return;
        }
        let el = build_mic_source("auto").unwrap();
        assert_eq!(el.factory().unwrap().name(), "pulsesrc");
        assert_eq!(el.property::<Option<String>>("device"), None);
    }

    #[test]
    fn named_device_is_passed_through() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pulsesrc").is_none() {
            return;
        }
        let el = build_mic_source("alsa_input.usb-mic").unwrap();
        assert_eq!(el.property::<String>("device"), "alsa_input.usb-mic");
    }

    #[test]
    fn build_src_returns_mic_spec_with_volume_and_label() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pulsesrc").is_none() {
            return;
        }
        let cfg = AudioSourceConfig {
            enabled: true,
            source: "auto".into(),
            volume_db: -6.0,
            system_audio: false,
        };
        let spec = LinuxMicInput.build_src(&cfg).unwrap();
        assert_eq!(spec.element.factory().unwrap().name(), "pulsesrc");
        assert_eq!(spec.volume_db, -6.0);
        assert!(spec.enabled);
        assert_eq!(spec.name, "mic");
        assert!(spec.handle.is_none());
    }

    #[test]
    fn build_src_with_a_named_disabled_source_keeps_the_device() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pulsesrc").is_none() {
            return;
        }
        let cfg = AudioSourceConfig {
            enabled: false,
            source: "alsa_input.usb-mic".into(),
            volume_db: 0.0,
            system_audio: false,
        };
        let spec = LinuxMicInput.build_src(&cfg).unwrap();
        assert_eq!(
            spec.element.property::<String>("device"),
            "alsa_input.usb-mic"
        );
        assert!(!spec.enabled);
        assert!(spec.handle.is_none());
    }

    #[test]
    fn sort_devices_puts_defaults_first_then_orders_by_name() {
        let mut devices = vec![
            device("mic-b", "Beta", false),
            device("mic-default-z", "Zulu", true),
            device("mic-alpha-2", "Alpha", false),
            device("mic-alpha-1", "Alpha", false),
            device("mic-default-a", "Alpha", true),
            device("mic-z", "Zulu", false),
        ];

        sort_devices(&mut devices);

        let ids: Vec<&str> = devices.iter().map(|device| device.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "mic-default-a",
                "mic-default-z",
                "mic-alpha-1",
                "mic-alpha-2",
                "mic-b",
                "mic-z",
            ]
        );
    }

    #[test]
    fn select_device_requires_an_exact_id() {
        let devices = vec![
            device("alsa_input.mic", "Mic", true),
            device("alsa_input.other", "Other", false),
        ];

        assert_eq!(
            select_device(&devices, "alsa_input.mic").map(|device| device.name.as_str()),
            Some("Mic")
        );
        assert!(select_device(&devices, "alsa_input").is_none());
        assert!(select_device(&devices, "ALSA_INPUT.MIC").is_none());
    }

    #[test]
    fn probe_named_with_an_unknown_id_is_unavailable() {
        gst::init().unwrap();
        let cfg = AudioSourceConfig {
            enabled: true,
            source: "definitely-not-a-real-source".into(),
            volume_db: 0.0,
            system_audio: false,
        };

        let result = LinuxMicInput.probe(&cfg);

        assert!(
            matches!(
                &result,
                Err(StartError::AudioUnavailable(detail))
                    if detail.contains("definitely-not-a-real-source")
            ),
            "unexpected probe result: {result:?}"
        );
    }

    #[test]
    fn probe_auto_never_panics_without_an_audio_server() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pulsesrc").is_none() {
            return;
        }
        let cfg = AudioSourceConfig {
            enabled: true,
            source: "auto".into(),
            volume_db: 0.0,
            system_audio: false,
        };
        let result = LinuxMicInput.probe(&cfg);
        assert!(result.is_ok() || matches!(result, Err(StartError::AudioUnavailable(_))));
    }

    #[test]
    #[ignore = "requires a live PulseAudio-compatible server and a capture device"]
    fn named_device_probe_captures_one_buffer_from_a_live_source() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pulsesrc").is_none() {
            return;
        }
        let devices = list_input_devices().unwrap();
        let Some(device) = devices.first() else {
            eprintln!("skipping: no audio capture devices");
            return;
        };
        let cfg = AudioSourceConfig {
            enabled: true,
            source: device.id.clone(),
            volume_db: 0.0,
            system_audio: false,
        };

        let probe = LinuxMicInput.probe(&cfg).unwrap();

        assert!(probe.available);
        assert_eq!(probe.description, device.name);
    }
}

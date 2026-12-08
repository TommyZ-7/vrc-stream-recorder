// SPDX-License-Identifier: GPL-3.0-or-later

//! PulseAudio microphone input for Linux.
//!
//! Device discovery uses GStreamer's `Audio/Source` device class, which lists
//! PipeWire's PulseAudio-compatible sources in addition to native PulseAudio
//! ones. Capture itself runs through `pulsesrc`, which PipeWire serves through
//! its PulseAudio compatibility layer, so the same `node.name` the monitor
//! reports can be passed back as the `pulsesrc device` property.

use std::io;
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::error::StartError;
use vrc_platform::PlatformError;
use vrc_platform::audio::{AudioInput, AudioProbe, AudioSourceConfig, AudioSourceSpec};

/// Selector that keeps `pulsesrc` on the server's default source.
const AUTO_DEVICE: &str = "auto";

/// Device class reported for capture-capable audio sources.
const AUDIO_SOURCE_CLASS: &str = "Audio/Source";

/// Maximum time `probe` waits for one buffer from the default source.
const PROBE_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(5);

/// Maximum time device discovery waits for the monitor to report devices.
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(500);

/// Delay between device-list polls while the monitor starts its providers.
const DISCOVERY_POLL: Duration = Duration::from_millis(10);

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
    let _ = monitor.add_filter(Some(AUDIO_SOURCE_CLASS), None);
    monitor.start().map_err(|err| {
        PlatformError::Io(io::Error::other(format!(
            "failed to start the audio device monitor: {err}"
        )))
    })?;

    let devices = wait_for_devices(&monitor);
    monitor.stop();

    let mut devices: Vec<AudioDevice> = devices.iter().map(audio_device).collect();
    devices.sort_by(|left, right| {
        right
            .is_default
            .cmp(&left.is_default)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.cmp(&right.id))
    });

    Ok(devices)
}

/// Builds the `pulsesrc` element for `device`.
///
/// [`AUTO_DEVICE`] leaves the `device` property untouched so `pulsesrc`
/// follows the server's default source.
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

/// Checks the configured device against the devices the monitor reports.
fn probe_named(device: &str) -> Result<AudioProbe, StartError> {
    let devices = list_input_devices().map_err(|err| unavailable(format!("{device}: {err}")))?;
    let selected = devices
        .iter()
        .find(|candidate| candidate.id == device)
        .ok_or_else(|| unavailable(device))?;

    Ok(AudioProbe {
        available: true,
        description: selected.name.clone(),
    })
}

/// Captures one buffer from the default source to prove it is usable.
///
/// `num-buffers=1` makes `pulsesrc` post EOS after the first buffer, so the
/// probe does not depend on wall-clock timing or on how long the user speaks.
fn probe_auto() -> Result<AudioProbe, StartError> {
    ensure_gst()?;

    let src = gst::ElementFactory::make("pulsesrc")
        .property("num-buffers", 1)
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

    let result = run_auto_probe(&pipeline);
    let _ = pipeline.set_state(gst::State::Null);
    result?;

    Ok(AudioProbe {
        available: true,
        description: "PulseAudio default microphone".to_owned(),
    })
}

/// Runs the default-source probe pipeline until EOS, error, or timeout.
fn run_auto_probe(pipeline: &gst::Pipeline) -> Result<(), StartError> {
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
            "timed out after {PROBE_TIMEOUT} waiting for the default microphone"
        ))),
    }
}

/// Polls the monitor until it reports devices or the discovery timeout ends.
///
/// `gst::DeviceMonitor::start` returns before the monitor thread has processed
/// every provider's device-added message, so an immediate `devices()` call can
/// be empty even when sources exist.
fn wait_for_devices(monitor: &gst::DeviceMonitor) -> Vec<gst::Device> {
    let deadline = Instant::now() + DISCOVERY_TIMEOUT;

    loop {
        let devices: Vec<gst::Device> = monitor.devices().into_iter().collect();
        if !devices.is_empty() || Instant::now() >= deadline {
            return devices;
        }
        std::thread::sleep(DISCOVERY_POLL);
    }
}

/// Maps one GStreamer device to the UI-facing device record.
fn audio_device(device: &gst::Device) -> AudioDevice {
    let properties = device.properties();
    let name = device.display_name().to_string();
    let id = properties
        .as_ref()
        .and_then(|properties| properties.get::<&str>("node.name").ok())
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
        };
        let spec = LinuxMicInput.build_src(&cfg).unwrap();
        assert_eq!(spec.element.factory().unwrap().name(), "pulsesrc");
        assert_eq!(spec.volume_db, -6.0);
        assert!(spec.enabled);
        assert_eq!(spec.name, "mic");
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
        };
        let result = LinuxMicInput.probe(&cfg);
        assert!(result.is_ok() || matches!(result, Err(StartError::AudioUnavailable(_))));
    }
}

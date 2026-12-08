// SPDX-License-Identifier: GPL-3.0-or-later

//! H.264 encoder probing, selection, and property configuration.
//!
//! [`resolve_encoders`] turns the configured encoder preference into a
//! fallback list: a manual selection yields at most one candidate, while
//! automatic selection probes [`vrc_core::encoder::candidates`] in table
//! order. Probing runs a one-frame pipeline so a factory that exists but
//! cannot initialize (for example, because no VA device is present) is
//! rejected before a real recording starts.

use std::panic::{AssertUnwindSafe, catch_unwind};

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::{EncoderId, OutputConfig};
use vrc_core::encoder::{ENCODERS, EncoderSpec, Platform, candidates};
use vrc_core::error::StartError;
use vrc_core::plan::RecordingPlan;
use vrc_platform::VideoInputInfo;

/// Width of the synthetic probe frame.
const PROBE_WIDTH: i32 = 320;

/// Height of the synthetic probe frame.
const PROBE_HEIGHT: i32 = 240;

/// Time budget for the probe pipeline to preroll or fail.
const PROBE_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(5);

/// Encoder that passed probing, ready for a recording pipeline.
#[derive(Debug, Clone)]
pub struct ResolvedEncoder {
    /// Static description of the encoder.
    pub spec: &'static EncoderSpec,
    /// Whether frames can stay in GPU memory from capture to encoder.
    pub zero_copy: bool,
    /// Short English diagnostic text, such as `vah264enc probe passed`.
    pub detail: String,
}

/// Resolve the configured encoder into an ordered fallback list.
///
/// A manual [`OutputConfig::encoder`] produces at most one candidate and
/// never falls back to another encoder. On a platform where the selected
/// encoder is not available the list is empty. [`EncoderId::Auto`] probes
/// every candidate for `platform` in table order and keeps the ones that
/// pass, so the engine can try them in order.
pub fn resolve_encoders(
    cfg: &OutputConfig,
    source: &VideoInputInfo,
    platform: Platform,
) -> Vec<ResolvedEncoder> {
    if cfg.encoder.is_auto() {
        return candidates(platform, |factory| {
            gst::ElementFactory::find(factory).is_some()
        })
        .into_iter()
        .filter_map(|spec| probe_encoder(spec, source).ok())
        .collect();
    }

    let Some(spec) = ENCODERS.iter().find(|spec| spec.id == cfg.encoder) else {
        return Vec::new();
    };
    if spec.platform != platform && spec.platform != Platform::All {
        return Vec::new();
    }

    probe_encoder(spec, source).ok().into_iter().collect()
}

/// Resolve the configured encoder into a single usable encoder.
///
/// This is the strict form of [`resolve_encoders`]: an empty fallback list
/// becomes [`StartError::EncoderUnavailable`], and otherwise the first
/// candidate wins. Use [`resolve_encoders`] when the caller needs the full
/// fallback list.
pub fn resolve_encoder(
    cfg: &OutputConfig,
    source: &VideoInputInfo,
    platform: Platform,
) -> Result<ResolvedEncoder, StartError> {
    let name = if cfg.encoder.is_auto() {
        "auto".to_string()
    } else {
        format!("{:?}", cfg.encoder)
    };

    resolve_encoders(cfg, source, platform)
        .into_iter()
        .next()
        .ok_or(StartError::EncoderUnavailable(name))
}

/// Probe `spec` with a one-frame synthetic pipeline.
///
/// The probe encodes a single NV12 frame at 320x240 and 60 fps into
/// `fakesink`. A missing factory is [`StartError::EncoderUnavailable`]; a
/// factory that fails to preroll is [`StartError::EncoderInitFailed`]. The
/// Vulkan encoder is probed through `vulkanupload` because its sink pad only
/// accepts Vulkan image memory.
pub fn probe_encoder(
    spec: &'static EncoderSpec,
    source: &VideoInputInfo,
) -> Result<ResolvedEncoder, StartError> {
    if gst::ElementFactory::find(spec.factory).is_none() {
        return Err(StartError::EncoderUnavailable(spec.factory.into()));
    }

    let pipeline = build_probe_pipeline(spec)?;
    let result = match pipeline.set_state(gst::State::Paused) {
        Err(err) => Err(StartError::EncoderInitFailed(format!(
            "{} probe failed to start: {err}",
            spec.factory
        ))),
        Ok(_) => wait_for_probe(&pipeline, spec),
    };
    let _ = pipeline.set_state(gst::State::Null);
    result?;

    Ok(ResolvedEncoder {
        spec,
        zero_copy: spec.zero_copy && source.zero_copy,
        detail: format!("{} probe passed", spec.factory),
    })
}

/// Apply the encoder properties from `plan`.
///
/// The bitrate and keyframe/GOP interval are required: an encoder that does
/// not expose them is rejected with [`StartError::EncoderInitFailed`]. A
/// rate-control property declared with `rate_control_required` is required as
/// well; the optional ones are only set when the factory exposes them. The
/// x264 speed preset, the B-frame limit, and the VA tuning knobs are optional
/// because hardware encoders differ in which of them they provide.
///
/// Numeric values are converted to the property's actual GLib type before
/// being set. Hardware encoders mix `gint` and `guint` GOP properties, and
/// GLib silently ignores a value of the wrong type.
pub fn apply_encoder_properties(
    element: &gst::Element,
    spec: &EncoderSpec,
    plan: &RecordingPlan,
) -> Result<(), StartError> {
    // AMF's `usage` selects the live-capture tuning mode; its default
    // rate-control method depends on this value.
    if spec.id == EncoderId::Amf {
        set_property_from_str_if_present(element, spec, "usage", "low-latency")?;
    }

    // Select a bitrate-targeting rate-control mode before the bitrate itself;
    // Vulkan's default is CQP and AMF's default is usage-dependent, so setting
    // `bitrate` alone would not honor the recording plan.
    if let (Some(property), Some(value)) = (spec.rate_control_property, spec.rate_control_value) {
        if spec.rate_control_required {
            set_required_property_from_str(element, spec, property, value)?;
        } else {
            set_property_from_str_if_present(element, spec, property, value)?;
        }
    }

    set_required_property(element, spec, spec.bitrate_property, plan.bitrate_kbps)?;

    if spec.id == EncoderId::Amf {
        // `amfh264enc.rate-control=vbr` is AMF's peak-constrained VBR. The
        // verified upstream peak property is `max-bitrate` (kbit/sec); bound
        // the peak at 1.5x the target instead of letting AMF use the device
        // maximum, while still allowing short scene-change bursts.
        let peak_bitrate = plan.bitrate_kbps.saturating_mul(3) / 2;
        set_property_if_present(element, spec, "max-bitrate", peak_bitrate)?;
    }

    let keyframe_interval = plan.fps.as_u32() * 2;
    let keyframe_property = spec
        .keyframe_property
        .or(spec.gop_property)
        .ok_or_else(|| {
            StartError::EncoderInitFailed(format!(
                "`{}` has no keyframe or GOP property",
                spec.factory
            ))
        })?;
    set_required_property(element, spec, keyframe_property, keyframe_interval)?;

    if spec.id == EncoderId::X264 {
        // x264's speed preset changes B-frame settings, so order matters:
        // preset first, then the explicit low-latency B-frame limit.
        set_property_from_str_if_present(element, spec, "speed-preset", "veryfast")?;
    }
    if let Some(property) = spec.bframes_property {
        set_property_if_present(element, spec, property, 0u32)?;
    }
    if spec.id == EncoderId::X264 {
        set_property_if_present(element, spec, "rc-lookahead", 0i32)?;
    }

    if spec.id == EncoderId::Va {
        set_property_if_present(element, spec, "target-percentage", 100u32)?;
    }

    Ok(())
}

/// Build the one-frame pipeline used by [`probe_encoder`].
fn build_probe_pipeline(spec: &EncoderSpec) -> Result<gst::Pipeline, StartError> {
    let mut elements = Vec::new();

    let src = make_probe_element("videotestsrc", spec)?;
    src.set_property("num-buffers", 1i32);
    src.set_property("is-live", false);
    elements.push(src);

    elements.push(probe_caps_filter(probe_raw_caps(), spec)?);

    if spec.id == EncoderId::Vulkan {
        if gst::ElementFactory::find("vulkanupload").is_none() {
            return Err(StartError::EncoderInitFailed(format!(
                "vulkanupload is not available for the {} probe",
                spec.factory
            )));
        }
        elements.push(make_probe_element("vulkanupload", spec)?);
        elements.push(probe_caps_filter(probe_vulkan_caps(), spec)?);
    }

    elements.push(make_probe_element(spec.factory, spec)?);

    let sink = make_probe_element("fakesink", spec)?;
    sink.set_property("sync", false);
    elements.push(sink);

    let pipeline = gst::Pipeline::new();
    pipeline.add_many(elements.iter()).map_err(|err| {
        StartError::EncoderInitFailed(format!(
            "failed to build the {} probe pipeline: {err}",
            spec.factory
        ))
    })?;
    gst::Element::link_many(elements.iter()).map_err(|err| {
        StartError::EncoderInitFailed(format!(
            "failed to link the {} probe pipeline: {err}",
            spec.factory
        ))
    })?;

    Ok(pipeline)
}

/// Preroll the probe pipeline, treating GStreamer errors as encoder failures.
fn wait_for_probe(pipeline: &gst::Pipeline, spec: &EncoderSpec) -> Result<(), StartError> {
    let bus = pipeline.bus().ok_or_else(|| {
        StartError::EncoderInitFailed(format!("{} probe has no message bus", spec.factory))
    })?;

    let message = bus.timed_pop_filtered(
        PROBE_TIMEOUT,
        &[gst::MessageType::AsyncDone, gst::MessageType::Error],
    );

    match message {
        None => Err(StartError::EncoderInitFailed(format!(
            "{} probe timed out after 5 seconds",
            spec.factory
        ))),
        Some(message) => match message.view() {
            gst::MessageView::Error(error) => Err(StartError::EncoderInitFailed(format!(
                "{} probe failed: {}",
                spec.factory,
                error.error()
            ))),
            _ => Ok(()),
        },
    }
}

/// Create an element for the probe pipeline.
fn make_probe_element(factory: &str, spec: &EncoderSpec) -> Result<gst::Element, StartError> {
    gst::ElementFactory::make(factory).build().map_err(|err| {
        StartError::EncoderInitFailed(format!(
            "failed to create `{factory}` for the {} probe: {err}",
            spec.factory
        ))
    })
}

/// Create the capsfilter that feeds the encoder in the probe.
fn probe_caps_filter(caps: gst::Caps, spec: &EncoderSpec) -> Result<gst::Element, StartError> {
    let element = make_probe_element("capsfilter", spec)?;
    element.set_property("caps", caps);
    Ok(element)
}

/// System-memory NV12 caps for the probe source.
fn probe_raw_caps() -> gst::Caps {
    gst::Caps::builder("video/x-raw")
        .field("format", "NV12")
        .field("width", PROBE_WIDTH)
        .field("height", PROBE_HEIGHT)
        .field("framerate", gst::Fraction::new(60, 1))
        .build()
}

/// Vulkan-image NV12 caps between `vulkanupload` and the Vulkan encoder.
fn probe_vulkan_caps() -> gst::Caps {
    let structure = gst::Structure::builder("video/x-raw")
        .field("format", "NV12")
        .field("width", PROBE_WIDTH)
        .field("height", PROBE_HEIGHT)
        .field("framerate", gst::Fraction::new(60, 1))
        .build();

    gst::Caps::builder_full_with_features(gst::CapsFeatures::new(["memory:VulkanImage"]))
        .structure(structure)
        .build()
}

/// Set `property` on `element`, failing when the element does not expose it.
fn set_required_property<V: Into<gst::glib::Value>>(
    element: &gst::Element,
    spec: &EncoderSpec,
    property: &str,
    value: V,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Err(StartError::EncoderInitFailed(format!(
            "`{}` has no `{property}` property",
            spec.factory
        )));
    }

    set_property(element, spec, property, value)
}

/// Set `property` when the element exposes it.
fn set_property_if_present<V: Into<gst::glib::Value>>(
    element: &gst::Element,
    spec: &EncoderSpec,
    property: &str,
    value: V,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Ok(());
    }

    set_property(element, spec, property, value)
}

/// Set `property` and report a failed setter as an encoder failure.
fn set_property<V: Into<gst::glib::Value>>(
    element: &gst::Element,
    spec: &EncoderSpec,
    property: &str,
    value: V,
) -> Result<(), StartError> {
    let value = coerce_property_value(element, spec, property, value.into())?;
    catch_unwind(AssertUnwindSafe(|| {
        element.set_property_from_value(property, &value);
    }))
    .map_err(|_| {
        StartError::EncoderInitFailed(format!("failed to set `{}.{property}`", spec.factory))
    })
}

/// Convert `value` to the GLib type declared by `property`.
///
/// GLib silently ignores a setter whose value type differs from the property,
/// which would turn a planned bitrate or GOP size into the factory default.
fn coerce_property_value(
    element: &gst::Element,
    spec: &EncoderSpec,
    property: &str,
    value: gst::glib::Value,
) -> Result<gst::glib::Value, StartError> {
    let Some(pspec) = element.find_property(property) else {
        return Ok(value);
    };
    let expected = pspec.value_type();
    if value.type_() == expected {
        return Ok(value);
    }

    value.transform_with_type(expected).map_err(|_| {
        StartError::EncoderInitFailed(format!(
            "`{}.{property}` expects `{expected}`, cannot set `{}`",
            spec.factory,
            value.type_()
        ))
    })
}

/// Set a string/enum `property` when the element exposes it.
fn set_property_from_str_if_present(
    element: &gst::Element,
    spec: &EncoderSpec,
    property: &str,
    value: &str,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Ok(());
    }

    set_property_from_str(element, spec, property, value)
}

/// Set a string/enum `property`, failing when the element does not expose it.
fn set_required_property_from_str(
    element: &gst::Element,
    spec: &EncoderSpec,
    property: &str,
    value: &str,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Err(StartError::EncoderInitFailed(format!(
            "`{}` has no `{property}` property",
            spec.factory
        )));
    }

    set_property_from_str(element, spec, property, value)
}

/// Set a string/enum `property` and report a failed setter.
fn set_property_from_str(
    element: &gst::Element,
    spec: &EncoderSpec,
    property: &str,
    value: &str,
) -> Result<(), StartError> {
    catch_unwind(AssertUnwindSafe(|| {
        element.set_property_from_str(property, value);
    }))
    .map_err(|_| {
        StartError::EncoderInitFailed(format!(
            "failed to set `{}.{property}` to `{value}`",
            spec.factory
        ))
    })
}

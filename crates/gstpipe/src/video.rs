// SPDX-License-Identifier: GPL-3.0-or-later

//! Video branch of the recording pipeline.
//!
//! [`build_video_chain`] takes an already-created source element and wraps it,
//! together with the conversion chain, an H.264 encoder, and `h264parse`, in a
//! [`gst::Bin`] that exposes a ghost `src` pad. The caller links that pad to
//! the muxer.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::{ColorRange, EncoderId};
use vrc_core::encoder::{EncoderSpec, Platform};
use vrc_core::error::StartError;
use vrc_core::plan::RecordingPlan;

/// Built video branch and its most recent source-buffer timestamp.
pub struct VideoChain {
    /// Bin owning the source, conversion chain, encoder, and parser.
    pub bin: gst::Bin,
    /// Updated by a non-blocking probe on every source buffer.
    pub last_frame: Arc<Mutex<Option<Instant>>>,
}

/// Conversion strategy inserted between the source and the encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Conversion {
    /// `videoconvert ! videoscale ! videorate` in system memory.
    Software,
    /// `vapostproc ! videorate` producing VA memory.
    Va,
    /// `videoconvert ! videoscale ! videorate` producing NV12.
    Nv,
    /// `videoconvert ! videoscale ! videorate ! vulkanupload` producing Vulkan
    /// image memory.
    Vulkan,
    /// `d3d11convert` producing D3D11 memory.
    D3d11,
}

/// Build the H.264 video branch around `src`.
///
/// `src` is owned by the returned bin. The bin exposes a ghost `src` pad with
/// caps `video/x-h264, profile=high, stream-format=avc, alignment=au` so the
/// caller can link it directly to `mp4mux`.
///
/// `platform` is the runtime host platform: it selects the Windows-specific
/// converter path. [`Platform::All`] is not a host and uses the non-Windows
/// converter chain.
pub fn build_video_chain(
    src: gst::Element,
    plan: &RecordingPlan,
    encoder: &EncoderSpec,
    platform: Platform,
) -> Result<VideoChain, StartError> {
    if plan.output_width == 0 || plan.output_height == 0 {
        return Err(pipeline_error("video output dimensions must be non-zero"));
    }

    if gst::ElementFactory::find("h264parse").is_none() {
        return Err(pipeline_error("h264parse is not available"));
    }

    let conversion = conversion_for(encoder, platform);
    let last_frame = Arc::new(Mutex::new(None));
    attach_frame_probe(&src, &last_frame)?;

    let mut elements = Vec::new();
    elements.push(src);
    elements.push(make_element("queue")?);

    match conversion {
        Conversion::Software => {
            elements.push(make_element("videoconvert")?);
            elements.push(make_element("videoscale")?);
            if platform != Platform::Windows {
                elements.push(make_element("videorate")?);
            }
        }
        Conversion::Va => {
            elements.push(make_element("vapostproc")?);
            elements.push(make_element("videorate")?);
        }
        Conversion::Nv => {
            elements.push(make_element("videoconvert")?);
            elements.push(make_element("videoscale")?);
            elements.push(make_element("videorate")?);
        }
        Conversion::Vulkan => {
            elements.push(make_element("videoconvert")?);
            elements.push(make_element("videoscale")?);
            elements.push(make_element("videorate")?);
            if gst::ElementFactory::find("vulkanupload").is_none() {
                return Err(pipeline_error("vulkanupload is not available"));
            }
            elements.push(make_element("vulkanupload")?);
        }
        Conversion::D3d11 => {
            elements.push(make_element("d3d11convert")?);
        }
    }

    let raw_caps_filter = make_element("capsfilter")?;
    raw_caps_filter.set_property("caps", raw_caps(plan, conversion));
    elements.push(raw_caps_filter);

    let encoder_element = make_element(encoder.factory)?;
    apply_encoder_properties(&encoder_element, plan, encoder)?;
    elements.push(encoder_element);

    elements.push(make_element("h264parse")?);

    let h264_caps_filter = make_element("capsfilter")?;
    h264_caps_filter.set_property("caps", h264_caps());
    elements.push(h264_caps_filter.clone());

    let bin = gst::Bin::new();
    bin.add_many(elements.iter())
        .map_err(|err| pipeline_error(format!("failed to add video elements to the bin: {err}")))?;
    gst::Element::link_many(elements.iter())
        .map_err(|err| pipeline_error(format!("failed to link the video chain: {err}")))?;

    let target = h264_caps_filter
        .static_pad("src")
        .ok_or_else(|| pipeline_error("h264 capsfilter has no static `src` pad"))?;
    let ghost = gst::GhostPad::builder_with_target(&target)
        .map_err(|err| pipeline_error(format!("failed to create the video ghost pad: {err}")))?
        .name("src")
        .build();
    bin.add_pad(&ghost)
        .map_err(|err| pipeline_error(format!("failed to export the video chain: {err}")))?;

    Ok(VideoChain { bin, last_frame })
}

/// Choose the converter chain for `encoder` on `platform`.
fn conversion_for(encoder: &EncoderSpec, platform: Platform) -> Conversion {
    if platform == Platform::Windows {
        return if encoder.id == EncoderId::X264 {
            Conversion::Software
        } else {
            Conversion::D3d11
        };
    }

    match encoder.id {
        EncoderId::Va => Conversion::Va,
        EncoderId::Nv => Conversion::Nv,
        EncoderId::Vulkan => Conversion::Vulkan,
        _ => Conversion::Software,
    }
}

/// Raw-video caps requested before the encoder.
fn raw_caps(plan: &RecordingPlan, conversion: Conversion) -> gst::Caps {
    let (format, features) = match conversion {
        Conversion::Software => ("I420", gst::CapsFeatures::new_empty()),
        Conversion::Va => ("NV12", gst::CapsFeatures::new(["memory:VAMemory"])),
        Conversion::Nv => ("NV12", gst::CapsFeatures::new_empty()),
        Conversion::Vulkan => ("NV12", gst::CapsFeatures::new(["memory:VulkanImage"])),
        Conversion::D3d11 => ("NV12", gst::CapsFeatures::new(["memory:D3D11Memory"])),
    };

    let range = match plan.color_range {
        ColorRange::Limited => "limited",
        ColorRange::Full => "full",
    };

    let structure = gst::Structure::builder("video/x-raw")
        .field("format", format)
        .field("width", plan.output_width as i32)
        .field("height", plan.output_height as i32)
        .field("framerate", gst::Fraction::new(plan.fps.as_u32() as i32, 1))
        .field("colorimetry", "bt709")
        .field("range", range)
        .build();

    gst::Caps::builder_full_with_features(features)
        .structure(structure)
        .build()
}

/// Caps exported by the video branch.
fn h264_caps() -> gst::Caps {
    gst::Caps::builder("video/x-h264")
        .field("profile", "high")
        .field("stream-format", "avc")
        .field("alignment", "au")
        .build()
}

/// Apply the encoder properties from `plan`.
///
/// Properties that the element does not expose are skipped: hardware encoders
/// differ in which rate-control knobs they provide.
fn apply_encoder_properties(
    element: &gst::Element,
    plan: &RecordingPlan,
    encoder: &EncoderSpec,
) -> Result<(), StartError> {
    let factory = encoder.factory;

    set_property_if_present(
        element,
        factory,
        encoder.bitrate_property,
        plan.bitrate_kbps,
    )?;

    let keyframe_interval = plan.fps.as_u32() * 2;
    if let Some(property) = encoder.keyframe_property.or(encoder.gop_property) {
        set_property_if_present(element, factory, property, keyframe_interval)?;
    }

    if encoder.id == EncoderId::X264 {
        set_property_from_str_if_present(element, factory, "speed-preset", "veryfast")?;
        set_property_if_present(element, factory, "bframes", 0u32)?;
        set_property_if_present(element, factory, "rc-lookahead", 0i32)?;
    }

    if encoder.id == EncoderId::Va {
        set_property_from_str_if_present(element, factory, "rate-control", "vbr")?;
    }

    Ok(())
}

/// Set `property` when the element exposes it.
///
/// gstreamer-rs property setters panic instead of returning errors, so the
/// panic is caught and reported as [`StartError::EncoderInitFailed`].
fn set_property_if_present<V: Into<gst::glib::Value>>(
    element: &gst::Element,
    factory: &str,
    property: &str,
    value: V,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Ok(());
    }

    catch_unwind(AssertUnwindSafe(|| element.set_property(property, value)))
        .map_err(|_| StartError::EncoderInitFailed(format!("failed to set `{factory}.{property}`")))
}

/// Set a string/enum `property` when the element exposes it.
fn set_property_from_str_if_present(
    element: &gst::Element,
    factory: &str,
    property: &str,
    value: &str,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Ok(());
    }

    catch_unwind(AssertUnwindSafe(|| {
        element.set_property_from_str(property, value)
    }))
    .map_err(|_| {
        StartError::EncoderInitFailed(format!("failed to set `{factory}.{property}` to `{value}`"))
    })
}

/// Create an element or report a pipeline error.
fn make_element(factory: &str) -> Result<gst::Element, StartError> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|err| pipeline_error(format!("failed to create `{factory}`: {err}")))
}

/// Attach a non-blocking probe that records when a source buffer arrives.
fn attach_frame_probe(
    src: &gst::Element,
    last_frame: &Arc<Mutex<Option<Instant>>>,
) -> Result<(), StartError> {
    let pad = src
        .static_pad("src")
        .ok_or_else(|| pipeline_error("video source has no static `src` pad"))?;

    let last_frame = Arc::clone(last_frame);
    pad.add_probe(gst::PadProbeType::BUFFER, move |_pad, _info| {
        store_frame_time(&last_frame);
        gst::PadProbeReturn::Ok
    })
    .ok_or_else(|| pipeline_error("failed to attach a frame probe to the video source"))?;

    Ok(())
}

fn store_frame_time(last_frame: &Mutex<Option<Instant>>) {
    match last_frame.lock() {
        Ok(mut slot) => *slot = Some(Instant::now()),
        Err(poisoned) => *poisoned.into_inner() = Some(Instant::now()),
    }
}

fn pipeline_error(detail: impl std::fmt::Display) -> StartError {
    StartError::PipelineError(detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use vrc_core::config::Config;
    use vrc_core::encoder::ENCODERS;

    #[test]
    fn zero_output_dimensions_are_rejected() {
        crate::init().unwrap();
        let plan =
            RecordingPlan::from_config(&Config::default(), chrono::Local::now(), Path::new("/tmp"));
        assert_eq!((plan.output_width, plan.output_height), (0, 0));

        let encoder = ENCODERS
            .iter()
            .find(|encoder| encoder.id == EncoderId::X264)
            .unwrap();
        let src = gst::ElementFactory::make("videotestsrc").build().unwrap();

        let error = match build_video_chain(src, &plan, encoder, Platform::Linux) {
            Ok(_) => panic!("zero output dimensions must be rejected"),
            Err(error) => error,
        };
        assert!(matches!(error, StartError::PipelineError(_)));
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Audio branch of the recording pipeline.
//!
//! [`build_audio_chain`] mixes the enabled sources into one AAC track. Every
//! source lives inside its own normalization bin: the source is converted to
//! 48 kHz stereo `F32LE`, its volume is applied, and peaks are limited. The
//! mixed signal is limited again and converted to `S16LE`, because the AAC
//! encoders reject float input.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::audio::{LIMITER_RATIO, LIMITER_THRESHOLD, db_to_linear};
use vrc_core::config::TrackLayout;
use vrc_core::error::StartError;

use crate::check::aac_factory;

/// Sample rate of the mix and of the encoded track.
const SAMPLE_RATE: i32 = 48_000;

/// Channel count of the mix and of the encoded track.
const CHANNELS: i32 = 2;

/// One audio source feeding the mix.
pub struct AudioSourceSpec {
    /// Source element, owned by the audio bin once the chain is built.
    pub element: gst::Element,
    /// Gain applied before the mixer.
    pub volume_db: f32,
    /// Disabled sources are replaced by silence but keep their handle.
    pub enabled: bool,
    /// Source label used in diagnostics.
    pub name: &'static str,
    /// Producer handle kept alive for the lifetime of the chain.
    pub handle: Option<Box<dyn Any + Send>>,
}

/// Built mixed audio branch.
pub struct AudioChain {
    /// Bin owning the sources, mixer, limiter, and AAC encoder.
    pub bin: gst::Bin,
    /// Producer handles kept alive for the lifetime of the chain.
    pub handles: Vec<Box<dyn Any + Send>>,
}

/// Build the single mixed AAC track.
///
/// Only [`TrackLayout::One`] is implemented here. The multi-track layouts are
/// built by `build_audio_tracks` in the follow-up task.
pub fn build_audio_chain(
    vrchat: Option<AudioSourceSpec>,
    mic: Option<AudioSourceSpec>,
    layout: TrackLayout,
) -> Result<AudioChain, StartError> {
    if layout != TrackLayout::One {
        return Err(StartError::Other(
            "track layouts 2 and 3 are implemented by Task 14".into(),
        ));
    }

    let mut sources = Vec::new();
    let mut handles = Vec::new();
    for spec in [vrchat, mic].into_iter().flatten() {
        let AudioSourceSpec {
            element,
            volume_db,
            enabled,
            name,
            handle,
        } = spec;
        if let Some(handle) = handle {
            handles.push(handle);
        }

        if enabled {
            sources.push(normalize_audio_inner(element, volume_db)?);
        } else {
            let silence = silence_spec(name);
            sources.push(normalize_audio_inner(silence.element, 0.0)?);
        }
    }

    if sources.is_empty() {
        let silence = silence_spec("silence");
        sources.push(normalize_audio_inner(silence.element, 0.0)?);
    }

    let factory =
        aac_factory().ok_or_else(|| StartError::EncoderUnavailable("AAC encoder".into()))?;
    let mixer = make_element("audiomixer")?;
    let limiter = make_limiter()?;
    let convert = make_element("audioconvert")?;
    let encoder_caps = make_caps_filter(encoder_caps())?;
    let encoder = make_element(factory)?;
    configure_aac_encoder(&encoder, factory)?;
    let parser = make_element("aacparse")?;

    let bin = gst::Bin::new();
    bin.add_many(sources.iter())
        .map_err(|err| pipeline_error(format!("failed to add the audio sources: {err}")))?;
    bin.add_many([&mixer, &limiter, &convert, &encoder_caps, &encoder, &parser])
        .map_err(|err| pipeline_error(format!("failed to add the audio elements: {err}")))?;

    for source in &sources {
        let src = source
            .static_pad("src")
            .ok_or_else(|| pipeline_error("normalized audio source has no `src` pad"))?;
        let sink = mixer
            .request_pad_simple("sink_%u")
            .ok_or_else(|| pipeline_error("failed to request an audiomixer sink pad"))?;
        src.link(&sink).map_err(|err| {
            pipeline_error(format!(
                "failed to link `{}` to the audiomixer: {err}",
                source.name()
            ))
        })?;
    }

    gst::Element::link_many([&mixer, &limiter, &convert, &encoder_caps, &encoder, &parser])
        .map_err(|err| pipeline_error(format!("failed to link the audio chain: {err}")))?;

    let target = parser
        .static_pad("src")
        .ok_or_else(|| pipeline_error("aacparse has no static `src` pad"))?;
    let ghost = gst::GhostPad::builder_with_target(&target)
        .map_err(|err| pipeline_error(format!("failed to create the audio ghost pad: {err}")))?
        .name("src")
        .build();
    bin.add_pad(&ghost)
        .map_err(|err| pipeline_error(format!("failed to export the audio chain: {err}")))?;

    Ok(AudioChain { bin, handles })
}

/// Wrap `element` in a bin that converts to 48 kHz stereo `F32LE`, applies
/// `volume_db`, and limits peaks.
///
/// The returned element is a [`gst::Bin`] that owns `element`. Callers link
/// its ghost `src` pad; when the source exposes a sink pad, the bin also
/// forwards it through a ghost `sink` pad.
///
/// Panics when the normalization elements cannot be created or configured.
/// [`build_audio_chain`] uses the fallible internal variant instead.
pub fn normalize_audio(element: gst::Element, volume_db: f32) -> gst::Element {
    normalize_audio_inner(element, volume_db)
        .unwrap_or_else(|err| panic!("failed to normalize the audio source: {err}"))
}

/// Normalization bin used by [`build_audio_chain`].
fn normalize_audio_inner(
    element: gst::Element,
    volume_db: f32,
) -> Result<gst::Element, StartError> {
    let convert = make_element("audioconvert")?;
    let resample = make_element("audioresample")?;
    let caps = make_caps_filter(mix_caps())?;
    let volume = make_element("volume")?;
    set_property(&volume, "volume", db_to_linear(volume_db))?;
    let limiter = make_limiter()?;

    let bin = gst::Bin::new();
    let elements = [&element, &convert, &resample, &caps, &volume, &limiter];
    bin.add_many(elements)
        .map_err(|err| pipeline_error(format!("failed to add the audio normalization: {err}")))?;
    gst::Element::link_many(elements)
        .map_err(|err| pipeline_error(format!("failed to link the audio normalization: {err}")))?;

    if let Some(target) = element.static_pad("sink") {
        let ghost = gst::GhostPad::builder_with_target(&target)
            .map_err(|err| pipeline_error(format!("failed to create the audio sink pad: {err}")))?
            .name("sink")
            .build();
        bin.add_pad(&ghost)
            .map_err(|err| pipeline_error(format!("failed to export the audio sink: {err}")))?;
    }

    let target = limiter
        .static_pad("src")
        .ok_or_else(|| pipeline_error("audio limiter has no static `src` pad"))?;
    let ghost = gst::GhostPad::builder_with_target(&target)
        .map_err(|err| pipeline_error(format!("failed to create the normalized audio pad: {err}")))?
        .name("src")
        .build();
    bin.add_pad(&ghost)
        .map_err(|err| pipeline_error(format!("failed to export the normalized audio: {err}")))?;

    Ok(bin.upcast())
}

/// Create a silent source that keeps the mixer fed while a capture is
/// disabled or absent.
pub fn silence_spec(name: &'static str) -> AudioSourceSpec {
    let element = test_tone(name);
    element.set_property_from_str("wave", "silence");
    AudioSourceSpec {
        element,
        volume_db: 0.0,
        enabled: true,
        name,
        handle: None,
    }
}

/// Sine source for integration tests.
///
/// This helper is not feature-gated so integration tests can use the crate
/// without enabling extra features.
pub fn test_source(name: &'static str, freq: f64) -> AudioSourceSpec {
    let element = test_tone(name);
    element.set_property_from_str("wave", "sine");
    element.set_property("freq", freq);
    AudioSourceSpec {
        element,
        volume_db: 0.0,
        enabled: true,
        name,
        handle: None,
    }
}

/// Create the live `audiotestsrc` shared by the silence and test sources.
fn test_tone(name: &'static str) -> gst::Element {
    gst::ElementFactory::make("audiotestsrc")
        .property("is-live", true)
        .property("samplesperbuffer", 1024i32)
        .build()
        .unwrap_or_else(|err| panic!("failed to create the audio test source `{name}`: {err}"))
}

/// Create a filtered limiter configured as a hard-knee compressor.
fn make_limiter() -> Result<gst::Element, StartError> {
    let limiter = make_element("audiodynamic")?;
    set_property_from_str(&limiter, "mode", "compressor")?;
    set_property_from_str(&limiter, "characteristics", "hard-knee")?;
    set_property(&limiter, "ratio", LIMITER_RATIO as f32)?;
    set_property(&limiter, "threshold", LIMITER_THRESHOLD as f32)?;
    Ok(limiter)
}

/// Apply the AAC encoder properties required by the recording plan.
fn configure_aac_encoder(element: &gst::Element, factory: &str) -> Result<(), StartError> {
    set_property_if_present(element, "bitrate", 192_000i32)?;

    match factory {
        "aacenc" => set_property_from_str_if_present(element, "profile", "lc"),
        "fdkaacenc" => set_property_from_str_if_present(element, "rate-control", "cbr"),
        _ => Ok(()),
    }
}

/// Caps of the mixed float signal.
fn mix_caps() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("rate", SAMPLE_RATE)
        .field("channels", CHANNELS)
        .field("layout", "interleaved")
        .build()
}

/// Caps required by the AAC encoders.
fn encoder_caps() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "S16LE")
        .field("rate", SAMPLE_RATE)
        .field("channels", CHANNELS)
        .field("layout", "interleaved")
        .build()
}

/// Create a `capsfilter` with `caps`.
fn make_caps_filter(caps: gst::Caps) -> Result<gst::Element, StartError> {
    let filter = make_element("capsfilter")?;
    set_property(&filter, "caps", caps)?;
    Ok(filter)
}

/// Create an element or report a pipeline error.
fn make_element(factory: &str) -> Result<gst::Element, StartError> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|err| pipeline_error(format!("failed to create `{factory}`: {err}")))
}

/// Set `property` when the element exposes it.
///
/// gstreamer-rs property setters panic instead of returning errors, so the
/// panic is caught and reported as [`StartError::EncoderInitFailed`].
fn set_property_if_present<V: Into<gst::glib::Value>>(
    element: &gst::Element,
    property: &str,
    value: V,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Ok(());
    }
    set_property(element, property, value)
}

/// Set a string/enum `property` when the element exposes it.
fn set_property_from_str_if_present(
    element: &gst::Element,
    property: &str,
    value: &str,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Ok(());
    }
    set_property_from_str(element, property, value)
}

/// Set a property, reporting the element and property on failure.
fn set_property<V: Into<gst::glib::Value>>(
    element: &gst::Element,
    property: &str,
    value: V,
) -> Result<(), StartError> {
    catch_unwind(AssertUnwindSafe(|| element.set_property(property, value))).map_err(|_| {
        StartError::EncoderInitFailed(format!(
            "failed to set `{}` on `{}`",
            property,
            element.name()
        ))
    })
}

/// Set a string/enum property, reporting the element and property on failure.
fn set_property_from_str(
    element: &gst::Element,
    property: &str,
    value: &str,
) -> Result<(), StartError> {
    catch_unwind(AssertUnwindSafe(|| {
        element.set_property_from_str(property, value)
    }))
    .map_err(|_| {
        StartError::EncoderInitFailed(format!(
            "failed to set `{}` to `{value}` on `{}`",
            property,
            element.name()
        ))
    })
}

fn pipeline_error(detail: impl std::fmt::Display) -> StartError {
    StartError::PipelineError(detail.to_string())
}

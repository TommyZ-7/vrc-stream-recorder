// SPDX-License-Identifier: GPL-3.0-or-later

//! Audio branches of the recording pipeline.
//!
//! [`build_audio_tracks`] builds the one-, two-, or three-track AAC layouts in
//! a single [`gst::Bin`]. Every enabled source is normalized once to 48 kHz
//! stereo `F32LE`, its volume is applied, and peaks are limited. When a source
//! feeds both the mix and a dedicated track, a `tee` shares the normalized
//! signal. Disabled or missing sources keep their dedicated track silent and
//! are omitted from the mix.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::audio::{LIMITER_RATIO, LIMITER_THRESHOLD, db_to_linear};
use vrc_core::config::TrackLayout;
use vrc_core::error::StartError;

pub use vrc_platform::audio::AudioSourceSpec;

use crate::check::aac_factory;

/// Sample rate of the mix and of the encoded track.
const SAMPLE_RATE: i32 = 48_000;

/// Channel count of the mix and of the encoded track.
const CHANNELS: i32 = 2;

/// Default source labels, in mux order.
const SOURCE_NAMES: [&str; 2] = ["vrchat", "mic"];

/// Ghost pad names, in mux order.
const TRACK_PAD_NAMES: [&str; 3] = ["src_0", "src_1", "src_2"];

/// Name of the silence source used when the mix has no enabled input.
const MIX_SILENCE_NAME: &str = "silence";

/// Built audio tracks exported as ghost `src` pads in mux order.
pub struct AudioTrackSet {
    /// Bin owning every source, mixer, limiter, and AAC encoder.
    pub bin: gst::Bin,
    /// Ghost `src` pads named `src_0`, `src_1`, ... in mux order.
    pub src_pads: Vec<gst::Pad>,
    /// Producer handles kept alive for the lifetime of the chain.
    pub handles: Vec<Box<dyn Any + Send>>,
}

/// Built mixed audio branch.
pub struct AudioChain {
    /// Bin owning the sources, mixer, limiter, and AAC encoder.
    pub bin: gst::Bin,
    /// Producer handles kept alive for the lifetime of the chain.
    pub handles: Vec<Box<dyn Any + Send>>,
}

/// Build the audio tracks selected by `layout`.
///
/// Layout one mixes every enabled source into one AAC track. Layout two gives
/// VRChat and mic a dedicated track each. Layout three adds those dedicated
/// tracks to the mixed track. Every enabled source is normalized once; in
/// layout three a `tee` feeds both the mix and the dedicated encoder.
///
/// A disabled or missing source is omitted from the mix and its dedicated
/// track is filled with silence. When the mix has no enabled source at all, it
/// receives one silence source.
pub fn build_audio_tracks(
    vrchat: Option<AudioSourceSpec>,
    mic: Option<AudioSourceSpec>,
    layout: TrackLayout,
) -> Result<AudioTrackSet, StartError> {
    let factory =
        aac_factory().ok_or_else(|| StartError::EncoderUnavailable("AAC encoder".into()))?;
    let bin = gst::Bin::new();
    let mut handles = Vec::new();
    let mut names = SOURCE_NAMES;
    let mut sources: Vec<Option<gst::Pad>> = Vec::with_capacity(2);

    for (index, spec) in [vrchat, mic].into_iter().enumerate() {
        let Some(spec) = spec else {
            sources.push(None);
            continue;
        };

        names[index] = spec.name;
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
            let normalized = normalize_audio_named(element, volume_db, name)?;
            bin.add(&normalized).map_err(|err| {
                pipeline_error(format!("failed to add the audio source `{name}`: {err}"))
            })?;
            sources.push(Some(static_src_pad(&normalized)?));
        } else {
            sources.push(None);
        }
    }

    let mut src_pads = Vec::with_capacity(layout as usize);
    match layout {
        TrackLayout::One => {
            let mut branches: Vec<gst::Pad> = sources.iter().flatten().cloned().collect();
            if branches.is_empty() {
                branches.push(add_silence_source(&bin, MIX_SILENCE_NAME)?);
            }
            src_pads.push(add_mix_track(&bin, &branches, factory, TRACK_PAD_NAMES[0])?);
        }
        TrackLayout::Two => {
            for (index, source) in sources.iter().enumerate() {
                let branch = match source {
                    Some(source) => source.clone(),
                    None => add_silence_source(&bin, names[index])?,
                };
                src_pads.push(add_aac_track(
                    &bin,
                    &branch,
                    factory,
                    TRACK_PAD_NAMES[index],
                )?);
            }
        }
        TrackLayout::Three => {
            let mut tees: Vec<Option<gst::Element>> = Vec::with_capacity(2);
            for source in &sources {
                let Some(source) = source else {
                    tees.push(None);
                    continue;
                };

                let tee = make_element("tee")?;
                bin.add(&tee).map_err(|err| {
                    pipeline_error(format!("failed to add the audio `tee`: {err}"))
                })?;
                let sink = tee
                    .static_pad("sink")
                    .ok_or_else(|| pipeline_error("audio `tee` has no static `sink` pad"))?;
                source.link(&sink).map_err(|err| {
                    pipeline_error(format!("failed to link a source to the audio `tee`: {err}"))
                })?;
                tees.push(Some(tee));
            }

            let mut branches = Vec::with_capacity(tees.len());
            for tee in tees.iter().flatten() {
                branches.push(request_tee_pad(tee)?);
            }
            if branches.is_empty() {
                branches.push(add_silence_source(&bin, MIX_SILENCE_NAME)?);
            }
            src_pads.push(add_mix_track(&bin, &branches, factory, TRACK_PAD_NAMES[0])?);

            for (index, tee) in tees.iter().enumerate() {
                let branch = match tee {
                    Some(tee) => request_tee_pad(tee)?,
                    None => add_silence_source(&bin, names[index])?,
                };
                src_pads.push(add_aac_track(
                    &bin,
                    &branch,
                    factory,
                    TRACK_PAD_NAMES[index + 1],
                )?);
            }
        }
    }

    Ok(AudioTrackSet {
        bin,
        src_pads,
        handles,
    })
}

/// Build the single mixed AAC track.
///
/// This wrapper keeps the single-track interface for callers that do not need
/// multi-track layouts. The returned bin exposes one ghost `src` pad.
pub fn build_audio_chain(
    vrchat: Option<AudioSourceSpec>,
    mic: Option<AudioSourceSpec>,
    layout: TrackLayout,
) -> Result<AudioChain, StartError> {
    if layout != TrackLayout::One {
        return Err(StartError::Other(
            "build_audio_chain supports only single-track layouts".into(),
        ));
    }

    let mut set = build_audio_tracks(vrchat, mic, layout)?;
    let track = set
        .src_pads
        .pop()
        .ok_or_else(|| pipeline_error("the single-track layout produced no audio track"))?;
    let ghost = track
        .downcast::<gst::GhostPad>()
        .map_err(|_| pipeline_error("the single-track layout did not produce a ghost pad"))?;
    let target = ghost
        .target()
        .ok_or_else(|| pipeline_error("the single-track audio pad has no target"))?;
    set.bin
        .remove_pad(&ghost)
        .map_err(|err| pipeline_error(format!("failed to replace the audio track pad: {err}")))?;

    let src = gst::GhostPad::builder_with_target(&target)
        .map_err(|err| pipeline_error(format!("failed to create the audio chain pad: {err}")))?
        .name("src")
        .build();
    set.bin
        .add_pad(&src)
        .map_err(|err| pipeline_error(format!("failed to export the audio chain: {err}")))?;

    Ok(AudioChain {
        bin: set.bin,
        handles: set.handles,
    })
}

/// Wrap `element` in a bin that converts to 48 kHz stereo `F32LE`, applies
/// `volume_db`, and limits peaks.
///
/// The returned element is a [`gst::Bin`] that owns `element` and exposes a
/// ghost `src` pad.
///
/// # Panics
///
/// Panics when the normalization elements cannot be created or configured.
/// The builders use the fallible internal variant instead.
pub fn normalize_audio(element: gst::Element, volume_db: f32) -> gst::Element {
    normalize_audio_bin(gst::Bin::new(), element, volume_db)
        .unwrap_or_else(|err| panic!("failed to normalize the audio source: {err}"))
}

/// Normalize a source into a named bin used by [`build_audio_tracks`].
fn normalize_audio_named(
    element: gst::Element,
    volume_db: f32,
    name: &str,
) -> Result<gst::Element, StartError> {
    normalize_audio_bin(gst::Bin::with_name(name), element, volume_db)
}

/// Normalization bin shared by the fallible and panicking entry points.
fn normalize_audio_bin(
    bin: gst::Bin,
    element: gst::Element,
    volume_db: f32,
) -> Result<gst::Element, StartError> {
    let convert = make_element("audioconvert")?;
    let resample = make_element("audioresample")?;
    let caps = make_caps_filter(mix_caps())?;
    let volume = make_element("volume")?;
    set_property(&volume, "volume", db_to_linear(volume_db))?;
    let limiter = make_limiter()?;

    let elements = [&element, &convert, &resample, &caps, &volume, &limiter];
    bin.add_many(elements)
        .map_err(|err| pipeline_error(format!("failed to add the audio normalization: {err}")))?;
    gst::Element::link_many(elements)
        .map_err(|err| pipeline_error(format!("failed to link the audio normalization: {err}")))?;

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

/// Create a silent source that keeps a track fed while a capture is disabled
/// or absent.
///
/// # Panics
///
/// Panics when the silent source cannot be created. [`build_audio_tracks`]
/// uses the fallible internal variant instead.
pub fn silence_spec(name: &'static str) -> AudioSourceSpec {
    try_silence_spec(name)
        .unwrap_or_else(|err| panic!("failed to create the silent audio source `{name}`: {err}"))
}

/// Fallible silence source used by the track builders.
fn try_silence_spec(name: &'static str) -> Result<AudioSourceSpec, StartError> {
    let element = try_test_tone(name)?;
    set_property_from_str(&element, "wave", "silence")?;
    Ok(AudioSourceSpec {
        element,
        volume_db: 0.0,
        enabled: true,
        name,
        handle: None,
    })
}

/// Sine source for integration tests.
///
/// This helper is not feature-gated so integration tests can use the crate
/// without enabling extra features.
#[doc(hidden)]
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

/// Create the live `audiotestsrc` shared by the test sources.
fn test_tone(name: &'static str) -> gst::Element {
    try_test_tone(name).unwrap_or_else(|err| panic!("{err}"))
}

/// Create a live `audiotestsrc`.
fn try_test_tone(name: &'static str) -> Result<gst::Element, StartError> {
    gst::ElementFactory::make("audiotestsrc")
        .property("is-live", true)
        .property("samplesperbuffer", 1024i32)
        .build()
        .map_err(|err| {
            pipeline_error(format!(
                "failed to create the audio test source `{name}`: {err}"
            ))
        })
}

/// Add a silent normalized source and return its `src` pad.
fn add_silence_source(bin: &gst::Bin, name: &'static str) -> Result<gst::Pad, StartError> {
    let AudioSourceSpec {
        element,
        volume_db,
        name: source_name,
        ..
    } = try_silence_spec(name)?;
    let normalized = normalize_audio_named(element, volume_db, source_name)?;
    bin.add(&normalized).map_err(|err| {
        pipeline_error(format!(
            "failed to add the silent audio source `{name}`: {err}"
        ))
    })?;
    static_src_pad(&normalized)
}

/// Add an AAC encoder track fed by `source` and export it as `pad_name`.
fn add_aac_track(
    bin: &gst::Bin,
    source: &gst::Pad,
    factory: &str,
    pad_name: &str,
) -> Result<gst::Pad, StartError> {
    let convert = make_element("audioconvert")?;
    let caps = make_caps_filter(encoder_caps())?;
    let encoder = make_element(factory)?;
    configure_aac_encoder(&encoder, factory)?;
    let parser = make_element("aacparse")?;

    bin.add_many([&convert, &caps, &encoder, &parser])
        .map_err(|err| {
            pipeline_error(format!("failed to add the audio track `{pad_name}`: {err}"))
        })?;

    let sink = convert
        .static_pad("sink")
        .ok_or_else(|| pipeline_error("audioconvert has no static `sink` pad"))?;
    source.link(&sink).map_err(|err| {
        pipeline_error(format!(
            "failed to link the audio track `{pad_name}`: {err}"
        ))
    })?;
    link_chain(&[&convert, &caps, &encoder, &parser])?;

    let target = parser
        .static_pad("src")
        .ok_or_else(|| pipeline_error("aacparse has no static `src` pad"))?;
    let ghost = gst::GhostPad::builder_with_target(&target)
        .map_err(|err| {
            pipeline_error(format!(
                "failed to create the audio track `{pad_name}`: {err}"
            ))
        })?
        .name(pad_name)
        .build();
    bin.add_pad(&ghost).map_err(|err| {
        pipeline_error(format!(
            "failed to export the audio track `{pad_name}`: {err}"
        ))
    })?;
    Ok(ghost.upcast())
}

/// Add a mixer, a final limiter, and the AAC encoder track for the mix.
fn add_mix_track(
    bin: &gst::Bin,
    sources: &[gst::Pad],
    factory: &str,
    pad_name: &str,
) -> Result<gst::Pad, StartError> {
    let mixer = make_element("audiomixer")?;
    let limiter = make_limiter()?;
    bin.add_many([&mixer, &limiter])
        .map_err(|err| pipeline_error(format!("failed to add the audio mixer: {err}")))?;
    link_chain(&[&mixer, &limiter])?;

    for (index, source) in sources.iter().enumerate() {
        let sink = mixer
            .request_pad_simple("sink_%u")
            .ok_or_else(|| pipeline_error("failed to request an audiomixer sink pad"))?;
        source.link(&sink).map_err(|err| {
            pipeline_error(format!(
                "failed to link audio source {index} to the mixer: {err}"
            ))
        })?;
    }

    let limiter_src = static_src_pad(&limiter)?;
    add_aac_track(bin, &limiter_src, factory, pad_name)
}

/// Request one branch from a `tee`.
fn request_tee_pad(tee: &gst::Element) -> Result<gst::Pad, StartError> {
    tee.request_pad_simple("src_%u")
        .ok_or_else(|| pipeline_error("failed to request an audio `tee` src pad"))
}

/// Return the static `src` pad of `element`.
fn static_src_pad(element: &gst::Element) -> Result<gst::Pad, StartError> {
    element
        .static_pad("src")
        .ok_or_else(|| pipeline_error(format!("`{}` has no static `src` pad", element.name())))
}

/// Link adjacent elements in `elements`.
fn link_chain(elements: &[&gst::Element]) -> Result<(), StartError> {
    for pair in elements.windows(2) {
        pair[0].link(pair[1]).map_err(|err| {
            pipeline_error(format!(
                "failed to link `{}` to `{}`: {err}",
                pair[0].name(),
                pair[1].name()
            ))
        })?;
    }
    Ok(())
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

/// AAC target bitrate in bits per second.
const AAC_BITRATE_BPS: u32 = 192_000;

/// Apply the AAC encoder properties required by the recording plan.
fn configure_aac_encoder(element: &gst::Element, factory: &str) -> Result<(), StartError> {
    set_aac_bitrate(element)?;

    match factory {
        "aacenc" => set_encoder_property_from_str_if_present(element, "profile", "lc"),
        "fdkaacenc" => set_encoder_property_from_str_if_present(element, "rate-control", "cbr"),
        // Media Foundation's mfaacenc and VisualOn's voaacenc have no profile
        // property; their output caps are already AAC-LC and the bitrate
        // property above is the only required control.
        "mfaacenc" | "voaacenc" => Ok(()),
        _ => Ok(()),
    }
}

/// Set the AAC bitrate using the property's declared integer type.
///
/// `mfaacenc` declares `bitrate` as a `guint` (bits/sec), while `fdkaacenc`
/// and `voaacenc` use a signed integer. Setting an `i32` value on a `guint`
/// property can fail or be transformed unexpectedly, so the property spec
/// decides the value type. A missing bitrate property is an encoder
/// initialization failure rather than a silent constant-quality fallback.
fn set_aac_bitrate(element: &gst::Element) -> Result<(), StartError> {
    let pspec = element.find_property("bitrate").ok_or_else(|| {
        StartError::EncoderInitFailed(format!(
            "AAC encoder `{}` has no bitrate property",
            element.name()
        ))
    })?;

    match pspec.value_type() {
        gst::glib::Type::U32 => set_encoder_property(element, "bitrate", AAC_BITRATE_BPS),
        gst::glib::Type::I32 => set_encoder_property(element, "bitrate", AAC_BITRATE_BPS as i32),
        other => Err(StartError::EncoderInitFailed(format!(
            "AAC encoder `{}` bitrate property has unsupported type {other}",
            element.name()
        ))),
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

/// Set an AAC encoder string/enum `property` when the element exposes it.
fn set_encoder_property_from_str_if_present(
    element: &gst::Element,
    property: &str,
    value: &str,
) -> Result<(), StartError> {
    if element.find_property(property).is_none() {
        return Ok(());
    }
    set_encoder_property_from_str(element, property, value)
}

/// Set an AAC encoder property, reporting the element and property on failure.
fn set_encoder_property<V: Into<gst::glib::Value>>(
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

/// Set an AAC encoder string/enum property, reporting the element and property
/// on failure.
fn set_encoder_property_from_str(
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

/// Set a pipeline element property, reporting the element and property on
/// failure.
///
/// gstreamer-rs property setters panic instead of returning errors, so the
/// panic is caught and reported as [`StartError::PipelineError`].
fn set_property<V: Into<gst::glib::Value>>(
    element: &gst::Element,
    property: &str,
    value: V,
) -> Result<(), StartError> {
    catch_unwind(AssertUnwindSafe(|| element.set_property(property, value))).map_err(|_| {
        pipeline_error(format!(
            "failed to set `{}` on `{}`",
            property,
            element.name()
        ))
    })
}

/// Set a pipeline element string/enum property, reporting the element and
/// property on failure.
fn set_property_from_str(
    element: &gst::Element,
    property: &str,
    value: &str,
) -> Result<(), StartError> {
    catch_unwind(AssertUnwindSafe(|| {
        element.set_property_from_str(property, value)
    }))
    .map_err(|_| {
        pipeline_error(format!(
            "failed to set `{}` to `{value}` on `{}`",
            property,
            element.name()
        ))
    })
}

fn pipeline_error(detail: impl std::fmt::Display) -> StartError {
    StartError::PipelineError(detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_bitrate_is_192k(element: &gst::Element) {
        let pspec = element
            .find_property("bitrate")
            .expect("AAC encoder has a bitrate property");
        match pspec.value_type() {
            gst::glib::Type::U32 => assert_eq!(element.property::<u32>("bitrate"), 192_000),
            gst::glib::Type::I32 => assert_eq!(element.property::<i32>("bitrate"), 192_000),
            other => panic!("unexpected bitrate property type: {other:?}"),
        }
    }

    #[test]
    fn available_aac_factory_gets_192k() {
        crate::init().unwrap();
        let Some(factory) = aac_factory() else {
            eprintln!("skipping: no AAC encoder is installed");
            return;
        };

        let element = make_element(factory).unwrap();
        configure_aac_encoder(&element, factory).unwrap();
        assert_bitrate_is_192k(&element);
    }

    #[test]
    fn selected_aac_factory_accepts_encoder_caps() {
        crate::init().unwrap();
        let Some(factory) = aac_factory() else {
            eprintln!("skipping: no AAC encoder is installed");
            return;
        };

        let element = make_element(factory).unwrap();
        let sink = element
            .static_pad("sink")
            .expect("AAC encoder has a sink pad");
        let sink_caps = sink.pad_template_caps();
        let expected = encoder_caps();
        assert!(
            sink_caps.can_intersect(&expected),
            "selected AAC factory `{factory}` does not accept the encoder caps: {sink_caps} vs {expected}"
        );
    }

    #[test]
    fn selected_aac_factory_links_a_track() {
        crate::init().unwrap();
        let Some(factory) = aac_factory() else {
            eprintln!("skipping: no AAC encoder is installed");
            return;
        };

        let chain = build_audio_chain(Some(test_source("vrchat", 440.0)), None, TrackLayout::One)
            .unwrap_or_else(|err| panic!("failed to build a track with `{factory}`: {err}"));
        let AudioChain { bin, handles } = chain;

        let pipeline = gst::Pipeline::new();
        let sink = make_element("fakesink").unwrap();
        sink.set_property("sync", false);
        pipeline
            .add_many([bin.upcast_ref(), &sink])
            .expect("failed to assemble the selected-factory pipeline");
        let bin_element: &gst::Element = bin.upcast_ref();
        bin_element
            .link(&sink)
            .unwrap_or_else(|err| panic!("failed to link `{factory}` track: {err}"));

        pipeline
            .set_state(gst::State::Playing)
            .expect("failed to play the selected-factory pipeline");
        std::thread::sleep(std::time::Duration::from_millis(300));

        let bus = pipeline.bus().unwrap();
        let error = bus.timed_pop_filtered(2 * gst::ClockTime::SECOND, &[gst::MessageType::Error]);
        assert!(
            error.is_none(),
            "selected AAC factory `{factory}` failed to negotiate/link: {error:?}"
        );

        pipeline.set_state(gst::State::Null).unwrap();
        drop(handles);
    }

    #[test]
    fn missing_bitrate_property_is_an_error() {
        crate::init().unwrap();
        if gst::ElementFactory::find("fakesink").is_none() {
            eprintln!("skipping: fakesink is not installed");
            return;
        }

        let element = make_element("fakesink").unwrap();
        assert!(set_aac_bitrate(&element).is_err());
    }

    #[test]
    fn mfaacenc_uses_bps_bitrate_and_aac_lc_caps() {
        crate::init().unwrap();
        if gst::ElementFactory::find("mfaacenc").is_none() {
            eprintln!("skipping: mfaacenc is not installed");
            return;
        }

        let element = make_element("mfaacenc").unwrap();
        assert_eq!(
            element.find_property("bitrate").unwrap().value_type(),
            gst::glib::Type::U32
        );
        configure_aac_encoder(&element, "mfaacenc").unwrap();
        assert_eq!(element.property::<u32>("bitrate"), 192_000);

        let caps = element
            .static_pad("src")
            .expect("mfaacenc has a src pad")
            .pad_template_caps()
            .to_string();
        assert!(
            caps.contains("base-profile"),
            "unexpected mfaacenc caps: {caps}"
        );
        assert!(caps.contains("lc"), "mfaacenc is not AAC-LC: {caps}");
    }

    #[test]
    fn voaacenc_uses_integer_bitrate() {
        crate::init().unwrap();
        if gst::ElementFactory::find("voaacenc").is_none() {
            eprintln!("skipping: voaacenc is not installed");
            return;
        }

        let element = make_element("voaacenc").unwrap();
        assert_eq!(
            element.find_property("bitrate").unwrap().value_type(),
            gst::glib::Type::I32
        );
        configure_aac_encoder(&element, "voaacenc").unwrap();
        assert_eq!(element.property::<i32>("bitrate"), 192_000);
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Video branch of the recording pipeline.
//!
//! [`build_video_chain`] takes an already-created source element and wraps it,
//! together with the conversion chain, an H.264 encoder, and `h264parse`, in a
//! [`gst::Bin`] that exposes a ghost `src` pad. The caller links that pad to
//! the muxer.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::{ColorRange, EncoderId};
use vrc_core::encoder::{EncoderSpec, Platform};
use vrc_core::error::StartError;
use vrc_core::plan::RecordingPlan;

use crate::encoder::apply_encoder_properties;

/// Built video branch and the state of its source stream.
pub struct VideoChain {
    /// Bin owning the source, conversion chain, encoder, and parser.
    pub bin: gst::Bin,
    /// Updated by a non-blocking probe on every accepted source buffer.
    pub last_frame: Arc<Mutex<Option<Instant>>>,
    /// Latest resolution seen on the source pad.
    pub resolution: Arc<Mutex<Option<(u32, u32)>>>,
    /// Set when the source resolution changed; every later buffer is dropped
    /// until the pipeline is restarted at the new size.
    pub blocked: Arc<AtomicBool>,
    /// Removes the source-pad probe when this chain is dropped.
    pub probe: VideoProbe,
}

/// Owns one source-pad probe for exactly one video chain.
///
/// The source element is reused across encoder candidates. Dropping a failed
/// chain must remove its probe, otherwise its `blocked` flag could drop every
/// buffer before the next candidate's probe sees it.
pub struct VideoProbe {
    source: gst::Element,
    id: Option<gst::PadProbeId>,
}

impl Drop for VideoProbe {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            if let Some(pad) = self.source.static_pad("src") {
                pad.remove_probe(id);
            }
        }
    }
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
    /// `d3d11convert` producing D3D11 memory from a D3D11 source.
    D3d11,
    /// `d3d11upload ! d3d11convert` for a system-memory source that feeds a
    /// hardware encoder.
    D3d11Upload,
    /// `d3d11download ! videoconvert ! videoscale ! videorate` for the CPU
    /// fallback.
    D3d11Download,
}

/// One element inserted into the conversion chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConversionStep {
    /// Full-range BT.709 source capsfilter. It must stay immediately before
    /// the first element that converts or downloads the D3D11 texture.
    SourceCaps,
    /// GStreamer element factory name.
    Element(&'static str),
}

/// Converter chain for a strategy.
///
/// The source-side full-range capsfilter is part of the table so the D3D11
/// download path cannot accidentally omit it.
fn conversion_steps(conversion: Conversion) -> &'static [ConversionStep] {
    match conversion {
        Conversion::Software => &[
            ConversionStep::Element("videoconvert"),
            ConversionStep::Element("videoscale"),
            ConversionStep::Element("videorate"),
        ],
        Conversion::Va => &[
            ConversionStep::Element("vapostproc"),
            ConversionStep::Element("videorate"),
        ],
        Conversion::Nv => &[
            ConversionStep::Element("videoconvert"),
            ConversionStep::Element("videoscale"),
            ConversionStep::Element("videorate"),
        ],
        Conversion::Vulkan => &[
            ConversionStep::Element("videoconvert"),
            ConversionStep::Element("videoscale"),
            ConversionStep::Element("videorate"),
            ConversionStep::Element("vulkanupload"),
        ],
        Conversion::D3d11 => &[
            ConversionStep::SourceCaps,
            ConversionStep::Element("d3d11convert"),
        ],
        Conversion::D3d11Upload => &[
            ConversionStep::Element("videorate"),
            ConversionStep::Element("d3d11upload"),
            ConversionStep::Element("d3d11convert"),
        ],
        Conversion::D3d11Download => &[
            ConversionStep::SourceCaps,
            ConversionStep::Element("d3d11download"),
            ConversionStep::Element("videoconvert"),
            ConversionStep::Element("videoscale"),
            ConversionStep::Element("videorate"),
        ],
    }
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

    // `spout2src` has no fps parameter on `build_src`; its `framerate`
    // property is the clamped uint source clock. Other sources ignore this.
    if platform == Platform::Windows {
        apply_source_framerate(&src, plan);
    }

    let source_caps = source_pad_caps(&src);
    let source_is_d3d11 = caps_have_d3d11(&source_caps);
    let source_is_dmabuf = platform != Platform::Windows && caps_have_dmabuf(&source_caps);
    let conversion = conversion_for(encoder, platform, source_is_d3d11);
    let last_frame = Arc::new(Mutex::new(None));
    let resolution = Arc::new(Mutex::new(None));
    let blocked = Arc::new(AtomicBool::new(false));
    let probe_source = src.clone();

    let mut elements = Vec::new();
    elements.push(src);
    elements.push(make_element("queue")?);

    // Spout2PW's PipeWire source delivers DMA-BUF frames with DRM modifiers
    // that software converters cannot map and VA postproc may not support.
    // Importing through GL and downloading to system memory gives every
    // encoder candidate a real frame without changing the source negotiation.
    if source_is_dmabuf {
        elements.push(make_element("glupload")?);
        elements.push(make_element("gldownload")?);
    }

    if conversion == Conversion::Vulkan && gst::ElementFactory::find("vulkanupload").is_none() {
        return Err(pipeline_error("vulkanupload is not available"));
    }

    for step in conversion_steps(conversion) {
        elements.push(match step {
            ConversionStep::SourceCaps => source_caps_filter()?,
            ConversionStep::Element(factory) => make_element(factory)?,
        });
    }

    let raw_caps_filter = make_element("capsfilter")?;
    raw_caps_filter.set_property("caps", raw_caps(plan, conversion));
    elements.push(raw_caps_filter);

    let encoder_element = make_element(encoder.factory)?;
    apply_encoder_properties(&encoder_element, encoder, plan)?;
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

    let probe = attach_frame_probe(&probe_source, &last_frame, &resolution, &blocked)?;

    Ok(VideoChain {
        bin,
        last_frame,
        resolution,
        blocked,
        probe,
    })
}

/// Choose the converter chain for `encoder` on `platform`.
///
/// On Windows, a zero-copy encoder consumes D3D11 textures through
/// `d3d11convert`; software or non-zero-copy encoders download them to system
/// memory. A system-memory source (for example a test pattern) is uploaded
/// before the hardware conversion instead.
fn conversion_for(encoder: &EncoderSpec, platform: Platform, source_is_d3d11: bool) -> Conversion {
    if platform == Platform::Windows {
        return if !encoder.hardware || !encoder.zero_copy {
            if source_is_d3d11 {
                Conversion::D3d11Download
            } else {
                Conversion::Software
            }
        } else if source_is_d3d11 {
            Conversion::D3d11
        } else {
            Conversion::D3d11Upload
        };
    }

    match encoder.id {
        EncoderId::Va => Conversion::Va,
        EncoderId::Nv => Conversion::Nv,
        EncoderId::Vulkan => Conversion::Vulkan,
        _ => Conversion::Software,
    }
}

/// Capsfilter that keeps the Spout2 BGRA source in full-range BT.709 before
/// `d3d11convert`.
///
/// Spout2 camera output is full-range RGB. The converter's output capsfilter
/// carries the plan range (limited by default); without this source-side pin,
/// GStreamer can propagate that limited range upstream and the converter would
/// scale full-range pixels as if they were already limited.
fn source_caps_filter() -> Result<gst::Element, StartError> {
    let element = make_element("capsfilter")?;
    element.set_property("caps", source_caps());
    Ok(element)
}

/// Full-range BGRA/RGBA D3D11 caps expected from `spout2src`.
///
/// Format, size, and frame rate stay unconstrained so the source keeps its
/// negotiated values; `range=full` and `colorimetry=bt709` are the color
/// contract for the converter.
fn source_caps() -> gst::Caps {
    let structure = gst::Structure::builder("video/x-raw")
        .field("range", "full")
        .field("colorimetry", "bt709")
        .build();

    gst::Caps::builder_full_with_features(gst::CapsFeatures::new(["memory:D3D11Memory"]))
        .structure(structure)
        .build()
}

/// Set `src.framerate` from the plan when the source exposes an integer
/// `framerate` property.
///
/// `spout2src` declares it as a uint and uses it as the source frame clock;
/// its default is 60. Sources without the property are left untouched.
fn apply_source_framerate(src: &gst::Element, plan: &RecordingPlan) {
    let Some(pspec) = src.find_property("framerate") else {
        return;
    };

    let fps = plan.fps.as_u32();
    let value = match pspec.value_type() {
        gst::glib::Type::U32 => fps.into(),
        gst::glib::Type::I32 => (fps as i32).into(),
        _ => return,
    };
    src.set_property_from_value("framerate", &value);
}

/// Caps currently advertised by a source element's `src` pad.
fn source_pad_caps(src: &gst::Element) -> gst::Caps {
    src.static_pad("src")
        .map(|pad| pad.query_caps(None))
        .unwrap_or_else(gst::Caps::new_any)
}

/// Whether any structure in `caps` is a D3D11-memory feature.
fn caps_have_d3d11(caps: &gst::Caps) -> bool {
    (0..caps.size()).any(|index| {
        caps.features(index)
            .is_some_and(|features| features.contains("memory:D3D11Memory"))
    })
}

/// Whether any structure in `caps` is a DMABuf-memory feature.
fn caps_have_dmabuf(caps: &gst::Caps) -> bool {
    (0..caps.size()).any(|index| {
        caps.features(index)
            .is_some_and(|features| features.contains("memory:DMABuf"))
    })
}

/// Raw-video caps requested before the encoder.
fn raw_caps(plan: &RecordingPlan, conversion: Conversion) -> gst::Caps {
    let (format, features) = match conversion {
        Conversion::Software | Conversion::D3d11Download => {
            ("I420", gst::CapsFeatures::new_empty())
        }
        Conversion::Va => ("NV12", gst::CapsFeatures::new(["memory:VAMemory"])),
        Conversion::Nv => ("NV12", gst::CapsFeatures::new_empty()),
        Conversion::Vulkan => ("NV12", gst::CapsFeatures::new(["memory:VulkanImage"])),
        Conversion::D3d11 | Conversion::D3d11Upload => {
            ("NV12", gst::CapsFeatures::new(["memory:D3D11Memory"]))
        }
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

/// Create an element or report a pipeline error.
fn make_element(factory: &str) -> Result<gst::Element, StartError> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|err| pipeline_error(format!("failed to create `{factory}`: {err}")))
}

/// Attach a non-blocking probe that records when an accepted source buffer
/// arrives and blocks the branch once the source resolution changes.
fn attach_frame_probe(
    src: &gst::Element,
    last_frame: &Arc<Mutex<Option<Instant>>>,
    resolution: &Arc<Mutex<Option<(u32, u32)>>>,
    blocked: &Arc<AtomicBool>,
) -> Result<VideoProbe, StartError> {
    let pad = src
        .static_pad("src")
        .ok_or_else(|| pipeline_error("video source has no static `src` pad"))?;

    let last_frame = Arc::clone(last_frame);
    let resolution = Arc::clone(resolution);
    let blocked = Arc::clone(blocked);
    let id = pad
        .add_probe(gst::PadProbeType::BUFFER, move |pad, _info| {
            if let Some((width, height)) = pad.current_caps().as_ref().and_then(source_resolution) {
                if drop_for_resolution(&resolution, &blocked, width, height) {
                    return gst::PadProbeReturn::Drop;
                }
            }

            store_frame_time(&last_frame);
            gst::PadProbeReturn::Ok
        })
        .ok_or_else(|| pipeline_error("failed to attach a frame probe to the video source"))?;

    Ok(VideoProbe {
        source: src.clone(),
        id: Some(id),
    })
}

/// Width and height carried by `caps`, when it describes fixed raw video.
fn source_resolution(caps: &gst::Caps) -> Option<(u32, u32)> {
    let structure = caps.structure(0)?;
    let width = structure.get::<i32>("width").ok()?;
    let height = structure.get::<i32>("height").ok()?;
    if width <= 0 || height <= 0 {
        return None;
    }
    Some((width as u32, height as u32))
}

/// Track the source resolution and report whether `observed` must be dropped.
///
/// The first resolution seeds the chain. A changed resolution is stored before
/// the buffer is dropped, so a second change while blocked replaces the value
/// with the newest resolution instead of reporting the intermediate one.
fn drop_for_resolution(
    resolution: &Mutex<Option<(u32, u32)>>,
    blocked: &AtomicBool,
    width: u32,
    height: u32,
) -> bool {
    let observed = (width, height);
    let mut current = match resolution.lock() {
        Ok(slot) => slot,
        Err(poisoned) => poisoned.into_inner(),
    };

    match *current {
        None => *current = Some(observed),
        Some(previous) if previous != observed => {
            *current = Some(observed);
            blocked.store(true, Ordering::SeqCst);
            return true;
        }
        Some(_) => {}
    }

    blocked.load(Ordering::SeqCst)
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
    use vrc_core::config::{Config, Fps, ResolutionCap};
    use vrc_core::encoder::ENCODERS;

    fn spec(id: EncoderId) -> &'static EncoderSpec {
        ENCODERS
            .iter()
            .find(|encoder| encoder.id == id)
            .unwrap_or_else(|| panic!("missing encoder {id:?}"))
    }

    fn plan_1080p60() -> RecordingPlan {
        let mut config = Config::default();
        config.output.fps = Fps::Fps60;
        config.output.resolution_cap = ResolutionCap::P1080;
        RecordingPlan::from_config(&config, chrono::Local::now(), Path::new("/tmp"))
            .with_source_size(1920, 1080)
    }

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

    #[test]
    fn dropping_a_chain_removes_its_blocked_source_probe() {
        crate::init().unwrap();
        let plan =
            RecordingPlan::from_config(&Config::default(), chrono::Local::now(), Path::new("/tmp"))
                .with_source_size(1280, 720);
        let encoder = ENCODERS
            .iter()
            .find(|encoder| encoder.id == EncoderId::X264)
            .unwrap();
        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", false)
            .property("num-buffers", 1i32)
            .build()
            .unwrap();

        let chain = build_video_chain(src.clone(), &plan, encoder, Platform::Linux).unwrap();
        chain.blocked.store(true, Ordering::SeqCst);
        drop(chain);

        // Reuse the same source. A stale blocked probe would drop its only
        // buffer and the pipeline would never reach EOS.
        let sink = gst::ElementFactory::make("fakesink").build().unwrap();
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([&src, &sink]).unwrap();
        gst::Element::link_many([&src, &sink]).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let bus = pipeline.bus().unwrap();
        let message = bus
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(5),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .expect("reused source should deliver its buffer");
        assert_eq!(
            message.type_(),
            gst::MessageType::Eos,
            "the dropped chain must remove its blocked probe"
        );
        pipeline.set_state(gst::State::Null).unwrap();
    }

    #[test]
    fn windows_hardware_encoders_convert_in_d3d11() {
        for id in [
            EncoderId::NvD3d11,
            EncoderId::Amf,
            EncoderId::Qsv,
            EncoderId::Mf,
        ] {
            assert_eq!(
                conversion_for(spec(id), Platform::Windows, true),
                Conversion::D3d11,
                "{id:?}"
            );
            assert_eq!(
                conversion_for(spec(id), Platform::Windows, false),
                Conversion::D3d11Upload,
                "{id:?}"
            );
        }
    }

    #[test]
    fn windows_x264_downloads_d3d11_textures() {
        assert_eq!(
            conversion_for(spec(EncoderId::X264), Platform::Windows, true),
            Conversion::D3d11Download
        );
        assert_eq!(
            conversion_for(spec(EncoderId::X264), Platform::Windows, false),
            Conversion::Software
        );
    }

    #[test]
    fn windows_non_zero_copy_encoders_download_d3d11_textures() {
        // NVENC is hardware but cannot consume D3D11 memory, so it must take
        // the system-memory path rather than being treated as x264 by name.
        assert_eq!(
            conversion_for(spec(EncoderId::Nv), Platform::Windows, true),
            Conversion::D3d11Download
        );
        assert_eq!(
            conversion_for(spec(EncoderId::Nv), Platform::Windows, false),
            Conversion::Software
        );
    }

    #[test]
    fn linux_conversion_ignores_the_source_memory() {
        assert_eq!(
            conversion_for(spec(EncoderId::X264), Platform::Linux, true),
            Conversion::Software
        );
        assert_eq!(
            conversion_for(spec(EncoderId::Va), Platform::Linux, true),
            Conversion::Va
        );
        assert_eq!(
            conversion_for(spec(EncoderId::Nv), Platform::Linux, false),
            Conversion::Nv
        );
        assert_eq!(
            conversion_for(spec(EncoderId::Vulkan), Platform::Linux, false),
            Conversion::Vulkan
        );
    }

    #[test]
    fn d3d11_caps_are_nv12_bt709_in_d3d11_memory() {
        crate::init().unwrap();
        let plan = plan_1080p60();
        assert_eq!(
            (plan.output_width, plan.output_height, plan.fps),
            (1920, 1080, Fps::Fps60)
        );

        for conversion in [Conversion::D3d11, Conversion::D3d11Upload] {
            let caps = raw_caps(&plan, conversion);
            let structure = caps.structure(0).unwrap();
            assert_eq!(structure.get::<String>("format").unwrap(), "NV12");
            assert_eq!(structure.get::<i32>("width").unwrap(), 1920);
            assert_eq!(structure.get::<i32>("height").unwrap(), 1080);
            assert_eq!(
                structure.get::<gst::Fraction>("framerate").unwrap(),
                gst::Fraction::new(60, 1)
            );
            assert_eq!(structure.get::<String>("colorimetry").unwrap(), "bt709");
            assert_eq!(structure.get::<String>("range").unwrap(), "limited");
            assert!(caps.features(0).unwrap().contains("memory:D3D11Memory"));
        }
    }

    #[test]
    fn spout_source_caps_pin_full_range_bt709() {
        crate::init().unwrap();
        let caps = source_caps();
        let structure = caps.structure(0).unwrap();

        assert_eq!(structure.get::<String>("range").unwrap(), "full");
        assert_eq!(structure.get::<String>("colorimetry").unwrap(), "bt709");
        assert!(caps.features(0).unwrap().contains("memory:D3D11Memory"));
        // The source keeps its negotiated format, size, and frame rate.
        assert!(structure.get::<String>("format").is_err());
        assert!(!structure.has_field("width"));
        assert!(!structure.has_field("height"));
        assert!(!structure.has_field("framerate"));
    }

    #[test]
    fn d3d11_output_range_follows_the_plan() {
        crate::init().unwrap();
        let mut config = Config::default();
        config.output.fps = Fps::Fps60;
        config.output.resolution_cap = ResolutionCap::P1080;
        config.output.color_range = ColorRange::Full;
        let plan = RecordingPlan::from_config(&config, chrono::Local::now(), Path::new("/tmp"))
            .with_source_size(1920, 1080);

        let caps = raw_caps(&plan, Conversion::D3d11);
        let structure = caps.structure(0).unwrap();
        assert_eq!(structure.get::<String>("range").unwrap(), "full");
    }

    #[test]
    fn cpu_fallback_caps_stay_i420() {
        crate::init().unwrap();
        let caps = raw_caps(&plan_1080p60(), Conversion::D3d11Download);
        let structure = caps.structure(0).unwrap();

        assert_eq!(structure.get::<String>("format").unwrap(), "I420");
        assert!(caps.features(0).is_none_or(|features| features.is_empty()));
    }

    #[test]
    fn windows_download_path_pins_full_range_before_d3d11download() {
        use ConversionStep::{Element, SourceCaps};

        assert_eq!(
            conversion_steps(Conversion::D3d11Download),
            &[
                SourceCaps,
                Element("d3d11download"),
                Element("videoconvert"),
                Element("videoscale"),
                Element("videorate"),
            ]
        );
    }

    #[test]
    fn windows_d3d11_convert_path_still_pins_full_range() {
        use ConversionStep::{Element, SourceCaps};

        assert_eq!(
            conversion_steps(Conversion::D3d11),
            &[SourceCaps, Element("d3d11convert")]
        );
    }

    #[test]
    fn software_and_linux_paths_do_not_add_a_source_capsfilter() {
        for conversion in [
            Conversion::Software,
            Conversion::Va,
            Conversion::Nv,
            Conversion::Vulkan,
            Conversion::D3d11Upload,
        ] {
            assert!(
                !conversion_steps(conversion).contains(&ConversionStep::SourceCaps),
                "{conversion:?} must not add the Windows D3D11 source caps"
            );
        }
    }

    #[test]
    fn d3d11_memory_caps_are_detected() {
        crate::init().unwrap();
        let d3d11 =
            gst::Caps::builder_full_with_features(gst::CapsFeatures::new(["memory:D3D11Memory"]))
                .structure(
                    gst::Structure::builder("video/x-raw")
                        .field("format", "NV12")
                        .build(),
                )
                .build();
        assert!(caps_have_d3d11(&d3d11));

        let system = gst::Caps::builder("video/x-raw")
            .field("format", "NV12")
            .build();
        assert!(!caps_have_d3d11(&system));
    }
    #[test]
    fn dmabuf_memory_caps_are_detected() {
        crate::init().unwrap();
        let dmabuf = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .build();
        assert!(caps_have_dmabuf(&dmabuf));

        let system = gst::Caps::builder("video/x-raw")
            .field("format", "NV12")
            .build();
        assert!(!caps_have_dmabuf(&system));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_dmabuf_source_imports_through_gl_before_conversion() {
        crate::init().unwrap();
        if gst::ElementFactory::find("glupload").is_none()
            || gst::ElementFactory::find("gldownload").is_none()
        {
            eprintln!("skipping: GL upload/download plugins are not installed");
            return;
        }
        let plan = plan_1080p60();
        let encoder = spec(EncoderId::X264);
        let caps = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .field("drm-format", "AR24:0x020000044051ba01")
            .build();

        let inner = make_element("appsrc").unwrap();
        let filter = make_element("capsfilter").unwrap();
        filter.set_property("caps", &caps);
        let source_bin = gst::Bin::new();
        source_bin.add_many([&inner, &filter]).unwrap();
        gst::Element::link_many([&inner, &filter]).unwrap();
        let target = filter.static_pad("src").unwrap();
        let ghost = gst::GhostPad::with_target(&target).unwrap();
        source_bin.add_pad(&ghost).unwrap();

        let chain =
            build_video_chain(source_bin.upcast(), &plan, encoder, Platform::Linux).unwrap();
        let children = chain.bin.children();
        let has_factory = |name: &str| {
            children.iter().any(|element| {
                element
                    .factory()
                    .is_some_and(|factory| factory.name().as_str() == name)
            })
        };
        assert!(has_factory("glupload"));
        assert!(has_factory("gldownload"));
    }
}

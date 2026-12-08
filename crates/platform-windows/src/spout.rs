// SPDX-License-Identifier: GPL-3.0-or-later

//! Spout2 sender validation and the Windows video input.
//!
//! SpoutDX is only reachable through the `spout2src` GStreamer element, so
//! probing reuses that element instead of duplicating the Spout2 handshake.
//! A short-lived probe pipeline brings a `spout2src` to `PAUSED`, which makes
//! it resolve the sender, publish the adapter LUID, and negotiate its
//! `memory:D3D11Memory` caps. The recording pipeline later builds a fresh
//! `spout2src` element through [`WindowsVideoInput::build_src`].
//!
//! Frame timing uses the element's `last-frame-time` property. It is a
//! liveness heartbeat rather than a new-content signal: depending on the Spout
//! frame-counting setting it advances on distinct sender frames or on every
//! successful receive tick, and it stops advancing when the sender disappears.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_video as gst_video;
use vrc_core::error::StartError;
use vrc_platform::{VideoInput, VideoInputInfo};

/// Sender name used by VRChat's Spout2 camera output.
pub const VRC_SENDER_NAME: &str = "VRCSender1";

/// Bounded time allowed for `spout2src` to resolve the sender and negotiate.
const PROBE_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(5);

/// Smallest width or height accepted from the camera sender.
const MIN_FRAME_DIMENSION: u32 = 720;

/// Largest width accepted by `spout2src` (4K).
const MAX_FRAME_WIDTH: u32 = 3840;

/// Largest height accepted by `spout2src` (2160p).
const MAX_FRAME_HEIGHT: u32 = 2160;

/// Pixel format reported by a Spout2 sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpoutFormat {
    /// 8-bit BGRA (`DXGI_FORMAT_B8G8R8A8_UNORM`).
    Bgra,
    /// 8-bit RGBA (`DXGI_FORMAT_R8G8B8A8_UNORM`).
    Rgba,
    /// 10-bit RGB with alpha (`DXGI_FORMAT_R10G10B10A2_UNORM`).
    Rgb10A2,
    /// Any other sender format, kept for diagnostics.
    Other(String),
}

impl SpoutFormat {
    /// GStreamer raw-video format name reported in [`VideoInputInfo`].
    fn gst_name(&self) -> &str {
        match self {
            Self::Bgra => "BGRA",
            Self::Rgba => "RGBA",
            Self::Rgb10A2 => "RGB10A2_LE",
            Self::Other(name) => name,
        }
    }
}

/// Dimensions, pixel format, and adapter of a Spout2 sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpoutSenderInfo {
    /// Sender name passed to `spout2src`.
    pub name: String,
    /// Sender texture width in pixels.
    pub width: u32,
    /// Sender texture height in pixels.
    pub height: u32,
    /// Pixel format of the sender texture.
    pub format: SpoutFormat,
    /// LUID reported by `spout2src`.
    ///
    /// W4 may fall back to GStreamer's default adapter when the sender's
    /// adapter is unknown and then publish the fallback device's LUID. A
    /// nonzero value therefore does not prove the sender and encoder share an
    /// adapter; W6/W11 and real acceptance still need to verify that.
    pub adapter_luid: i64,
}

/// Spout2-backed video input for VRChat's camera output.
pub struct WindowsVideoInput {
    sender_name: String,
    /// Element built by [`VideoInput::build_src`], used for frame timing.
    element: Mutex<Option<gst::Element>>,
    /// `Instant` and GLib monotonic-clock reading taken at the same time.
    monotonic_anchor: (Instant, i64),
}

impl WindowsVideoInput {
    /// Create an input for VRChat's `VRCSender1` Spout2 output.
    pub fn new() -> Self {
        Self {
            sender_name: VRC_SENDER_NAME.to_owned(),
            element: Mutex::new(None),
            monotonic_anchor: monotonic_anchor(),
        }
    }
}

impl Default for WindowsVideoInput {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoInput for WindowsVideoInput {
    fn probe(&self) -> Result<VideoInputInfo, StartError> {
        let sender = probe_spout_sender(&self.sender_name)?;
        validate_sender(&sender)?;

        Ok(VideoInputInfo {
            width: sender.width,
            height: sender.height,
            format: sender.format.gst_name().to_owned(),
            node_id: None,
            zero_copy: true,
        })
    }

    fn build_src(&self, _info: &VideoInputInfo) -> Result<gst::Element, StartError> {
        ensure_gst()?;

        // The engine sets the framerate from the recording plan before
        // linking; `build_src` deliberately leaves the element default.
        let src = gst::ElementFactory::make("spout2src")
            .property("sender-name", self.sender_name.as_str())
            .build()
            .map_err(|err| {
                unavailable_detail(
                    &self.sender_name,
                    format!("failed to create spout2src: {err}"),
                )
            })?;

        *self
            .element
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(src.clone());

        Ok(src)
    }

    fn last_new_frame(&self) -> Option<Instant> {
        let element = {
            let guard = self
                .element
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clone()
        }?;

        // `last-frame-time` is a liveness heartbeat, not proof of new sender
        // content: with Spout frame counting it advances on distinct sender
        // frames, otherwise on every successful receive tick. It stops
        // advancing when the sender disappears. A frozen uncounted sender is
        // indistinguishable from an idle one.
        let last_frame_time = element.property::<u64>("last-frame-time");
        if last_frame_time == 0 {
            return None;
        }

        monotonic_to_instant(self.monotonic_anchor, last_frame_time)
    }
}

/// Resolve a Spout2 sender through a short-lived `spout2src` probe pipeline.
///
/// The probe runs the same element that the recording pipeline uses, so the
/// reported format, size, and adapter come from the real SpoutDX handshake.
///
/// The returned sender is **not validated**. Call [`validate_sender`] before
/// starting a recording; [`WindowsVideoInput::probe`] does this for the normal
/// start path, and the W11 `--check` diagnostic should reuse the same policy.
pub fn probe_spout_sender(name: &str) -> Result<SpoutSenderInfo, StartError> {
    ensure_gst()?;

    let src = gst::ElementFactory::make("spout2src")
        .property("sender-name", name)
        .build()
        .map_err(|err| unavailable_detail(name, format!("spout2src is unavailable: {err}")))?;
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
        .map_err(|err| unavailable_detail(name, format!("fakesink is unavailable: {err}")))?;

    let pipeline = gst::Pipeline::new();
    pipeline.add_many([&src, &sink]).map_err(|err| {
        unavailable_detail(
            name,
            format!("failed to assemble the probe pipeline: {err}"),
        )
    })?;
    gst::Element::link_many([&src, &sink]).map_err(|err| {
        unavailable_detail(name, format!("failed to link the probe pipeline: {err}"))
    })?;

    let result = run_probe(&pipeline, &src, name);
    let _ = pipeline.set_state(gst::State::Null);
    result
}

/// Start the probe pipeline and read the sender once it reaches `PAUSED`.
fn run_probe(
    pipeline: &gst::Pipeline,
    src: &gst::Element,
    name: &str,
) -> Result<SpoutSenderInfo, StartError> {
    // Ignore the immediate return value: a live source returns NO_PREROLL.
    let _ = pipeline.set_state(gst::State::Paused);
    let bus = pipeline
        .bus()
        .ok_or_else(|| unavailable_detail(name, "probe pipeline has no bus"))?;

    // A live source never posts ASYNC_DONE, so wait on the element state
    // instead. A failed state change leaves the element error on the bus.
    let (state, _, _) = pipeline.state(Some(PROBE_TIMEOUT));
    match state {
        Ok(gst::StateChangeSuccess::Success | gst::StateChangeSuccess::NoPreroll) => {
            if let Some(message) = bus.pop_filtered(&[gst::MessageType::Error]) {
                Err(message_error(name, &message))
            } else {
                read_sender_info(name, src)
            }
        }
        Ok(gst::StateChangeSuccess::Async) => Err(StartError::Timeout("Spout sender probe")),
        Err(_) => {
            if let Some(message) = bus.pop_filtered(&[gst::MessageType::Error]) {
                Err(message_error(name, &message))
            } else {
                Err(unavailable_detail(name, "spout2src failed to start"))
            }
        }
    }
}

/// Convert an error bus message into a start error.
fn message_error(name: &str, message: &gst::Message) -> StartError {
    match message.view() {
        gst::MessageView::Error(error) => map_probe_error(name, &error.error()),
        _ => unavailable_detail(name, "unexpected probe message"),
    }
}

/// Read the negotiated caps and adapter LUID from a started `spout2src`.
fn read_sender_info(name: &str, src: &gst::Element) -> Result<SpoutSenderInfo, StartError> {
    let pad = src
        .static_pad("src")
        .ok_or_else(|| unavailable_detail(name, "spout2src has no src pad"))?;
    let caps = pad
        .current_caps()
        .or_else(|| {
            let caps = pad.query_caps(None);
            (!caps.is_any() && !caps.is_empty()).then_some(caps)
        })
        .ok_or_else(|| unavailable_detail(name, "spout2src did not negotiate caps"))?;

    if !caps_are_d3d11(&caps) {
        return Err(unavailable_detail(
            name,
            "spout2src did not negotiate D3D11 memory",
        ));
    }

    let video_info = gst_video::VideoInfo::from_caps(&caps)
        .map_err(|err| unavailable_detail(name, format!("unsupported video caps: {err}")))?;

    Ok(SpoutSenderInfo {
        name: name.to_owned(),
        width: video_info.width(),
        height: video_info.height(),
        format: spout_format(video_info.format()),
        adapter_luid: src.property::<i64>("adapter-luid"),
    })
}

/// Validate a probed sender against the shared recording-preflight policy.
///
/// This is the policy used by [`WindowsVideoInput::probe`] and the one the
/// W11 `--check` diagnostic should use. [`probe_spout_sender`] itself returns
/// raw, unvalidated sender information.
///
/// The adapter check only rejects LUID 0. W4 can fall back to GStreamer's
/// default adapter and publish that fallback LUID, so a nonzero LUID does not
/// prove the sender and encoder share an adapter. W6/W11 and real acceptance
/// still have to verify adapter matching; this function cannot.
pub fn validate_sender(info: &SpoutSenderInfo) -> Result<(), StartError> {
    if info.adapter_luid == 0 {
        return Err(StartError::VideoUnavailable("adapter".to_owned()));
    }

    // The supported resolution range is 720p..2160p. `spout2src` caps allow a
    // 4K width (3840) but limit the height to 2160, so portrait and ultrawide
    // senders inside those caps are accepted too.
    if !(MIN_FRAME_DIMENSION..=MAX_FRAME_WIDTH).contains(&info.width)
        || !(MIN_FRAME_DIMENSION..=MAX_FRAME_HEIGHT).contains(&info.height)
    {
        return Err(StartError::VideoResolutionUnsupported {
            width: info.width,
            height: info.height,
        });
    }

    match &info.format {
        SpoutFormat::Bgra | SpoutFormat::Rgba => Ok(()),
        // `spout2src` only negotiates BGRA/RGBA. A 10-bit sender is HDR;
        // every other format, including a BGRx caps value from an older
        // plugin, is unsupported rather than silently treated as SDR.
        SpoutFormat::Rgb10A2 => Err(StartError::VideoHdrUnsupported),
        SpoutFormat::Other(format) => Err(unavailable_detail(
            &info.name,
            format!("unsupported sender format {format}"),
        )),
    }
}

/// Whether the negotiated caps keep frames in Direct3D 11 memory.
fn caps_are_d3d11(caps: &gst::Caps) -> bool {
    (0..caps.size()).any(|index| {
        caps.features(index)
            .is_some_and(|features| features.contains("memory:D3D11Memory"))
    })
}

/// Map a negotiated GStreamer video format to a Spout format.
fn spout_format(format: gst_video::VideoFormat) -> SpoutFormat {
    match format {
        gst_video::VideoFormat::Bgra => SpoutFormat::Bgra,
        gst_video::VideoFormat::Rgba => SpoutFormat::Rgba,
        gst_video::VideoFormat::Rgb10a2Le => SpoutFormat::Rgb10A2,
        // This includes BGRx: `spout2src` no longer advertises it because a
        // real DXGI 88 sender cannot be copied into GStreamer's BGRx texture.
        other => SpoutFormat::Other(other.to_string()),
    }
}

/// Map a `spout2src` start error to the matching start error.
fn map_probe_error(name: &str, error: &gst::glib::Error) -> StartError {
    let message = error.message();

    if message.contains("was not found") {
        return StartError::VideoUnavailable(name.to_owned());
    }

    if message.contains("unsupported Direct3D format") {
        let format = message
            .split_whitespace()
            .last()
            .and_then(|value| value.parse::<u32>().ok());
        if format.is_some_and(is_hdr_dxgi_format) {
            return StartError::VideoHdrUnsupported;
        }
        if let Some(format) = format {
            if format == 88 {
                return unavailable_detail(
                    name,
                    "unsupported sender format BGRx (DXGI 88); use BGRA or RGBA",
                );
            }
            return unavailable_detail(name, format!("unsupported sender format (DXGI {format})"));
        }
    }

    if let Some(size) = message.split("unsupported size ").nth(1) {
        if let Some((width, height)) = size.split_once('x') {
            if let (Ok(width), Ok(height)) =
                (width.trim().parse::<u32>(), height.trim().parse::<u32>())
            {
                return StartError::VideoResolutionUnsupported { width, height };
            }
        }
    }

    unavailable_detail(name, message)
}

/// Whether a Direct3D format carries more than 8 bits per channel.
fn is_hdr_dxgi_format(format: u32) -> bool {
    matches!(
        format,
        // 128-bit, 96-bit, 64-bit float/uint/sint formats.
        2..=4 | 6..=8 | 10..=13 | 15..=18
        // 10-bit and 11-bit HDR formats. 23 is the typeless 10-bit format;
        // 90 is B8G8R8A8_TYPELESS (8-bit) and must not be classified as HDR.
            | 23..=26 | 89
        // 16-bit float/unorm/uint/snorm formats.
            | 34..=38 | 54..=58
    )
}

/// Sample the GLib monotonic clock and `Instant::now()` together.
fn monotonic_anchor() -> (Instant, i64) {
    // `spout2src` stamps frames with g_get_monotonic_time(), so the conversion
    // needs an Instant captured next to the same clock reading.
    let anchor = Instant::now();
    // SAFETY: g_get_monotonic_time has no preconditions.
    let micros = unsafe { gst::glib::ffi::g_get_monotonic_time() };
    (anchor, micros)
}

/// Convert a GLib monotonic timestamp in microseconds to an `Instant`.
fn monotonic_to_instant(anchor: (Instant, i64), timestamp_us: u64) -> Option<Instant> {
    let timestamp_us = i64::try_from(timestamp_us).ok()?;
    let delta_us = timestamp_us.checked_sub(anchor.1)?;

    if delta_us >= 0 {
        anchor
            .0
            .checked_add(Duration::from_micros(u64::try_from(delta_us).ok()?))
    } else {
        anchor
            .0
            .checked_sub(Duration::from_micros(delta_us.unsigned_abs()))
    }
}

fn ensure_gst() -> Result<(), StartError> {
    gst::init().map_err(|err| StartError::GstInitFailed(err.to_string()))
}

fn unavailable_detail(name: &str, detail: impl std::fmt::Display) -> StartError {
    StartError::VideoUnavailable(format!("{name}: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sender_info(
        width: u32,
        height: u32,
        format: SpoutFormat,
        adapter_luid: i64,
    ) -> SpoutSenderInfo {
        SpoutSenderInfo {
            name: VRC_SENDER_NAME.to_owned(),
            width,
            height,
            format,
            adapter_luid,
        }
    }

    fn probe_error(message: &str) -> gst::glib::Error {
        gst::glib::Error::new(gst::StreamError::Format, message)
    }

    #[test]
    fn hdr_10bit_format_is_rejected() {
        let info = sender_info(1920, 1080, SpoutFormat::Rgb10A2, 1);

        assert!(matches!(
            validate_sender(&info),
            Err(StartError::VideoHdrUnsupported)
        ));
    }

    #[test]
    fn bgrx_format_is_rejected_as_unsupported() {
        let info = sender_info(1920, 1080, SpoutFormat::Other("BGRx".to_owned()), 1);

        assert_eq!(
            validate_sender(&info),
            Err(StartError::VideoUnavailable(format!(
                "{VRC_SENDER_NAME}: unsupported sender format BGRx"
            )))
        );
    }

    #[test]
    fn resolution_outside_720_to_2160_is_rejected() {
        let info = sender_info(640, 360, SpoutFormat::Bgra, 1);

        assert!(matches!(
            validate_sender(&info),
            Err(StartError::VideoResolutionUnsupported {
                width: 640,
                height: 360
            })
        ));
    }

    #[test]
    fn oversized_frames_are_rejected() {
        for (width, height) in [(4096, 2160), (1920, 2161), (3841, 1080)] {
            let info = sender_info(width, height, SpoutFormat::Bgra, 1);

            assert!(
                matches!(
                    validate_sender(&info),
                    Err(StartError::VideoResolutionUnsupported { .. })
                ),
                "{width}x{height} should be rejected"
            );
        }
    }

    #[test]
    fn supported_resolutions_pass() {
        for (width, height) in [
            (720, 720),
            (1280, 720),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
        ] {
            let info = sender_info(width, height, SpoutFormat::Bgra, 1);

            assert!(
                validate_sender(&info).is_ok(),
                "{width}x{height} should be accepted"
            );
        }
    }

    #[test]
    fn valid_sender_passes() {
        let info = sender_info(1920, 1080, SpoutFormat::Bgra, 1);

        assert!(validate_sender(&info).is_ok());
    }

    #[test]
    fn missing_adapter_luid_is_rejected() {
        let info = sender_info(1920, 1080, SpoutFormat::Bgra, 0);

        assert_eq!(
            validate_sender(&info),
            Err(StartError::VideoUnavailable("adapter".to_owned()))
        );
    }

    #[test]
    fn missing_sender_error_is_unavailable() {
        let error = probe_error("Spout sender 'VRCSender1' was not found");

        assert_eq!(
            map_probe_error(VRC_SENDER_NAME, &error),
            StartError::VideoUnavailable(VRC_SENDER_NAME.to_owned())
        );
    }

    #[test]
    fn hdr_format_error_is_hdr_unsupported() {
        let error = probe_error("Spout sender 'VRCSender1' uses unsupported Direct3D format 24");

        assert_eq!(
            map_probe_error(VRC_SENDER_NAME, &error),
            StartError::VideoHdrUnsupported
        );
    }

    #[test]
    fn float_format_error_is_hdr_unsupported() {
        let error = probe_error("Spout sender 'VRCSender1' uses unsupported Direct3D format 10");

        assert_eq!(
            map_probe_error(VRC_SENDER_NAME, &error),
            StartError::VideoHdrUnsupported
        );
    }

    #[test]
    fn typeless_10bit_format_error_is_hdr_unsupported() {
        let error = probe_error("Spout sender 'VRCSender1' uses unsupported Direct3D format 23");

        assert_eq!(
            map_probe_error(VRC_SENDER_NAME, &error),
            StartError::VideoHdrUnsupported
        );
    }

    #[test]
    fn typeless_8bit_format_error_is_unsupported() {
        let error = probe_error("Spout sender 'VRCSender1' uses unsupported Direct3D format 90");

        assert_eq!(
            map_probe_error(VRC_SENDER_NAME, &error),
            StartError::VideoUnavailable(format!(
                "{VRC_SENDER_NAME}: unsupported sender format (DXGI 90)"
            ))
        );
    }

    #[test]
    fn bgrx_format_error_is_unsupported() {
        let error = probe_error("Spout sender 'VRCSender1' uses unsupported Direct3D format 88");

        assert_eq!(
            map_probe_error(VRC_SENDER_NAME, &error),
            StartError::VideoUnavailable(format!(
                "{VRC_SENDER_NAME}: unsupported sender format BGRx (DXGI 88); use BGRA or RGBA"
            ))
        );
    }

    #[test]
    fn unsupported_size_error_reports_the_dimensions() {
        let error = probe_error("Spout sender 'VRCSender1' has unsupported size 640x360");

        assert_eq!(
            map_probe_error(VRC_SENDER_NAME, &error),
            StartError::VideoResolutionUnsupported {
                width: 640,
                height: 360
            }
        );
    }

    #[test]
    fn spout_format_maps_supported_and_unsupported_formats() {
        gst::init().unwrap();

        assert_eq!(
            spout_format(gst_video::VideoFormat::Bgra),
            SpoutFormat::Bgra
        );
        assert_eq!(
            spout_format(gst_video::VideoFormat::Rgba),
            SpoutFormat::Rgba
        );
        assert_eq!(
            spout_format(gst_video::VideoFormat::Rgb10a2Le),
            SpoutFormat::Rgb10A2
        );
        assert_eq!(
            spout_format(gst_video::VideoFormat::Bgrx),
            SpoutFormat::Other("BGRx".to_owned())
        );
        assert_eq!(
            spout_format(gst_video::VideoFormat::I420),
            SpoutFormat::Other("I420".to_owned())
        );
    }

    #[test]
    fn caps_require_d3d11_memory() {
        gst::init().unwrap();

        let d3d11 = gst::Caps::builder("video/x-raw")
            .features(["memory:D3D11Memory"])
            .field("format", "BGRA")
            .field("width", 1920i32)
            .field("height", 1080i32)
            .build();
        let system_memory = gst::Caps::builder("video/x-raw")
            .field("format", "BGRA")
            .field("width", 1920i32)
            .field("height", 1080i32)
            .build();

        assert!(caps_are_d3d11(&d3d11));
        assert!(!caps_are_d3d11(&system_memory));
    }

    #[test]
    fn build_src_sets_sender_name_without_framerate() {
        gst::init().unwrap();
        if gst::ElementFactory::find("spout2src").is_none() {
            eprintln!("skipping: the spout2src plugin is not installed");
            return;
        }

        let input = WindowsVideoInput::new();
        let info = VideoInputInfo {
            width: 1920,
            height: 1080,
            format: "BGRA".to_owned(),
            node_id: None,
            zero_copy: true,
        };

        let src = input.build_src(&info).unwrap();

        assert_eq!(src.factory().unwrap().name().as_str(), "spout2src");
        assert_eq!(src.property::<String>("sender-name"), VRC_SENDER_NAME);
        assert_eq!(src.property::<u32>("framerate"), 60);
        assert_eq!(input.last_new_frame(), None);
    }

    #[test]
    fn last_new_frame_is_none_before_build() {
        let input = WindowsVideoInput::new();

        assert_eq!(input.last_new_frame(), None);
    }

    #[test]
    fn monotonic_timestamp_maps_to_instant() {
        let anchor = Instant::now();
        let anchor_us = 1_000_000;

        assert_eq!(
            monotonic_to_instant((anchor, anchor_us), 1_500_000),
            Some(anchor + Duration::from_millis(500))
        );
        assert_eq!(
            monotonic_to_instant((anchor, anchor_us), 900_000),
            Some(anchor - Duration::from_millis(100))
        );
    }
}

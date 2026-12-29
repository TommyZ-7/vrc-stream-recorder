// SPDX-License-Identifier: GPL-3.0-or-later

//! PipeWire video discovery for the Spout2PW camera source.
//!
//! VRChat's camera reaches Linux through Spout2PW, which publishes a PipeWire
//! video node named `VRCSender1`. Discovery reads `pw-dump`, selects that
//! node, and probes its negotiated caps so the recording pipeline can be
//! planned before playback starts.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer::ClockTime;
use gstreamer_video as gst_video;
use vrc_core::error::StartError;
use vrc_platform::{CommandRunner, PlatformError, VideoInput, VideoInputInfo, VideoNode};

/// PipeWire node name used by Spout2PW for the VRChat camera.
const VRC_SENDER: &str = "VRCSender1";

/// Lower-case match strings used when selecting the camera node.
const VRC_SENDER_MATCH: &str = "vrcsender1";
const SPOUT2PW_MATCH: &str = "spout2pw";

/// DRM sentinel meaning the source did not advertise a fixed modifier.
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Maximum time `probe` waits for the source to negotiate caps.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval while waiting for live-source caps negotiation.
const PROBE_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Maximum time a discovery helper such as `pw-dump` may run.
///
/// `pw-dump` talks to the PipeWire daemon and can block indefinitely when the
/// socket exists but the daemon is wedged. Start, Stop, and Quit must never
/// hang on discovery, so the child is killed after this bound.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval for waiting on a child process.
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Runs helper programs through [`std::process::Command`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<String, PlatformError> {
        run_command(program, args, COMMAND_TIMEOUT)
    }
}

/// Run `program` with a hard timeout and captured output.
///
/// Stdout and stderr are drained on helper threads so a large `pw-dump` reply
/// cannot fill a pipe and deadlock the child. On timeout the child is killed;
/// the reader threads then observe EOF and finish on their own.
fn run_command(program: &str, args: &[&str], timeout: Duration) -> Result<String, PlatformError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| PlatformError::Command {
            command: program.to_owned(),
            source,
        })?;

    let stdout = child.stdout.take().ok_or_else(|| {
        PlatformError::Io(std::io::Error::other(format!(
            "{program}: stdout pipe was not created"
        )))
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        PlatformError::Io(std::io::Error::other(format!(
            "{program}: stderr pipe was not created"
        )))
    })?;
    let stdout_reader = thread::spawn(move || read_all(stdout));
    let stderr_reader = thread::spawn(move || read_all(stderr));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(remaining.min(CHILD_POLL_INTERVAL));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PlatformError::Command {
                    command: program.to_owned(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("timed out after {timeout:?}"),
                    ),
                });
            }
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PlatformError::Io(source));
            }
        }
    };

    let stdout = join_reader(stdout_reader, program)?;
    let stderr = join_reader(stderr_reader, program)?;

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let detail = stderr.trim();
        let message = if detail.is_empty() {
            format!("exited with {status}")
        } else {
            format!("exited with {status}: {detail}")
        };
        return Err(PlatformError::Command {
            command: program.to_owned(),
            source: std::io::Error::other(message),
        });
    }

    String::from_utf8(stdout)
        .map_err(|err| PlatformError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err)))
}

/// Read a child pipe to EOF.
fn read_all(mut pipe: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Join a reader thread and surface its I/O error.
fn join_reader(
    reader: thread::JoinHandle<std::io::Result<Vec<u8>>>,
    program: &str,
) -> Result<Vec<u8>, PlatformError> {
    let result = reader.join().map_err(|_| {
        PlatformError::Io(std::io::Error::other(format!(
            "{program}: output reader thread panicked"
        )))
    })?;
    result.map_err(PlatformError::from)
}

/// Raw video format advertised by a PipeWire node's `EnumFormat`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NodeFormat {
    format: String,
    /// Advertised DRM modifiers, or `None` when the entry has no modifier
    /// field (system-memory format).
    modifiers: Option<Vec<u64>>,
    /// Preferred concrete frame rate selected from the node's range.
    framerate: Option<gst::Fraction>,
}

/// Discovered node plus the format metadata needed to negotiate with it.
#[derive(Debug, Clone)]
struct DiscoveredVideoNode {
    node: VideoNode,
    formats: Vec<NodeFormat>,
}

/// Relaxed caps used to negotiate with a probed node and later rebuild the
/// recording source without pinning its resolution or frame rate.
#[derive(Debug)]
struct ProbedSourceCaps {
    node_id: u32,
    caps: gst::Caps,
}

/// PipeWire-backed video input for the Spout2PW camera.
pub struct PipeWireVideoInput<R: CommandRunner> {
    runner: R,
    last_frame: Arc<Mutex<Option<Instant>>>,
    probed_caps: Arc<Mutex<Option<ProbedSourceCaps>>>,
}

impl<R: CommandRunner> PipeWireVideoInput<R> {
    /// Create an input that discovers nodes through `runner`.
    pub fn new(runner: R) -> Self {
        Self {
            runner,
            last_frame: Arc::new(Mutex::new(None)),
            probed_caps: Arc::new(Mutex::new(None)),
        }
    }

    /// List the PipeWire nodes that produce video.
    pub fn discover_nodes(&self) -> Result<Vec<VideoNode>, StartError> {
        Ok(self
            .discover_video_nodes()?
            .into_iter()
            .map(|discovered| discovered.node)
            .collect())
    }

    fn discover_video_nodes(&self) -> Result<Vec<DiscoveredVideoNode>, StartError> {
        let json = self
            .runner
            .run("pw-dump", &[])
            .map_err(|err| unavailable(err.to_string()))?;

        parse_discovered_video_nodes(&json).map_err(|err| unavailable(err.to_string()))
    }
}

impl<R: CommandRunner> VideoInput for PipeWireVideoInput<R> {
    fn probe(&self) -> Result<VideoInputInfo, StartError> {
        let discovered = self.discover_video_nodes()?;
        let index = select_vrc_index(&discovered).ok_or_else(missing_vrc_sender)?;
        let discovered_node = &discovered[index];
        let node = &discovered_node.node;

        ensure_gst()?;
        let filter_caps = if discovered_node.formats.is_empty() {
            // Nodes without exported EnumFormat metadata fall back to the
            // broad raw-video negotiation used before format parsing existed.
            gst::Caps::builder("video/x-raw").build()
        } else {
            probe_filter_caps(&discovered_node.formats)
                .ok_or_else(|| unavailable("no supported raw video format in pw-dump EnumFormat"))?
        };

        let info = probe_caps_with_timeout(node.id, filter_caps.clone())?;
        *self
            .probed_caps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ProbedSourceCaps {
            node_id: node.id,
            caps: filter_caps,
        });
        Ok(info)
    }

    fn build_src(&self, info: &VideoInputInfo) -> Result<gst::Element, StartError> {
        ensure_gst()?;
        let node_id = info.node_id.ok_or_else(missing_vrc_sender)?;

        let src = gst::ElementFactory::make("pipewiresrc")
            .property("target-object", node_id.to_string())
            .property("do-timestamp", true)
            .property("always-copy", false)
            .build()
            .map_err(|err| pipeline_error(format!("failed to create pipewiresrc: {err}")))?;

        attach_frame_probe(&src, "pipewiresrc", &self.last_frame)?;
        let caps = self
            .probed_caps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|probed| probed.node_id == node_id)
            .map(|probed| probed.caps.clone());
        match caps {
            Some(caps) => wrap_source_with_caps(src, &caps),
            None => Ok(src),
        }
    }

    fn signal_present(&self) -> Result<bool, StartError> {
        let nodes = self.discover_nodes()?;
        Ok(select_vrc_node(&nodes).is_some())
    }

    fn last_new_frame(&self) -> Option<Instant> {
        last_frame_time(&self.last_frame)
    }
}

/// Test pattern source used by `--test-source` and integration tests.
#[cfg(feature = "test-source")]
pub struct TestVideoInput {
    last_frame: Arc<Mutex<Option<Instant>>>,
}

#[cfg(feature = "test-source")]
impl TestVideoInput {
    /// Create a test source that has not produced a frame yet.
    pub fn new() -> Self {
        Self {
            last_frame: Arc::new(Mutex::new(None)),
        }
    }
}

#[cfg(feature = "test-source")]
impl Default for TestVideoInput {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "test-source")]
impl VideoInput for TestVideoInput {
    fn probe(&self) -> Result<VideoInputInfo, StartError> {
        Ok(VideoInputInfo {
            width: 1920,
            height: 1080,
            format: "BGRA".to_string(),
            node_id: None,
            zero_copy: false,
        })
    }

    fn build_src(&self, _info: &VideoInputInfo) -> Result<gst::Element, StartError> {
        ensure_gst()?;

        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .property_from_str("pattern", "smpte")
            .build()
            .map_err(|err| pipeline_error(format!("failed to create videotestsrc: {err}")))?;

        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .field("width", 1920i32)
            .field("height", 1080i32)
            .field("framerate", gst::Fraction::new(60, 1))
            .build();
        let filter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .map_err(|err| pipeline_error(format!("failed to create capsfilter: {err}")))?;

        let bin = gst::Bin::new();
        bin.add_many([&src, &filter])
            .map_err(|err| pipeline_error(format!("failed to build test source: {err}")))?;
        gst::Element::link_many([&src, &filter])
            .map_err(|err| pipeline_error(format!("failed to link test source: {err}")))?;

        attach_frame_probe(&src, "videotestsrc", &self.last_frame)?;

        let target = filter
            .static_pad("src")
            .ok_or_else(|| pipeline_error("capsfilter has no src pad"))?;
        let ghost = gst::GhostPad::with_target(&target)
            .map_err(|err| pipeline_error(format!("failed to create ghost pad: {err}")))?;
        bin.add_pad(&ghost)
            .map_err(|err| pipeline_error(format!("failed to export test source: {err}")))?;

        Ok(bin.upcast())
    }

    fn signal_present(&self) -> Result<bool, StartError> {
        Ok(true)
    }

    fn last_new_frame(&self) -> Option<Instant> {
        last_frame_time(&self.last_frame)
    }
}

/// Parse the JSON printed by `pw-dump` into video source nodes.
///
/// `PipeWire:Interface:Node` objects with a video source media class are
/// returned: both legacy `Video/Source` nodes and Spout2PW's
/// `Stream/Output/Video` stream nodes. A missing `node.description` falls back
/// to the node name. The stored id is PipeWire's `object.serial`, which is what
/// `pipewiresrc target-object` expects; `id` is only a fallback for minimal
/// fixtures and older dumps that omit the serial.
pub fn parse_video_nodes(json: &str) -> Result<Vec<VideoNode>, serde_json::Error> {
    Ok(parse_discovered_video_nodes(json)?
        .into_iter()
        .map(|discovered| discovered.node)
        .collect())
}

fn parse_discovered_video_nodes(json: &str) -> Result<Vec<DiscoveredVideoNode>, serde_json::Error> {
    let objects: Vec<serde_json::Value> = serde_json::from_str(json)?;
    let mut nodes = Vec::new();

    for object in objects {
        if object.get("type").and_then(serde_json::Value::as_str) != Some("PipeWire:Interface:Node")
        {
            continue;
        }

        let Some(props) = object.pointer("/info/props") else {
            continue;
        };
        let Some(media_class) = props.get("media.class").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if !is_video_source_class(media_class) {
            continue;
        }

        let Some(id) = props
            .get("object.serial")
            .and_then(serde_json::Value::as_u64)
            .or_else(|| object.get("id").and_then(serde_json::Value::as_u64))
            .and_then(|id| u32::try_from(id).ok())
        else {
            continue;
        };

        let name = props
            .get("node.name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let description = props
            .get("node.description")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| name.clone());
        let formats = parse_enum_formats(&object);

        nodes.push(DiscoveredVideoNode {
            node: VideoNode {
                id,
                name,
                description,
            },
            formats,
        });
    }

    Ok(nodes)
}

/// Parse fixed/choice raw video formats from a node's `EnumFormat` params.
fn parse_enum_formats(object: &serde_json::Value) -> Vec<NodeFormat> {
    object
        .pointer("/info/params/EnumFormat")
        .and_then(serde_json::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let media_type = entry.get("mediaType")?.as_str()?;
                    let media_subtype = entry.get("mediaSubtype")?.as_str()?;
                    if media_type != "video" || media_subtype != "raw" {
                        return None;
                    }
                    let format = entry.get("format")?.as_str()?.to_owned();
                    let modifiers = parse_modifiers(entry);
                    let framerate = parse_source_framerate(entry);
                    Some(NodeFormat {
                        format,
                        modifiers,
                        framerate,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parse a `{ "num": N, "denom": D }` fraction from `pw-dump`.
fn parse_fraction(value: &serde_json::Value) -> Option<gst::Fraction> {
    let numerator = value.get("num")?.as_i64()?;
    let denominator = value.get("denom")?.as_i64()?;
    if numerator <= 0
        || denominator <= 0
        || numerator > i64::from(i32::MAX)
        || denominator > i64::from(i32::MAX)
    {
        return None;
    }
    Some(gst::Fraction::new(numerator as i32, denominator as i32))
}

/// Pick a concrete source frame rate from a node's `framerate` field.
///
/// `pw-dump` reports a range as `{ "min": {...}, "max": {...} }` (often with
/// an invalid `0/1` default). Leaving the rate unconstrained makes
/// `pipewiresrc` negotiate `0/1`, which makes `videorate` assume a one-second
/// frame period and breaks latency configuration. Prefer standard 60 fps when
/// the advertised range allows it, then other common rates, then the nearest
/// advertised bound.
fn parse_source_framerate(entry: &serde_json::Value) -> Option<gst::Fraction> {
    let framerate = entry.get("framerate")?;
    if let Some(fixed) = parse_fraction(framerate) {
        return Some(fixed);
    }

    let min = framerate.get("min").and_then(parse_fraction);
    let max = framerate.get("max").and_then(parse_fraction);
    for fps in [60, 30, 25, 24] {
        let candidate = gst::Fraction::new(fps, 1);
        if min.is_none_or(|min| candidate >= min) && max.is_none_or(|max| candidate <= max) {
            return Some(candidate);
        }
    }

    match (min, max) {
        (Some(min), Some(max)) if max > gst::Fraction::new(60, 1) => Some(min),
        (Some(_), Some(max)) => Some(max),
        (Some(min), None) => Some(min),
        (None, Some(max)) => Some(max),
        (None, None) => None,
    }
}

/// Read raw-video modifiers from one `EnumFormat` entry.
///
/// Older dumps and hand-written fixtures encode `modifier` as a bare integer.
/// Real `pw-dump` output represents the SPA choice as an object with
/// `default` and `altN` keys. Keep every advertised value, de-duplicated, so
/// the caps list can prefer a transportable modifier such as linear.
fn parse_modifiers(entry: &serde_json::Value) -> Option<Vec<u64>> {
    let modifier = entry.get("modifier")?;
    match modifier {
        serde_json::Value::Object(choice) => {
            let mut modifiers = Vec::new();
            if let Some(default) = choice.get("default").and_then(serde_json::Value::as_u64) {
                modifiers.push(default);
            }
            for (key, value) in choice {
                if key == "default" {
                    continue;
                }
                if let Some(value) = value.as_u64()
                    && !modifiers.contains(&value)
                {
                    modifiers.push(value);
                }
            }
            (!modifiers.is_empty()).then_some(modifiers)
        }
        other => other.as_u64().map(|modifier| vec![modifier]),
    }
}

/// Build caps that match the raw formats advertised by a PipeWire node.
///
/// `gstpipewiresrc` converts SPA formats with a modifier into DMABuf
/// `DMA_DRM` caps, and its caps sanitizer rejects DMABuf structures that omit
/// `format` or `drm-format`. Building the filter from the node's own
/// `EnumFormat` gives `pipewiresrc` an exact, valid intersection before the
/// live negotiation starts instead of letting it fixate empty caps.
fn probe_filter_caps(formats: &[NodeFormat]) -> Option<gst::Caps> {
    let mut caps = gst::Caps::new_empty();
    for format in formats {
        let video_format = gst_video::VideoFormat::from_string(&format.format);
        if video_format == gst_video::VideoFormat::Unknown {
            continue;
        }

        let Some(modifiers) = format.modifiers.as_deref() else {
            let mut builder =
                gst::Structure::builder("video/x-raw").field("format", format.format.as_str());
            if let Some(framerate) = format.framerate {
                builder = builder.field("framerate", framerate);
            }
            caps.merge(gst::Caps::from(builder.build()));
            continue;
        };

        // Prefer linear first when advertised. Some producers advertise a
        // non-linear modifier by default whose buffers cannot be imported by
        // EGL/VA-API, while their linear buffers import reliably.
        let mut ordered = Vec::with_capacity(modifiers.len());
        if modifiers.contains(&0) {
            ordered.push(0);
        }
        for &modifier in modifiers {
            if modifier != 0 && !ordered.contains(&modifier) {
                ordered.push(modifier);
            }
        }

        for modifier in ordered {
            let structure = if modifier == DRM_FORMAT_MOD_INVALID {
                let mut builder =
                    gst::Structure::builder("video/x-raw").field("format", format.format.as_str());
                if let Some(framerate) = format.framerate {
                    builder = builder.field("framerate", framerate);
                }
                builder.build()
            } else {
                let Ok(fourcc) = gst_video::dma_drm_fourcc_from_format(video_format) else {
                    continue;
                };
                let drm_format = gst_video::dma_drm_fourcc_to_string(fourcc, modifier);
                let mut builder = gst::Structure::builder("video/x-raw")
                    .field("format", "DMA_DRM")
                    .field("drm-format", drm_format.as_str());
                if let Some(framerate) = format.framerate {
                    builder = builder.field("framerate", framerate);
                }
                builder.build()
            };
            let single =
                gst::Caps::builder_full_with_features(gst::CapsFeatures::new(["memory:DMABuf"]))
                    .structure(structure)
                    .build();
            caps.merge(single);
        }
    }

    (caps.size() > 0).then_some(caps)
}

/// Whether a PipeWire `media.class` publishes video suitable for capture.
///
/// Spout2PW exposes the VRChat camera as a PipeWire `Stream/Output/Video`
/// stream node (`spout2pw.VRChat.VRCSender1`), while older versions and other
/// PipeWire video producers use `Video/Source`.
fn is_video_source_class(media_class: &str) -> bool {
    matches!(media_class, "Video/Source" | "Stream/Output/Video")
}

/// Pick the Spout2PW camera node, preferring `VRCSender1`.
///
/// Matching is case-insensitive across both the node name and description.
/// `VRCSender1` wins over a plain `Spout2PW` node because Spout2PW can publish
/// several senders and only the first is VRChat's camera.
pub fn select_vrc_node(nodes: &[VideoNode]) -> Option<&VideoNode> {
    nodes
        .iter()
        .find(|node| node_contains(node, VRC_SENDER_MATCH))
        .or_else(|| {
            nodes
                .iter()
                .find(|node| node_contains(node, SPOUT2PW_MATCH))
        })
}

fn select_vrc_index(nodes: &[DiscoveredVideoNode]) -> Option<usize> {
    nodes
        .iter()
        .position(|discovered| node_contains(&discovered.node, VRC_SENDER_MATCH))
        .or_else(|| {
            nodes
                .iter()
                .position(|discovered| node_contains(&discovered.node, SPOUT2PW_MATCH))
        })
}

fn node_contains(node: &VideoNode, needle: &str) -> bool {
    node.name.to_lowercase().contains(needle) || node.description.to_lowercase().contains(needle)
}

/// Attach a non-blocking probe that records when a buffer arrives and repairs
/// stale timestamps emitted by PipeWire producers such as Spout2PW.
fn attach_frame_probe(
    src: &gst::Element,
    label: &str,
    last_frame: &Arc<Mutex<Option<Instant>>>,
) -> Result<(), StartError> {
    let pad = src
        .static_pad("src")
        .ok_or_else(|| pipeline_error(format!("{label} has no src pad")))?;

    let last_frame = Arc::clone(last_frame);
    let last_pts = Mutex::new(None);
    pad.add_probe(gst::PadProbeType::BUFFER, move |_pad, info| {
        if let Some(buffer) = info.buffer_mut() {
            repair_buffer_timestamps(buffer.make_mut(), &last_pts);
        }
        store_frame_time(&last_frame);
        gst::PadProbeReturn::Ok
    })
    .ok_or_else(|| pipeline_error(format!("failed to attach a frame probe to {label}")))?;

    Ok(())
}

/// Ensure a live video buffer has a strictly increasing PTS.
///
/// Spout2PW publishes `SPA_META_Header.pts = 0`, which `pipewiresrc` copies
/// into every buffer. With `do-timestamp=true`, GStreamer still fills a
/// monotonic DTS and the right buffer duration. Reusing that DTS (or advancing
/// by the buffer duration) keeps the downstream muxer on a real timeline.
fn repair_buffer_timestamps(buffer: &mut gst::BufferRef, last_pts: &Mutex<Option<ClockTime>>) {
    let mut state = last_pts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = *state;
    let stale = match buffer.pts() {
        None => true,
        Some(pts) => previous.is_some_and(|previous| pts <= previous),
    };

    if stale {
        let replacement = buffer
            .dts()
            .filter(|dts| previous.is_none_or(|previous| *dts > previous))
            .or_else(|| {
                let step = buffer
                    .duration()
                    .filter(|duration| *duration > ClockTime::ZERO)?;
                previous.map(|previous| previous + step)
            });
        if let Some(replacement) = replacement {
            buffer.set_pts(replacement);
        }
    }

    if let Some(pts) = buffer.pts() {
        *state = Some(pts);
    }
}

fn store_frame_time(last_frame: &Mutex<Option<Instant>>) {
    match last_frame.lock() {
        Ok(mut slot) => *slot = Some(Instant::now()),
        Err(poisoned) => *poisoned.into_inner() = Some(Instant::now()),
    }
}

fn last_frame_time(last_frame: &Mutex<Option<Instant>>) -> Option<Instant> {
    last_frame
        .lock()
        .map(|slot| *slot)
        .unwrap_or_else(|poisoned| *poisoned.into_inner())
}

/// Wrap a raw `pipewiresrc` with the relaxed caps selected during probing.
///
/// Keeping the format/modifier constraint on the source itself guarantees
/// `pipewiresrc` negotiates a non-empty caps intersection. Resolution and
/// frame rate stay unconstrained so the existing resolution-change probe can
/// still observe a new camera size and restart the recording.
fn wrap_source_with_caps(src: gst::Element, caps: &gst::Caps) -> Result<gst::Element, StartError> {
    let filter = gst::ElementFactory::make("capsfilter")
        .property("caps", caps)
        .build()
        .map_err(|err| pipeline_error(format!("failed to create capsfilter: {err}")))?;
    let bin = gst::Bin::new();
    bin.add_many([&src, &filter])
        .map_err(|err| pipeline_error(format!("failed to build source bin: {err}")))?;
    gst::Element::link_many([&src, &filter])
        .map_err(|err| pipeline_error(format!("failed to link source bin: {err}")))?;

    let target = filter
        .static_pad("src")
        .ok_or_else(|| pipeline_error("source capsfilter has no src pad"))?;
    let ghost = gst::GhostPad::with_target(&target)
        .map_err(|err| pipeline_error(format!("failed to create source ghost pad: {err}")))?;
    bin.add_pad(&ghost)
        .map_err(|err| pipeline_error(format!("failed to export source bin: {err}")))?;
    Ok(bin.upcast())
}

/// Run the probe pipeline in a worker thread with a hard outer timeout.
///
/// Even with valid caps, `pipewiresrc` negotiates inside
/// `gst_element_set_state` and can block in its native wait when the producer
/// changes format unexpectedly. The worker keeps the controller responsive so
/// a failed probe becomes a normal start error instead of a stuck 「開始中」.
fn probe_caps_with_timeout(
    node_id: u32,
    filter_caps: gst::Caps,
) -> Result<VideoInputInfo, StartError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::Builder::new()
        .name("pipewire-video-probe".to_owned())
        .spawn(move || {
            let result = probe_caps(node_id, filter_caps)
                .and_then(|caps| video_info_from_caps(&caps, Some(node_id), false));
            let _ = tx.send(result);
        })
        .map_err(|err| unavailable(format!("failed to start video probe: {err}")))?;

    match rx.recv_timeout(PROBE_TIMEOUT + Duration::from_millis(500)) {
        Ok(result) => {
            let _ = handle.join();
            result
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // Detach the worker. The native pipewiresrc wait has its own
            // bounded timeout, so it exits on its own.
            drop(handle);
            Err(unavailable(format!(
                "timed out after {}s waiting for video caps",
                PROBE_TIMEOUT.as_secs()
            )))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = handle.join();
            Err(unavailable("video probe terminated unexpectedly"))
        }
    }
}

/// Run a short pipeline against `node_id` and return the negotiated caps.
///
/// The capsfilter carries exact raw-format/DMABuf constraints derived from the
/// source node, so `pipewiresrc` can intersect them with the fixed caps from
/// PipeWire without fixating empty caps.
fn probe_caps(node_id: u32, filter_caps: gst::Caps) -> Result<gst::Caps, StartError> {
    ensure_gst()?;

    let src = gst::ElementFactory::make("pipewiresrc")
        .property("target-object", node_id.to_string())
        .property("do-timestamp", true)
        .build()
        .map_err(|err| unavailable(format!("failed to create pipewiresrc: {err}")))?;
    let filter = gst::ElementFactory::make("capsfilter")
        .property("caps", filter_caps)
        .build()
        .map_err(|err| unavailable(format!("failed to create capsfilter: {err}")))?;
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
        .map_err(|err| unavailable(format!("failed to create fakesink: {err}")))?;

    let pipeline = gst::Pipeline::new();
    pipeline
        .add_many([&src, &filter, &sink])
        .map_err(|err| unavailable(format!("failed to assemble the probe pipeline: {err}")))?;
    gst::Element::link_many([&src, &filter, &sink])
        .map_err(|err| unavailable(format!("failed to link the probe pipeline: {err}")))?;

    let caps = run_probe(&pipeline, &src, &filter);
    let _ = pipeline.set_state(gst::State::Null);
    caps
}

fn run_probe(
    pipeline: &gst::Pipeline,
    src: &gst::Element,
    filter: &gst::Element,
) -> Result<gst::Caps, StartError> {
    // `pipewiresrc` is a live source. A transition to PAUSED returns
    // NO_PREROLL and never posts ASYNC_DONE, so waiting for ASYNC_DONE while
    // paused always times out even when the node exists. Start PLAYING and
    // poll the negotiated caps directly.
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|err| unavailable(format!("probe pipeline failed to start: {err}")))?;

    let bus = pipeline
        .bus()
        .ok_or_else(|| unavailable("probe pipeline has no bus"))?;
    let deadline = Instant::now() + PROBE_TIMEOUT;

    loop {
        if let Some(message) = bus.pop_filtered(&[gst::MessageType::Error]) {
            if let gst::MessageView::Error(error) = message.view() {
                return Err(unavailable(format!("pipewiresrc error: {}", error.error())));
            }
        }

        if let Some(caps) = negotiated_caps(src, filter) {
            return Ok(caps);
        }

        if Instant::now() >= deadline {
            return Err(unavailable(format!(
                "timed out after {}s waiting for video caps",
                PROBE_TIMEOUT.as_secs()
            )));
        }

        std::thread::sleep(PROBE_POLL_INTERVAL);
    }
}

/// Caps currently negotiated on either side of the probe capsfilter.
fn negotiated_caps(src: &gst::Element, filter: &gst::Element) -> Option<gst::Caps> {
    src.static_pad("src")
        .and_then(|pad| pad.current_caps())
        .or_else(|| filter.static_pad("sink").and_then(|pad| pad.current_caps()))
}

/// Turn negotiated raw-video caps into the format reported by `probe`.
///
/// `zero_copy_hint` is set when the DMABuf probe succeeded; the caps feature
/// is also checked so a source that advertises DMABuf in its caps is treated
/// as zero-copy even when the probe used system memory.
fn video_info_from_caps(
    caps: &gst::Caps,
    node_id: Option<u32>,
    zero_copy_hint: bool,
) -> Result<VideoInputInfo, StartError> {
    // HDR is authoritative: detect it before format parsing so a source
    // cannot appear usable just because its raw format is unusual.
    if caps_are_hdr(caps) {
        return Err(StartError::VideoHdrUnsupported);
    }

    let (width, height, format) = if gst_video::is_dma_drm_caps(caps) {
        let info = gst_video::VideoInfoDmaDrm::from_caps(caps)
            .map_err(|err| unavailable(format!("unsupported DMA-BUF video caps: {err}")))?;
        let format = gst_video::dma_drm_fourcc_to_format(info.fourcc())
            .map(|format| format.to_string())
            .unwrap_or_else(|_| "DMA_DRM".to_owned());
        (info.width(), info.height(), format)
    } else {
        let info = gst_video::VideoInfo::from_caps(caps)
            .map_err(|err| unavailable(format!("unsupported video caps: {err}")))?;
        (info.width(), info.height(), info.format().to_string())
    };

    Ok(VideoInputInfo {
        width,
        height,
        format,
        node_id,
        zero_copy: zero_copy_hint || caps_have_dmabuf(caps),
    })
}

/// Whether colorimetry describes an HDR signal.
///
/// The recorder only handles SDR; BT.2020 primaries and the PQ/HLG transfer
/// functions mean the source is HDR even before the bit depth is known.
fn colorimetry_is_hdr(colorimetry: &gst_video::VideoColorimetry) -> bool {
    use gst_video::{VideoColorPrimaries, VideoTransferFunction};

    matches!(colorimetry.primaries(), VideoColorPrimaries::Bt2020)
        || matches!(
            colorimetry.transfer(),
            VideoTransferFunction::Smpte2084 | VideoTransferFunction::AribStdB67
        )
}

/// Whether any structure in `caps` carries the `memory:DMABuf` feature.
fn caps_have_dmabuf(caps: &gst::Caps) -> bool {
    (0..caps.size()).any(|index| {
        caps.features(index)
            .is_some_and(|features| features.contains("memory:DMABuf"))
    })
}

/// Whether any structure in `caps` describes an HDR signal.
///
/// Colorimetry is the canonical source of this information, but a structure
/// can also carry a bare `transfer` field; both are checked so the helper is
/// robust against partly-populated caps from platform sources.
fn caps_are_hdr(caps: &gst::Caps) -> bool {
    (0..caps.size()).any(|index| {
        let Some(structure) = caps.structure(index) else {
            return false;
        };

        let colorimetry_hdr = structure
            .get::<&str>("colorimetry")
            .ok()
            .is_some_and(|value| {
                value.parse::<gst_video::VideoColorimetry>().map_or_else(
                    |_| colorimetry_name_is_hdr(value),
                    |colorimetry| colorimetry_is_hdr(&colorimetry),
                )
            });
        let transfer_hdr = structure
            .get::<&str>("transfer")
            .ok()
            .is_some_and(transfer_name_is_hdr);

        colorimetry_hdr || transfer_hdr
    })
}

/// Fallback for colorimetry strings the parser rejects.
fn colorimetry_name_is_hdr(name: &str) -> bool {
    let name = name.to_ascii_lowercase();

    name.contains("bt2020")
        || name.contains("bt2100")
        || name.contains("smpte2084")
        || name.contains("arib-std-b67")
        || name.contains("hlg")
}

/// Whether a bare transfer-function field names PQ or HLG.
fn transfer_name_is_hdr(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "smpte2084" | "pq" | "arib-std-b67" | "hlg" | "bt2100-pq" | "bt2100-hlg"
    )
}

fn ensure_gst() -> Result<(), StartError> {
    gst::init().map_err(|err| StartError::GstInitFailed(err.to_string()))
}

fn unavailable(detail: impl std::fmt::Display) -> StartError {
    StartError::VideoUnavailable(format!("{VRC_SENDER}: {detail}"))
}

fn missing_vrc_sender() -> StartError {
    StartError::VideoUnavailable(VRC_SENDER.to_owned())
}

fn pipeline_error(detail: impl std::fmt::Display) -> StartError {
    StartError::PipelineError(detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/pw_dump_video.json");

    #[derive(Debug, Clone, Default)]
    struct FakeRunner {
        state: Arc<Mutex<FakeState>>,
    }

    #[derive(Debug, Default)]
    struct FakeState {
        stdout: String,
        fail: bool,
        calls: Vec<(String, Vec<String>)>,
    }

    impl FakeRunner {
        fn ok(stdout: &str) -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeState {
                    stdout: stdout.to_owned(),
                    ..FakeState::default()
                })),
            }
        }

        fn failing() -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeState {
                    fail: true,
                    ..FakeState::default()
                })),
            }
        }

        fn calls(&self) -> Vec<(String, Vec<String>)> {
            self.state.lock().unwrap().calls.clone()
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, PlatformError> {
            let mut state = self.state.lock().unwrap();
            state.calls.push((
                program.to_owned(),
                args.iter().map(|arg| arg.to_string()).collect(),
            ));

            if state.fail {
                Err(PlatformError::Unsupported)
            } else {
                Ok(state.stdout.clone())
            }
        }
    }

    fn raw_caps(format: &str) -> gst::Caps {
        gst::Caps::builder("video/x-raw")
            .field("format", format)
            .field("width", 1280i32)
            .field("height", 720i32)
            .field("framerate", gst::Fraction::new(60, 1))
            .build()
    }

    fn sample_info(width: u32, height: u32, zero_copy: bool) -> VideoInputInfo {
        VideoInputInfo {
            width,
            height,
            format: "BGRA".to_owned(),
            node_id: Some(42),
            zero_copy,
        }
    }

    #[test]
    fn discovery_finds_vrc_sender_from_pw_dump() {
        let json = include_str!("../tests/fixtures/pw_dump_video.json");
        let nodes = parse_video_nodes(json).unwrap();
        assert!(nodes.iter().any(|n| n.name.contains("VRCSender1")));
    }

    #[test]
    fn discovery_keeps_only_video_source_nodes() {
        let nodes = parse_video_nodes(FIXTURE).unwrap();

        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, 42);
        assert_eq!(nodes[0].name, "spout2pw-VRCSender1");
        assert_eq!(nodes[0].description, "Spout2PW VRCSender1");
    }

    #[test]
    fn discovery_accepts_spout2pw_stream_output_video_nodes() {
        let json = r#"[
            {
                "id": 77,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Video",
                        "node.name": "spout2pw.VRChat.VRCSender1",
                        "node.description": "Spout2PW (VRChat): VRCSender1"
                    }
                }
            }
        ]"#;

        let nodes = parse_video_nodes(json).unwrap();

        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, 77);
        assert_eq!(nodes[0].name, "spout2pw.VRChat.VRCSender1");
        assert_eq!(nodes[0].description, "Spout2PW (VRChat): VRCSender1");
        assert_eq!(select_vrc_node(&nodes).unwrap().id, 77);
        assert_eq!(
            PipeWireVideoInput::new(FakeRunner::ok(json)).signal_present(),
            Ok(true)
        );
    }

    #[test]
    fn discovery_prefers_the_pipewire_object_serial_for_targeting() {
        let json = r#"[
            {
                "id": 77,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Video",
                        "node.name": "spout2pw.VRChat.VRCSender1",
                        "node.description": "Spout2PW (VRChat): VRCSender1",
                        "object.serial": 4124
                    }
                }
            }
        ]"#;

        let nodes = parse_video_nodes(json).unwrap();

        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, 4124);
        assert_eq!(select_vrc_node(&nodes).unwrap().id, 4124);
    }

    #[test]
    fn probe_filter_caps_match_spout2pw_dmabuf_modifier() {
        gst::init().unwrap();
        let json = r#"[
            {
                "id": 77,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Video",
                        "node.name": "spout2pw.VRChat.VRCSender1",
                        "node.description": "Spout2PW (VRChat): VRCSender1",
                        "object.serial": 4124
                    },
                    "params": {
                        "EnumFormat": [
                            {
                                "mediaType": "video",
                                "mediaSubtype": "raw",
                                "format": "BGRA",
                                "modifier": 144115206334822913,
                                "size": { "width": 1280, "height": 720 },
                                "framerate": { "num": 60, "denom": 1 }
                            }
                        ]
                    }
                }
            }
        ]"#;
        let discovered = parse_discovered_video_nodes(json).unwrap();
        let caps = probe_filter_caps(&discovered[0].formats).unwrap();

        assert!(caps_have_dmabuf(&caps));
        let structure = caps.structure(0).unwrap();
        assert_eq!(structure.get::<&str>("format").unwrap(), "DMA_DRM");
        let fourcc = gst_video::dma_drm_fourcc_from_format(gst_video::VideoFormat::Bgra).unwrap();
        let expected = gst_video::dma_drm_fourcc_to_string(fourcc, 144115206334822913);
        assert_eq!(
            structure.get::<&str>("drm-format").unwrap(),
            expected.as_str()
        );
    }

    #[test]
    fn probe_filter_caps_prefer_linear_spout2pw_choice_modifier() {
        gst::init().unwrap();
        let json = r#"[
            {
                "id": 243,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Video",
                        "node.name": "spout2pw.VRChat.VRCSender1",
                        "node.description": "Spout2PW (VRChat): VRCSender1",
                        "object.serial": 184728
                    },
                    "params": {
                        "EnumFormat": [
                            {
                                "mediaType": "video",
                                "mediaSubtype": "raw",
                                "format": "BGRA",
                                "modifier": {
                                    "default": 144115188757872388,
                                    "alt1": 144115188757872388,
                                    "alt2": 144115188757856004,
                                    "alt11": 0
                                },
                                "size": { "width": 1920, "height": 1080 },
                                "framerate": { "default": { "num": 0, "denom": 1 }, "min": { "num": 1, "denom": 1 }, "max": { "num": 1000, "denom": 1 } }
                            }
                        ]
                    }
                }
            }
        ]"#;
        let discovered = parse_discovered_video_nodes(json).unwrap();
        let caps = probe_filter_caps(&discovered[0].formats).unwrap();

        assert!(caps_have_dmabuf(&caps));
        assert!(caps.size() >= 2);
        let structure = caps.structure(0).unwrap();
        assert_eq!(structure.get::<&str>("format").unwrap(), "DMA_DRM");
        let fourcc = gst_video::dma_drm_fourcc_from_format(gst_video::VideoFormat::Bgra).unwrap();
        let expected = gst_video::dma_drm_fourcc_to_string(fourcc, 0);
        assert_eq!(
            structure.get::<&str>("drm-format").unwrap(),
            expected.as_str()
        );
        assert_eq!(
            structure.get::<gst::Fraction>("framerate").unwrap(),
            gst::Fraction::new(60, 1)
        );
    }

    #[test]
    fn buffer_timestamp_repair_replaces_stale_pts_with_monotonic_dts() {
        gst::init().unwrap();
        let last_pts = Mutex::new(None);
        let duration = ClockTime::from_nseconds(16_666_666);
        let make = |pts: u64, dts: u64| {
            let mut buffer = gst::Buffer::new();
            {
                let buffer = buffer.make_mut();
                buffer.set_pts(Some(ClockTime::from_nseconds(pts)));
                buffer.set_dts(Some(ClockTime::from_nseconds(dts)));
                buffer.set_duration(Some(duration));
            }
            buffer
        };

        let mut first = make(283_493, 566_986);
        repair_buffer_timestamps(first.make_mut(), &last_pts);
        assert_eq!(first.pts(), Some(ClockTime::from_nseconds(283_493)));

        let mut second = make(283_493, 17_210_227);
        repair_buffer_timestamps(second.make_mut(), &last_pts);
        assert_eq!(second.pts(), Some(ClockTime::from_nseconds(17_210_227)));

        let mut third = make(283_493, 33_895_587);
        repair_buffer_timestamps(third.make_mut(), &last_pts);
        assert_eq!(third.pts(), Some(ClockTime::from_nseconds(33_895_587)));
    }

    #[test]
    fn buffer_timestamp_repair_preserves_monotonic_pts_and_uses_duration_fallback() {
        gst::init().unwrap();
        let last_pts = Mutex::new(None);
        let duration = ClockTime::from_nseconds(16_666_666);

        let mut valid = gst::Buffer::new();
        {
            let buffer = valid.make_mut();
            buffer.set_pts(Some(ClockTime::from_nseconds(100)));
            buffer.set_dts(Some(ClockTime::from_nseconds(200)));
        }
        repair_buffer_timestamps(valid.make_mut(), &last_pts);
        assert_eq!(valid.pts(), Some(ClockTime::from_nseconds(100)));

        let mut stale = gst::Buffer::new();
        {
            let buffer = stale.make_mut();
            buffer.set_pts(Some(ClockTime::from_nseconds(100)));
            buffer.set_dts(Some(ClockTime::from_nseconds(100)));
            buffer.set_duration(Some(duration));
        }
        repair_buffer_timestamps(stale.make_mut(), &last_pts);
        assert_eq!(stale.pts(), Some(ClockTime::from_nseconds(100) + duration));
    }

    #[test]
    fn probe_filter_caps_keep_system_memory_formats() {
        gst::init().unwrap();
        let json = r#"[
            {
                "id": 9,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Video/Source",
                        "node.name": "camera",
                        "object.serial": 22
                    },
                    "params": {
                        "EnumFormat": [
                            {
                                "mediaType": "video",
                                "mediaSubtype": "raw",
                                "format": "YUY2",
                                "size": { "width": 1280, "height": 720 }
                            }
                        ]
                    }
                }
            }
        ]"#;
        let discovered = parse_discovered_video_nodes(json).unwrap();
        let caps = probe_filter_caps(&discovered[0].formats).unwrap();

        assert!(!caps_have_dmabuf(&caps));
        let structure = caps.structure(0).unwrap();
        assert_eq!(structure.get::<&str>("format").unwrap(), "YUY2");
    }

    #[test]
    fn discovery_falls_back_to_the_node_name_for_description() {
        let json = r#"[
            {
                "id": 7,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Video/Source",
                        "node.name": "spout2pw-Camera"
                    }
                }
            }
        ]"#;

        let nodes = parse_video_nodes(json).unwrap();

        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].description, "spout2pw-Camera");
    }

    #[test]
    fn selection_prefers_vrc_sender_name() {
        let nodes = vec![
            VideoNode {
                id: 1,
                name: "other".into(),
                description: "Other".into(),
            },
            VideoNode {
                id: 2,
                name: "spout2pw-VRCSender1".into(),
                description: "Spout2PW VRCSender1".into(),
            },
        ];
        assert_eq!(select_vrc_node(&nodes).unwrap().id, 2);
    }

    #[test]
    fn selection_matches_names_case_insensitively() {
        let nodes = vec![
            VideoNode {
                id: 1,
                name: "spout2pw-sender2".into(),
                description: "Second sender".into(),
            },
            VideoNode {
                id: 2,
                name: "SPOUT2PW-vrcSENDER1".into(),
                description: "Camera".into(),
            },
        ];

        assert_eq!(select_vrc_node(&nodes).unwrap().id, 2);
    }

    #[test]
    fn selection_falls_back_to_any_spout2pw_node() {
        let nodes = vec![
            VideoNode {
                id: 1,
                name: "camera".into(),
                description: "Camera".into(),
            },
            VideoNode {
                id: 2,
                name: "spout2pw-sender2".into(),
                description: "Spout2PW Sender 2".into(),
            },
        ];

        assert_eq!(select_vrc_node(&nodes).unwrap().id, 2);
    }

    #[test]
    fn missing_vrc_sender_is_an_error() {
        let nodes = vec![VideoNode {
            id: 1,
            name: "camera".into(),
            description: "Camera".into(),
        }];
        assert!(select_vrc_node(&nodes).is_none());
    }

    #[test]
    fn discover_nodes_runs_pw_dump_and_parses_the_output() {
        let runner = FakeRunner::ok(FIXTURE);
        let input = PipeWireVideoInput::new(runner.clone());

        let nodes = input.discover_nodes().unwrap();

        assert_eq!(nodes, parse_video_nodes(FIXTURE).unwrap());
        assert_eq!(runner.calls(), vec![("pw-dump".to_owned(), Vec::new())]);
    }

    #[test]
    fn discover_nodes_maps_runner_failures_to_video_unavailable() {
        let input = PipeWireVideoInput::new(FakeRunner::failing());

        let error = input.discover_nodes().unwrap_err();

        assert!(matches!(error, StartError::VideoUnavailable(_)));
    }

    #[test]
    fn signal_present_detects_the_vrc_sender_without_a_pipeline() {
        let runner = FakeRunner::ok(FIXTURE);
        let input = PipeWireVideoInput::new(runner.clone());

        assert_eq!(input.signal_present(), Ok(true));
        assert_eq!(runner.calls(), vec![("pw-dump".to_owned(), Vec::new())]);
    }

    #[test]
    fn signal_present_is_false_without_a_vrc_node() {
        let json = r#"[
            {
                "id": 7,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Video/Source",
                        "node.name": "camera",
                        "node.description": "Webcam"
                    }
                }
            }
        ]"#;
        let input = PipeWireVideoInput::new(FakeRunner::ok(json));

        assert_eq!(input.signal_present(), Ok(false));
    }

    #[test]
    fn signal_present_propagates_discovery_failures() {
        let input = PipeWireVideoInput::new(FakeRunner::failing());

        let error = input.signal_present().unwrap_err();

        assert!(matches!(error, StartError::VideoUnavailable(_)));
    }

    #[test]
    fn probe_without_a_vrc_sender_reports_it_as_unavailable() {
        let input = PipeWireVideoInput::new(FakeRunner::ok("[]"));

        let error = input.probe().unwrap_err();

        assert_eq!(error, StartError::VideoUnavailable("VRCSender1".into()));
    }

    #[test]
    fn last_new_frame_is_none_until_a_buffer_arrives() {
        let input = PipeWireVideoInput::new(FakeRunner::ok("[]"));

        assert_eq!(input.last_new_frame(), None);
    }

    #[test]
    fn build_src_sets_pipewire_properties_without_a_live_node() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pipewiresrc").is_none() {
            eprintln!("skipping: the pipewiresrc plugin is not installed");
            return;
        }

        let input = PipeWireVideoInput::new(FakeRunner::ok("[]"));
        let info = sample_info(1920, 1080, false);

        let src = input.build_src(&info).unwrap();

        assert_eq!(src.factory().unwrap().name().as_str(), "pipewiresrc");
        assert_eq!(src.property::<String>("target-object"), "42");
        assert!(src.property::<bool>("do-timestamp"));
        assert!(!src.property::<bool>("always-copy"));
        assert_eq!(input.last_new_frame(), None);
    }

    #[test]
    fn live_source_negotiates_caps_in_probe() {
        gst::init().unwrap();
        if gst::ElementFactory::find("videotestsrc").is_none() {
            eprintln!("skipping: videotestsrc is not installed");
            return;
        }

        let src = gst::ElementFactory::make("videotestsrc")
            .property("is-live", true)
            .build()
            .unwrap();
        let filter_caps = raw_caps("I420");
        let filter = gst::ElementFactory::make("capsfilter")
            .property("caps", &filter_caps)
            .build()
            .unwrap();
        let sink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .unwrap();

        let pipeline = gst::Pipeline::new();
        pipeline.add_many([&src, &filter, &sink]).unwrap();
        gst::Element::link_many([&src, &filter, &sink]).unwrap();

        let result = run_probe(&pipeline, &src, &filter);
        let _ = pipeline.set_state(gst::State::Null);

        let caps =
            result.expect("a live source must negotiate caps without an ASYNC_DONE in PAUSED");
        let info = gst_video::VideoInfo::from_caps(&caps).unwrap();
        assert_eq!(info.width(), 1280);
        assert_eq!(info.height(), 720);
        assert_eq!(info.format(), gst_video::VideoFormat::I420);
    }

    #[test]
    fn caps_info_reports_dimensions_and_format() {
        gst::init().unwrap();

        let info = video_info_from_caps(&raw_caps("BGRA"), Some(42), false).unwrap();

        assert_eq!(
            info,
            VideoInputInfo {
                width: 1280,
                height: 720,
                format: "BGRA".to_owned(),
                node_id: Some(42),
                zero_copy: false,
            }
        );
    }

    #[test]
    fn caps_info_rejects_bt2020_primaries() {
        gst::init().unwrap();
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .field("width", 1280i32)
            .field("height", 720i32)
            .field("colorimetry", "bt2020")
            .build();

        let error = video_info_from_caps(&caps, Some(42), false).unwrap_err();

        assert_eq!(error, StartError::VideoHdrUnsupported);
    }

    #[test]
    fn colorimetry_hdr_detects_pq_and_hlg_transfers() {
        use gst_video::{
            VideoColorMatrix, VideoColorPrimaries, VideoColorRange, VideoColorimetry,
            VideoTransferFunction,
        };

        for transfer in [
            VideoTransferFunction::Smpte2084,
            VideoTransferFunction::AribStdB67,
        ] {
            let colorimetry = VideoColorimetry::new(
                VideoColorRange::Range0_255,
                VideoColorMatrix::Bt709,
                transfer,
                VideoColorPrimaries::Bt709,
            );
            assert!(colorimetry_is_hdr(&colorimetry), "{transfer:?}");
        }

        let sdr = VideoColorimetry::new(
            VideoColorRange::Range16_235,
            VideoColorMatrix::Bt709,
            VideoTransferFunction::Bt709,
            VideoColorPrimaries::Bt709,
        );
        assert!(!colorimetry_is_hdr(&sdr));
    }

    #[test]
    fn caps_info_marks_dmabuf_as_zero_copy() {
        gst::init().unwrap();
        let caps = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "I420")
            .field("width", 1280i32)
            .field("height", 720i32)
            .build();

        let info = video_info_from_caps(&caps, Some(42), false).unwrap();

        assert!(info.zero_copy);
        assert!(!caps_have_dmabuf(&raw_caps("I420")));
        assert!(
            !video_info_from_caps(&raw_caps("I420"), Some(42), false)
                .unwrap()
                .zero_copy
        );
        assert!(
            video_info_from_caps(&raw_caps("I420"), Some(42), true)
                .unwrap()
                .zero_copy
        );
    }

    #[test]
    fn caps_info_parses_dmabuf_dma_drm_caps() {
        gst::init().unwrap();
        let caps = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .field("drm-format", "AR24:0x020000044051ba01")
            .field("width", 1280i32)
            .field("height", 720i32)
            .field("framerate", gst::Fraction::new(60, 1))
            .build();

        let info = video_info_from_caps(&caps, Some(42), false).unwrap();

        assert_eq!(
            info,
            VideoInputInfo {
                width: 1280,
                height: 720,
                format: "BGRA".to_owned(),
                node_id: Some(42),
                zero_copy: true,
            }
        );
    }

    #[test]
    fn build_src_wraps_probed_dmabuf_caps_in_a_filter() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pipewiresrc").is_none() {
            eprintln!("skipping: the pipewiresrc plugin is not installed");
            return;
        }
        let input = PipeWireVideoInput::new(FakeRunner::ok("[]"));
        let caps = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .field("drm-format", "AR24:0x020000044051ba01")
            .build();
        *input.probed_caps.lock().unwrap() = Some(ProbedSourceCaps { node_id: 42, caps });

        let src = input.build_src(&sample_info(1280, 720, true)).unwrap();

        assert!(src.is::<gst::Bin>());
        let caps = src.static_pad("src").unwrap().query_caps(None);
        assert!(caps_have_dmabuf(&caps));
        let children = src.downcast::<gst::Bin>().unwrap().children();
        assert!(children.iter().any(|child| {
            child
                .factory()
                .is_some_and(|factory| factory.name().as_str() == "pipewiresrc")
        }));
    }

    #[test]
    fn caps_have_dmabuf_detects_the_dmabuf_feature() {
        gst::init().unwrap();
        let dmabuf = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .build();
        let system_memory = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .build();

        assert!(caps_have_dmabuf(&dmabuf));
        assert!(!caps_have_dmabuf(&system_memory));
    }

    #[test]
    fn caps_are_hdr_detects_bt2020_and_pq() {
        gst::init().unwrap();
        let bt2020 = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .field("width", 1280i32)
            .field("height", 720i32)
            .field("colorimetry", "bt2020")
            .build();
        let pq = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .field("width", 1280i32)
            .field("height", 720i32)
            .field("transfer", "smpte2084")
            .build();
        let sdr = gst::Caps::builder("video/x-raw")
            .field("format", "I420")
            .field("width", 1280i32)
            .field("height", 720i32)
            .field("colorimetry", "bt709")
            .build();

        assert!(caps_are_hdr(&bt2020));
        assert!(caps_are_hdr(&pq));
        assert!(!caps_are_hdr(&sdr));
    }

    #[test]
    fn system_command_runner_returns_stdout() {
        let output = SystemCommandRunner.run("printf", &["hello"]).unwrap();

        assert_eq!(output, "hello");
    }

    #[test]
    fn system_command_runner_reports_a_failed_command() {
        let error = SystemCommandRunner
            .run("sh", &["-c", "exit 7"])
            .unwrap_err();

        assert!(matches!(error, PlatformError::Command { .. }));
    }

    #[test]
    fn command_timeout_kills_a_wedged_helper() {
        let started = Instant::now();

        let error = run_command("sh", &["-c", "sleep 5"], Duration::from_millis(50)).unwrap_err();

        assert!(
            started.elapsed() < Duration::from_secs(2),
            "run_command blocked for {:?}",
            started.elapsed()
        );
        assert!(
            matches!(&error, PlatformError::Command { command, source }
                if command == "sh" && source.kind() == std::io::ErrorKind::TimedOut),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn command_timeout_keeps_large_output_intact() {
        let output = run_command(
            "sh",
            &[
                "-c",
                "i=0; while [ $i -lt 20000 ]; do printf x; i=$((i+1)); done",
            ],
            Duration::from_secs(5),
        )
        .unwrap();

        assert_eq!(output.len(), 20_000);
    }

    #[cfg(feature = "test-source")]
    mod test_source {
        use super::*;

        #[test]
        fn signal_present_is_always_true_for_the_test_source() {
            let input = TestVideoInput::new();

            assert_eq!(input.signal_present(), Ok(true));
        }

        #[test]
        fn probe_reports_1080p_bgra_without_counting_a_frame() {
            let input = TestVideoInput::new();
            assert_eq!(input.last_new_frame(), None);

            let info = input.probe().unwrap();

            assert_eq!(
                info,
                VideoInputInfo {
                    width: 1920,
                    height: 1080,
                    format: "BGRA".to_owned(),
                    node_id: None,
                    zero_copy: false,
                }
            );
            assert_eq!(input.last_new_frame(), None);
        }

        #[test]
        fn build_src_pad_probe_records_frames_from_a_running_pipeline() {
            gst::init().unwrap();
            let input = TestVideoInput::new();
            let info = VideoInputInfo {
                width: 1920,
                height: 1080,
                format: "I420".to_owned(),
                node_id: None,
                zero_copy: false,
            };
            let src = input.build_src(&info).unwrap();
            assert_eq!(input.last_new_frame(), None);

            let sink = gst::ElementFactory::make("fakesink")
                .property("sync", false)
                .build()
                .unwrap();
            let pipeline = gst::Pipeline::new();
            pipeline.add_many([&src, &sink]).unwrap();
            gst::Element::link_many([&src, &sink]).unwrap();
            pipeline.set_state(gst::State::Playing).unwrap();

            let deadline = Instant::now() + std::time::Duration::from_secs(2);
            while input.last_new_frame().is_none() && Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }

            let _ = pipeline.set_state(gst::State::Null);
            assert!(input.last_new_frame().is_some());
        }

        #[test]
        fn build_src_returns_videotestsrc_with_i420_1080p60_caps() {
            gst::init().unwrap();
            let input = TestVideoInput::new();
            let info = input.probe().unwrap();

            let src = input.build_src(&info).unwrap();
            let bin = src.downcast::<gst::Bin>().unwrap();
            let children = bin.children();

            assert!(children.iter().any(|element| {
                element
                    .factory()
                    .is_some_and(|factory| factory.name().as_str() == "videotestsrc")
            }));

            let filter = children
                .iter()
                .find(|element| {
                    element
                        .factory()
                        .is_some_and(|factory| factory.name().as_str() == "capsfilter")
                })
                .unwrap();
            let caps = filter.property::<gst::Caps>("caps");
            let caps_info = gst_video::VideoInfo::from_caps(&caps).unwrap();

            assert_eq!(caps_info.width(), 1920);
            assert_eq!(caps_info.height(), 1080);
            assert_eq!(caps_info.format(), gst_video::VideoFormat::I420);
            assert_eq!(caps_info.fps(), gst::Fraction::new(60, 1));
        }
    }
}

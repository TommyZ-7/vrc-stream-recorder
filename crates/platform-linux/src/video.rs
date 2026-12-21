// SPDX-License-Identifier: GPL-3.0-or-later

//! PipeWire video discovery for the Spout2PW camera source.
//!
//! VRChat's camera reaches Linux through Spout2PW, which publishes a PipeWire
//! video node named `VRCSender1`. Discovery reads `pw-dump`, selects that
//! node, and probes its negotiated caps so the recording pipeline can be
//! planned before playback starts.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_video as gst_video;
use vrc_core::error::StartError;
use vrc_platform::{CommandRunner, PlatformError, VideoInput, VideoInputInfo, VideoNode};

/// PipeWire node name used by Spout2PW for the VRChat camera.
const VRC_SENDER: &str = "VRCSender1";

/// Lower-case match strings used when selecting the camera node.
const VRC_SENDER_MATCH: &str = "vrcsender1";
const SPOUT2PW_MATCH: &str = "spout2pw";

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

/// PipeWire-backed video input for the Spout2PW camera.
pub struct PipeWireVideoInput<R: CommandRunner> {
    runner: R,
    last_frame: Arc<Mutex<Option<Instant>>>,
}

impl<R: CommandRunner> PipeWireVideoInput<R> {
    /// Create an input that discovers nodes through `runner`.
    pub fn new(runner: R) -> Self {
        Self {
            runner,
            last_frame: Arc::new(Mutex::new(None)),
        }
    }

    /// List the PipeWire nodes that produce video.
    pub fn discover_nodes(&self) -> Result<Vec<VideoNode>, StartError> {
        let json = self
            .runner
            .run("pw-dump", &[])
            .map_err(|err| unavailable(err.to_string()))?;

        parse_video_nodes(&json).map_err(|err| unavailable(err.to_string()))
    }
}

/// Resolve a DMABuf probe, retrying in system memory unless the source is HDR.
///
/// HDR is a property of the stream rather than of the memory transport, so an
/// HDR result is authoritative and must not be retried. Every other failure
/// (no DMABuf support, unparseable caps, and so on) falls back to the raw
/// `video/x-raw` probe.
fn finish_probe(
    dmabuf: Result<VideoInputInfo, StartError>,
    raw: impl FnOnce() -> Result<VideoInputInfo, StartError>,
) -> Result<VideoInputInfo, StartError> {
    match dmabuf {
        Ok(info) => Ok(info),
        Err(StartError::VideoHdrUnsupported) => Err(StartError::VideoHdrUnsupported),
        Err(_) => raw(),
    }
}

impl<R: CommandRunner> VideoInput for PipeWireVideoInput<R> {
    fn probe(&self) -> Result<VideoInputInfo, StartError> {
        let nodes = self.discover_nodes()?;
        let node = select_vrc_node(&nodes).ok_or_else(missing_vrc_sender)?;

        // Prefer a DMABuf negotiation so the recording pipeline can stay on
        // the GPU. If the node cannot deliver DMABuf, or the DMABuf caps
        // cannot be interpreted, probe system memory and report the source as
        // copy-based. HDR is authoritative and stops the fallback. Each probe
        // tears its pipeline down before the next one starts.
        let dmabuf = probe_caps(node.id, true)
            .and_then(|caps| video_info_from_caps(&caps, Some(node.id), true));

        finish_probe(dmabuf, || {
            let caps = probe_caps(node.id, false)?;
            video_info_from_caps(&caps, Some(node.id), false)
        })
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
        Ok(src)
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
/// to the node name.
pub fn parse_video_nodes(json: &str) -> Result<Vec<VideoNode>, serde_json::Error> {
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

        let Some(id) = object
            .get("id")
            .and_then(serde_json::Value::as_u64)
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

        nodes.push(VideoNode {
            id,
            name,
            description,
        });
    }

    Ok(nodes)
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

fn node_contains(node: &VideoNode, needle: &str) -> bool {
    node.name.to_lowercase().contains(needle) || node.description.to_lowercase().contains(needle)
}

/// Attach a non-blocking probe that records when a buffer arrives.
fn attach_frame_probe(
    src: &gst::Element,
    label: &str,
    last_frame: &Arc<Mutex<Option<Instant>>>,
) -> Result<(), StartError> {
    let pad = src
        .static_pad("src")
        .ok_or_else(|| pipeline_error(format!("{label} has no src pad")))?;

    let last_frame = Arc::clone(last_frame);
    pad.add_probe(gst::PadProbeType::BUFFER, move |_pad, _info| {
        store_frame_time(&last_frame);
        gst::PadProbeReturn::Ok
    })
    .ok_or_else(|| pipeline_error(format!("failed to attach a frame probe to {label}")))?;

    Ok(())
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

/// Run a short pipeline against `node_id` and return the negotiated caps.
///
/// When `dmabuf` is set the pipeline only accepts DMABuf memory, which proves
/// the source can stay zero-copy. The capsfilter keeps negotiation in raw
/// video, so `fakesink` never sees an audio stream from PipeWire.
fn probe_caps(node_id: u32, dmabuf: bool) -> Result<gst::Caps, StartError> {
    ensure_gst()?;

    let src = gst::ElementFactory::make("pipewiresrc")
        .property("target-object", node_id.to_string())
        .property("do-timestamp", true)
        .build()
        .map_err(|err| unavailable(format!("failed to create pipewiresrc: {err}")))?;
    let filter_caps = if dmabuf {
        gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .build()
    } else {
        gst::Caps::builder("video/x-raw").build()
    };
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
    // HDR is authoritative: report it before trying to interpret the raw
    // format, so an unsupported HDR format never triggers a system-memory
    // retry in `finish_probe`.
    if caps_are_hdr(caps) {
        return Err(StartError::VideoHdrUnsupported);
    }

    let info = gst_video::VideoInfo::from_caps(caps)
        .map_err(|err| unavailable(format!("unsupported video caps: {err}")))?;

    Ok(VideoInputInfo {
        width: info.width(),
        height: info.height(),
        format: info.format().to_string(),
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
    fn finish_probe_returns_dmabuf_info_without_falling_back() {
        let expected = sample_info(1920, 1080, true);
        let called = std::cell::Cell::new(false);

        let result = finish_probe(Ok(expected.clone()), || {
            called.set(true);
            Ok(sample_info(1280, 720, false))
        });

        assert_eq!(result.unwrap(), expected);
        assert!(!called.get());
    }

    #[test]
    fn finish_probe_does_not_retry_hdr_errors() {
        let called = std::cell::Cell::new(false);

        let result = finish_probe(Err(StartError::VideoHdrUnsupported), || {
            called.set(true);
            Ok(sample_info(1280, 720, false))
        });

        assert_eq!(result.unwrap_err(), StartError::VideoHdrUnsupported);
        assert!(!called.get());
    }

    #[test]
    fn finish_probe_falls_back_to_raw_after_other_errors() {
        let fallback = sample_info(1280, 720, false);
        let expected = fallback.clone();
        let called = std::cell::Cell::new(false);

        let result = finish_probe(
            Err(StartError::VideoUnavailable(
                "DMABuf unavailable".to_owned(),
            )),
            || {
                called.set(true);
                Ok(fallback)
            },
        );

        assert!(called.get());
        assert_eq!(result.unwrap(), expected);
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

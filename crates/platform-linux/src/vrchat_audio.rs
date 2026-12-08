// SPDX-License-Identifier: GPL-3.0-or-later

//! VRChat application audio capture through a PipeWire virtual sink.
//!
//! VRChat plays its audio on a normal PipeWire playback stream. Recording it
//! without also capturing the rest of the desktop needs a private sink: this
//! module creates an internal stereo sink, links VRChat's playback ports into
//! it, and captures the sink monitor through a `pw_stream`. The samples are
//! pushed into a GStreamer `appsrc`, which the recording engine consumes like
//! any other audio source.
//!
//! Discovery reads `pw-dump`, so it works before any PipeWire object is
//! created locally. The capture itself owns a dedicated PipeWire thread; none
//! of the low-level PipeWire objects leave that thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use pipewire as pw;
use pw::properties::properties;
use pw::proxy::ProxyT;
use pw::spa;
use vrc_core::error::StartError;
use vrc_platform::CommandRunner;
use vrc_platform::audio::{AudioInput, AudioProbe, AudioSourceConfig, AudioSourceSpec};

use crate::video::SystemCommandRunner;

/// Default application selector used by the normal (non-test) constructor.
const DEFAULT_APP: &str = "VRChat";

/// Selector that makes discovery pick the application automatically.
const AUTO_SOURCE: &str = "auto";

/// Sample rate of the capture stream and the `appsrc` caps.
const SAMPLE_RATE: u32 = 48_000;

/// Channel count of the capture stream and the `appsrc` caps.
const CHANNELS: u32 = 2;

/// Bytes per F32LE sample.
const BYTES_PER_SAMPLE: usize = std::mem::size_of::<f32>();

/// Node name of the private sink; also used in diagnostics.
const SINK_NODE_NAME: &str = "vrc-stream-recorder-capture";

/// Upper bound for creating and connecting the capture session.
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum time the caller waits for the capture thread's setup result.
const START_TIMEOUT: Duration = Duration::from_secs(6);

/// How long one setup loop iteration blocks while waiting for PipeWire.
const WAIT_STEP: Duration = Duration::from_millis(20);

/// Buffers kept between the realtime callback and the GStreamer pusher.
const QUEUE_CAPACITY: usize = 64;

/// One playback node reported by `pw-dump`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VrchatAudioNode {
    /// PipeWire global id of the playback node.
    pub node_id: u32,
    /// PipeWire client id that owns the node, or 0 when unknown.
    pub client_id: u32,
    /// `node.name` reported by PipeWire.
    pub name: String,
    /// Application binary, or the application name when the binary is absent.
    pub app: String,
}

/// Parse the JSON printed by `pw-dump` into playback nodes.
///
/// Only `PipeWire:Interface:Node` objects whose `media.class` is
/// `Stream/Output/Audio` are returned. The application label prefers
/// `application.process.binary` and falls back to `application.name`.
pub fn parse_playback_nodes(json: &str) -> Vec<VrchatAudioNode> {
    let Ok(objects) = serde_json::from_str::<Vec<serde_json::Value>>(json) else {
        return Vec::new();
    };

    objects
        .into_iter()
        .filter_map(parse_playback_node)
        .collect()
}

fn parse_playback_node(object: serde_json::Value) -> Option<VrchatAudioNode> {
    if object.get("type").and_then(serde_json::Value::as_str) != Some("PipeWire:Interface:Node") {
        return None;
    }

    let props = object.pointer("/info/props")?;
    if props.get("media.class").and_then(serde_json::Value::as_str) != Some("Stream/Output/Audio") {
        return None;
    }

    let node_id = u32::try_from(
        object
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .filter(|id| *id <= u64::from(u32::MAX))?,
    )
    .ok()?;

    let client_id = props
        .get("client.id")
        .and_then(json_property_id)
        .unwrap_or(0);
    let name = props
        .get("node.name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let app = props
        .get("application.process.binary")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            props
                .get("application.name")
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or_default()
        .to_owned();

    Some(VrchatAudioNode {
        node_id,
        client_id,
        name,
        app,
    })
}

/// Read a numeric property that `pw-dump` may encode as a number or a string.
fn json_property_id(value: &serde_json::Value) -> Option<u32> {
    if let Some(id) = value.as_u64() {
        return u32::try_from(id).ok();
    }

    value.as_str()?.parse().ok()
}

/// Pick the VRChat playback node.
///
/// Matching is case-insensitive across the application label and node name.
/// An exact `VRChat.exe` application binary wins over name-only matches.
pub fn select_vrchat_node(nodes: &[VrchatAudioNode]) -> Option<&VrchatAudioNode> {
    select_node_for_app(nodes, DEFAULT_APP)
}

/// Pick a node for `app`, preferring an exact application label.
fn select_node_for_app<'a>(nodes: &'a [VrchatAudioNode], app: &str) -> Option<&'a VrchatAudioNode> {
    let binary = format!("{app}.exe");
    let needle = app.to_lowercase();
    let binary_needle = binary.to_lowercase();

    nodes
        .iter()
        .find(|node| node.app.eq_ignore_ascii_case(&binary))
        .or_else(|| nodes.iter().find(|node| node.app.eq_ignore_ascii_case(app)))
        .or_else(|| nodes.iter().find(|node| node_matches(node, &binary_needle)))
        .or_else(|| nodes.iter().find(|node| node_matches(node, &needle)))
}

fn node_matches(node: &VrchatAudioNode, needle: &str) -> bool {
    node.app.to_lowercase().contains(needle) || node.name.to_lowercase().contains(needle)
}

/// Select the configured source: automatic VRChat detection, an exact node
/// id, or an exact node/application name. Explicit sources never fall back.
fn select_source<'a>(
    nodes: &'a [VrchatAudioNode],
    source: &str,
    app: &str,
) -> Option<&'a VrchatAudioNode> {
    if source.eq_ignore_ascii_case(AUTO_SOURCE) {
        select_node_for_app(nodes, app)
    } else if let Ok(node_id) = source.parse::<u32>() {
        nodes.iter().find(|node| node.node_id == node_id)
    } else {
        nodes
            .iter()
            .find(|node| node.name == source || node.app == source)
    }
}

/// PipeWire-backed VRChat application audio input.
#[derive(Debug, Clone)]
pub struct LinuxVrchatInput<R = SystemCommandRunner> {
    runner: R,
    app: String,
}

impl LinuxVrchatInput<SystemCommandRunner> {
    /// Create an input that discovers VRChat through `pw-dump`.
    pub fn new() -> Self {
        Self {
            runner: SystemCommandRunner,
            app: DEFAULT_APP.to_owned(),
        }
    }

    /// Create an input that matches `app` instead of VRChat.
    ///
    /// Integration tests use this with `pw-play`, which can announce itself
    /// with VRChat's application properties.
    #[doc(hidden)]
    pub fn for_test_app(app: impl Into<String>) -> Self {
        Self {
            runner: SystemCommandRunner,
            app: app.into(),
        }
    }
}

impl Default for LinuxVrchatInput<SystemCommandRunner> {
    fn default() -> Self {
        Self::new()
    }
}

impl<R: CommandRunner> LinuxVrchatInput<R> {
    /// Create an input with a custom command runner and the default app.
    pub fn with_runner(runner: R) -> Self {
        Self {
            runner,
            app: DEFAULT_APP.to_owned(),
        }
    }

    /// Create an input with a custom command runner and application selector.
    #[doc(hidden)]
    pub fn with_runner_and_app(runner: R, app: impl Into<String>) -> Self {
        Self {
            runner,
            app: app.into(),
        }
    }

    fn discover(&self) -> Result<Vec<VrchatAudioNode>, StartError> {
        let json = self
            .runner
            .run("pw-dump", &[])
            .map_err(|err| unavailable(format!("pw-dump: {err}")))?;

        Ok(parse_playback_nodes(&json))
    }

    fn selected<'a>(
        &self,
        nodes: &'a [VrchatAudioNode],
        source: &str,
    ) -> Result<&'a VrchatAudioNode, StartError> {
        select_source(nodes, source, &self.app).ok_or_else(|| {
            if source.eq_ignore_ascii_case(AUTO_SOURCE) {
                unavailable(&self.app)
            } else {
                unavailable(source)
            }
        })
    }
}

impl<R: CommandRunner> AudioInput for LinuxVrchatInput<R> {
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError> {
        let nodes = self.discover()?;
        let node = self.selected(&nodes, &cfg.source)?;

        Ok(AudioProbe {
            available: true,
            description: describe_node(node),
        })
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        let nodes = self.discover()?;
        let node = self.selected(&nodes, &cfg.source)?.clone();

        ensure_gst()?;
        let appsrc = build_appsrc()?;
        let capture = PipeWireAppCapture::start(node, appsrc.clone())?;

        Ok(AudioSourceSpec {
            element: appsrc.upcast(),
            volume_db: cfg.volume_db,
            enabled: cfg.enabled,
            name: "vrchat",
            handle: Some(Box::new(capture)),
        })
    }
}

/// Human-readable label for a discovered playback node.
fn describe_node(node: &VrchatAudioNode) -> String {
    if node.app.is_empty() || node.app == node.name {
        node.name.clone()
    } else {
        format!("{} ({})", node.app, node.name)
    }
}

/// Build the live `appsrc` that feeds captured VRChat audio into the pipeline.
fn build_appsrc() -> Result<gst_app::AppSrc, StartError> {
    let element = gst::ElementFactory::make("appsrc")
        .property("name", "vrchat_audio")
        .build()
        .map_err(|err| unavailable(format!("appsrc: {err}")))?;
    let appsrc = element
        .downcast::<gst_app::AppSrc>()
        .map_err(|_| unavailable("appsrc: unexpected element type"))?;

    appsrc.set_is_live(true);
    appsrc.set_format(gst::Format::Time);
    appsrc.set_block(true);
    appsrc.set_caps(Some(
        &gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("rate", SAMPLE_RATE as i32)
            .field("channels", CHANNELS as i32)
            .field("layout", "interleaved")
            .build(),
    ));

    Ok(appsrc)
}

/// One captured block of interleaved F32LE samples.
struct CapturedChunk {
    samples: Vec<u8>,
    frames: u64,
    pts: u64,
}

/// Producer-side state for the capture stream callbacks.
struct CaptureData {
    queue: SyncSender<CapturedChunk>,
    appsrc: gst_app::AppSrc,
    format: spa::param::audio::AudioInfoRaw,
    sample_count: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamStatus {
    Connecting,
    Ready,
    Error,
}

/// Global object snapshot kept by the capture thread's registry listener.
#[derive(Clone)]
struct GlobalEntry {
    kind: pw::types::ObjectType,
    props: HashMap<String, String>,
}

type Globals = Rc<RefCell<HashMap<u32, GlobalEntry>>>;

#[derive(Debug, Clone)]
struct PortRef {
    global_id: u32,
    channel: Option<String>,
    port_id: u32,
}

/// Owns the dedicated PipeWire thread and its GStreamer pusher.
///
/// Dropping the handle asks the capture thread to quit and joins both helper
/// threads. PipeWire objects never leave the capture thread.
pub struct PipeWireAppCapture {
    stop: Option<pw::channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    pusher: Option<Pusher>,
}

impl PipeWireAppCapture {
    /// Create the virtual sink, link `node` into it, and start capturing.
    ///
    /// Returns only after the sink, links, and capture stream exist. Setup
    /// failures and timeouts are reported as [`StartError::AudioUnavailable`].
    pub fn start(
        node: VrchatAudioNode,
        appsrc: gst_app::AppSrc,
    ) -> Result<PipeWireAppCapture, StartError> {
        pw::init();

        let (stop_tx, stop_rx) = pw::channel::channel::<()>();
        let (setup_tx, setup_rx) = mpsc::sync_channel::<Result<(), StartError>>(1);
        let (queue_tx, queue_rx) = mpsc::sync_channel::<CapturedChunk>(QUEUE_CAPACITY);

        let mut pusher = Pusher::spawn(appsrc.clone(), queue_rx, stop_tx.clone())?;
        let thread_stop = stop_tx.clone();
        let thread = match thread::Builder::new()
            .name("vrchat-audio-pw".to_owned())
            .spawn(move || {
                capture_thread(node, appsrc, queue_tx, thread_stop, stop_rx, setup_tx);
            }) {
            Ok(thread) => thread,
            Err(err) => {
                pusher.stop();
                return Err(unavailable(format!(
                    "failed to spawn the PipeWire capture thread: {err}"
                )));
            }
        };

        match setup_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                stop: Some(stop_tx),
                thread: Some(thread),
                pusher: Some(pusher),
            }),
            Ok(Err(err)) => {
                stop_capture(&stop_tx, thread);
                pusher.stop();
                Err(err)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                stop_capture(&stop_tx, thread);
                pusher.stop();
                Err(unavailable(format!(
                    "timed out after {SETUP_TIMEOUT:?} setting up VRChat audio capture"
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                stop_capture(&stop_tx, thread);
                pusher.stop();
                Err(unavailable(
                    "the PipeWire capture thread exited before setup completed",
                ))
            }
        }
    }
}

impl Drop for PipeWireAppCapture {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(mut pusher) = self.pusher.take() {
            pusher.stop();
        }
    }
}

/// Send the stop signal and join the capture thread after a failed start.
fn stop_capture(stop: &pw::channel::Sender<()>, thread: JoinHandle<()>) {
    let _ = stop.send(());
    let _ = thread.join();
}

/// GStreamer pusher that drains captured buffers off the realtime thread.
struct Pusher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Pusher {
    fn spawn(
        appsrc: gst_app::AppSrc,
        queue: Receiver<CapturedChunk>,
        stop: pw::channel::Sender<()>,
    ) -> Result<Self, StartError> {
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = stopped.clone();

        let thread = thread::Builder::new()
            .name("vrchat-audio-push".to_owned())
            .spawn(move || push_loop(appsrc, queue, stop, thread_stopped))
            .map_err(|err| {
                unavailable(format!(
                    "failed to spawn the VRChat audio pusher thread: {err}"
                ))
            })?;

        Ok(Self {
            stop: stopped,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Pusher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Drain captured chunks into the live `appsrc`.
///
/// Buffers that arrive before the recording pipeline reaches PAUSED are
/// dropped on purpose: `appsrc` has `block=true`, so pushing while the engine
/// is still assembling the pipeline would stall this thread.
fn push_loop(
    appsrc: gst_app::AppSrc,
    queue: Receiver<CapturedChunk>,
    stop: pw::channel::Sender<()>,
    stopped: Arc<AtomicBool>,
) {
    let mut failures = 0u32;

    loop {
        match queue.recv_timeout(WAIT_STEP) {
            Ok(chunk) => {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                if appsrc.current_state() < gst::State::Paused {
                    continue;
                }

                let mut buffer = gst::Buffer::from_mut_slice(chunk.samples);
                if let Some(buffer) = buffer.get_mut() {
                    buffer.set_pts(gst::ClockTime::from_nseconds(chunk.pts));
                    buffer.set_duration(gst::ClockTime::from_nseconds(
                        chunk.frames * 1_000_000_000 / u64::from(SAMPLE_RATE),
                    ));
                }

                match appsrc.push_buffer(buffer) {
                    Ok(_) => failures = 0,
                    Err(gst::FlowError::Flushing | gst::FlowError::Eos) => {}
                    Err(_) => {
                        failures += 1;
                        if failures >= 3 {
                            let _ = stop.send(());
                            break;
                        }
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Capture-thread entry point.
fn capture_thread(
    node: VrchatAudioNode,
    appsrc: gst_app::AppSrc,
    queue: SyncSender<CapturedChunk>,
    stop: pw::channel::Sender<()>,
    stop_rx: pw::channel::Receiver<()>,
    setup_tx: SyncSender<Result<(), StartError>>,
) {
    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(mainloop) => mainloop,
        Err(err) => {
            let _ = setup_tx.send(Err(unavailable(format!(
                "failed to create the PipeWire main loop: {err}"
            ))));
            return;
        }
    };

    let _attached = {
        let stop_loop = mainloop.clone();
        stop_rx.attach(mainloop.loop_(), move |_| stop_loop.quit())
    };

    let deadline = Instant::now() + SETUP_TIMEOUT;
    match setup_session(&mainloop, &node, appsrc, queue, stop, deadline) {
        Ok(session) => {
            let _ = setup_tx.send(Ok(()));
            mainloop.run();
            drop(session);
        }
        Err(err) => {
            let _ = setup_tx.send(Err(err));
        }
    }
}

/// Everything the capture thread must keep alive while the main loop runs.
///
/// Field order matters: listeners and proxies drop before the core and
/// registry they were registered on, and the stream listener (which owns the
/// capture queue sender) drops before the pusher is joined.
struct CaptureSession {
    _stream_listener: pw::stream::StreamListener<CaptureData>,
    _stream: pw::stream::StreamRc,
    _link_listeners: Vec<pw::link::LinkListener>,
    _links: Vec<pw::link::Link>,
    _sink_listener: pw::proxy::ProxyListener,
    _sink: pw::node::Node,
    _registry_listener: pw::registry::Listener,
    _registry: pw::registry::RegistryRc,
    _core: pw::core::CoreRc,
}

fn setup_session(
    mainloop: &pw::main_loop::MainLoopRc,
    node: &VrchatAudioNode,
    appsrc: gst_app::AppSrc,
    queue: SyncSender<CapturedChunk>,
    stop: pw::channel::Sender<()>,
    deadline: Instant,
) -> Result<CaptureSession, StartError> {
    let context = pw::context::ContextRc::new(mainloop, None)
        .map_err(|err| unavailable(format!("failed to create the PipeWire context: {err}")))?;
    let core = context
        .connect_rc(None)
        .map_err(|err| unavailable(format!("failed to connect to PipeWire: {err}")))?;
    let registry = core
        .get_registry_rc()
        .map_err(|err| unavailable(format!("failed to get the PipeWire registry: {err}")))?;

    let globals: Globals = Rc::new(RefCell::new(HashMap::new()));
    let registry_listener = {
        let globals = globals.clone();
        let removed_globals = globals.clone();
        let target_node = node.node_id;
        let removed_appsrc = appsrc.clone();
        let removed_stop = stop.clone();

        registry
            .add_listener_local()
            .global(move |global| {
                if !matches!(
                    global.type_,
                    pw::types::ObjectType::Node | pw::types::ObjectType::Port
                ) {
                    return;
                }

                let props = global
                    .props
                    .map(|props| {
                        props
                            .iter()
                            .map(|(key, value)| (key.to_owned(), value.to_owned()))
                            .collect()
                    })
                    .unwrap_or_default();
                globals.borrow_mut().insert(
                    global.id,
                    GlobalEntry {
                        kind: global.type_.clone(),
                        props,
                    },
                );
            })
            .global_remove(move |id| {
                removed_globals.borrow_mut().remove(&id);
                if id == target_node {
                    let _ = removed_appsrc.end_of_stream();
                    let _ = removed_stop.send(());
                }
            })
            .register()
    };

    let sink_props = properties! {
        "factory.name" => "support.null-audio-sink",
        "node.name" => SINK_NODE_NAME,
        "media.class" => "Audio/Sink/Internal",
        "audio.position" => "[ FL, FR ]",
        "node.virtual" => "true",
        "node.description" => "VRC Stream Recorder Capture",
    };
    let sink = core
        .create_object::<pw::node::Node>("adapter", &sink_props)
        .map_err(|err| unavailable(format!("failed to create the virtual sink: {err}")))?;

    let sink_id = Rc::new(Cell::new(0u32));
    let sink_listener = {
        let sink_id = sink_id.clone();
        sink.upcast_ref()
            .add_listener_local()
            .bound(move |id| sink_id.set(id))
            .register()
    };

    wait_for(mainloop, &core, deadline, "the virtual sink", || {
        (sink_id.get() != 0).then_some(sink_id.get())
    })?;
    let sink_id = sink_id.get();

    let sink_inputs = wait_for(mainloop, &core, deadline, "the virtual sink ports", || {
        let ports = node_ports(&globals, sink_id, "in");
        (!ports.is_empty()).then_some(ports)
    })?;

    let output_ports = wait_for(mainloop, &core, deadline, "VRChat's playback ports", || {
        let ports = node_ports(&globals, node.node_id, "out");
        (!ports.is_empty()).then_some(ports)
    })?;

    let port_pairs = match_ports(&output_ports, &sink_inputs);
    if port_pairs.is_empty() {
        return Err(unavailable(
            "VRChat's playback node has no ports matching the virtual sink",
        ));
    }

    let link_errors = Rc::new(RefCell::new(Vec::<String>::new()));
    let mut links = Vec::with_capacity(port_pairs.len());
    let mut link_listeners = Vec::with_capacity(port_pairs.len());
    for (output_port, input_port) in port_pairs {
        let props = properties! {
            "link.output.node" => node.node_id.to_string(),
            "link.output.port" => output_port.to_string(),
            "link.input.node" => sink_id.to_string(),
            "link.input.port" => input_port.to_string(),
        };
        let link = core
            .create_object::<pw::link::Link>("link-factory", &props)
            .map_err(|err| unavailable(format!("failed to link VRChat audio: {err}")))?;

        let errors = link_errors.clone();
        let listener = link
            .add_listener_local()
            .info(move |info| {
                if let pw::link::LinkState::Error(error) = info.state() {
                    errors.borrow_mut().push(error.to_owned());
                }
            })
            .register();
        links.push(link);
        link_listeners.push(listener);
    }

    roundtrip(mainloop, &core, deadline)?;
    if let Some(error) = link_errors.borrow().first() {
        return Err(unavailable(format!("failed to link VRChat audio: {error}")));
    }

    let status = Rc::new(Cell::new(StreamStatus::Connecting));
    let status_error = Rc::new(RefCell::new(None::<String>));
    let stream_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::STREAM_CAPTURE_SINK => "true",
        *pw::keys::NODE_NAME => "vrc-stream-recorder-vrchat",
    };
    let stream =
        pw::stream::StreamRc::new(core.clone(), "vrc-stream-recorder-vrchat", stream_props)
            .map_err(|err| unavailable(format!("failed to create the capture stream: {err}")))?;

    let stream_listener = {
        let status = status.clone();
        let status_error = status_error.clone();
        let state_appsrc = appsrc.clone();
        let state_stop = stop.clone();

        stream
            .add_local_listener_with_user_data(CaptureData {
                queue,
                appsrc,
                format: spa::param::audio::AudioInfoRaw::new(),
                sample_count: 0,
            })
            .param_changed(|_stream, data, id, param| {
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                let Some(param) = param else {
                    return;
                };
                let _ = data.format.parse(param);
            })
            .state_changed(move |_stream, _data, _old, new| match new {
                pw::stream::StreamState::Paused | pw::stream::StreamState::Streaming => {
                    status.set(StreamStatus::Ready);
                }
                pw::stream::StreamState::Error(message) => {
                    *status_error.borrow_mut() = Some(message);
                    status.set(StreamStatus::Error);
                    let _ = state_appsrc.end_of_stream();
                    let _ = state_stop.send(());
                }
                _ => {}
            })
            .process(process_buffer)
            .register()
            .map_err(|err| unavailable(format!("failed to register the capture listener: {err}")))?
    };

    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::F32LE);
    audio_info.set_rate(SAMPLE_RATE);
    audio_info.set_channels(CHANNELS);
    let format_object = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: audio_info.into(),
    };
    let serialized = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(format_object),
    )
    .map_err(|err| unavailable(format!("failed to build the capture format: {err}")))?;
    let serialized = serialized.0.into_inner();
    let pod = spa::pod::Pod::from_bytes(&serialized)
        .ok_or_else(|| unavailable("failed to build the capture format pod"))?;
    let mut params = [pod];

    stream
        .connect(
            spa::utils::Direction::Input,
            Some(sink_id),
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )
        .map_err(|err| unavailable(format!("failed to connect the capture stream: {err}")))?;

    wait_for(
        mainloop,
        &core,
        deadline,
        "the capture stream",
        || match status.get() {
            StreamStatus::Ready => Some(()),
            StreamStatus::Connecting => None,
            StreamStatus::Error => Some(()),
        },
    )?;
    if status.get() == StreamStatus::Error {
        let detail = status_error
            .borrow()
            .clone()
            .unwrap_or_else(|| "unknown PipeWire error".to_owned());
        return Err(unavailable(format!(
            "the capture stream failed to connect: {detail}"
        )));
    }

    Ok(CaptureSession {
        _stream_listener: stream_listener,
        _stream: stream,
        _link_listeners: link_listeners,
        _links: links,
        _sink_listener: sink_listener,
        _sink: sink,
        _registry_listener: registry_listener,
        _registry: registry,
        _core: core,
    })
}

/// Copy one PipeWire buffer into the queue for the GStreamer pusher.
fn process_buffer(stream: &pw::stream::Stream, data: &mut CaptureData) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };

    let mut samples = Vec::new();
    for plane in buffer.datas_mut() {
        let offset = plane.chunk().offset() as usize;
        let size = plane.chunk().size() as usize;
        if size == 0 {
            continue;
        }
        let Some(bytes) = plane.data() else {
            continue;
        };
        let end = offset.saturating_add(size).min(bytes.len());
        if offset < end {
            samples.extend_from_slice(&bytes[offset..end]);
        }
    }

    let channels = if data.format.channels() == 0 {
        CHANNELS
    } else {
        data.format.channels()
    };
    let frame_bytes = channels as usize * BYTES_PER_SAMPLE;
    let frames = samples.len() / frame_bytes;
    if frames == 0 {
        return;
    }

    let rate = if data.format.rate() == 0 {
        SAMPLE_RATE
    } else {
        data.format.rate()
    };
    let pts = data.sample_count * 1_000_000_000 / u64::from(rate);
    data.sample_count += frames as u64;

    if data.appsrc.current_state() < gst::State::Paused {
        return;
    }

    match data.queue.try_send(CapturedChunk {
        samples,
        frames: frames as u64,
        pts,
    }) {
        Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
    }
}

/// Find port globals for `node_id` in `direction` (`in` or `out`).
fn node_ports(globals: &Globals, node_id: u32, direction: &str) -> Vec<PortRef> {
    let mut ports: Vec<PortRef> = globals
        .borrow()
        .iter()
        .filter_map(|(global_id, entry)| {
            if entry.kind != pw::types::ObjectType::Port {
                return None;
            }
            if entry.props.get("node.id")?.parse::<u32>().ok()? != node_id {
                return None;
            }
            if entry.props.get("port.direction").map(String::as_str) != Some(direction) {
                return None;
            }

            Some(PortRef {
                global_id: *global_id,
                channel: entry.props.get("audio.channel").cloned(),
                port_id: entry
                    .props
                    .get("port.id")
                    .and_then(|id| id.parse().ok())
                    .unwrap_or(0),
            })
        })
        .collect();

    ports.sort_by(|left, right| {
        left.port_id
            .cmp(&right.port_id)
            .then_with(|| left.global_id.cmp(&right.global_id))
    });
    ports
}

/// Pair output ports with input ports, preferring matching `audio.channel`.
fn match_ports(outputs: &[PortRef], inputs: &[PortRef]) -> Vec<(u32, u32)> {
    let mut used = vec![false; inputs.len()];
    let mut pairs = Vec::new();

    for output in outputs {
        let by_channel = output.channel.as_ref().and_then(|channel| {
            inputs
                .iter()
                .enumerate()
                .position(|(index, input)| !used[index] && input.channel.as_ref() == Some(channel))
        });
        let index = by_channel.or_else(|| {
            inputs
                .iter()
                .enumerate()
                .position(|(index, _input)| !used[index])
        });

        if let Some(index) = index {
            used[index] = true;
            pairs.push((output.global_id, inputs[index].global_id));
        }
    }

    pairs
}

/// Run the PipeWire loop until a sync roundtrip completes or `deadline` passes.
fn roundtrip(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    deadline: Instant,
) -> Result<(), StartError> {
    let done = Rc::new(Cell::new(false));
    let done_clone = done.clone();
    let pending = core
        .sync(0)
        .map_err(|err| unavailable(format!("PipeWire sync failed: {err}")))?;
    let _listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending {
                done_clone.set(true);
            }
        })
        .register();

    while !done.get() {
        if Instant::now() >= deadline {
            return Err(unavailable("timed out waiting for a PipeWire roundtrip"));
        }
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(WAIT_STEP));
    }

    Ok(())
}

/// Poll `ready` while servicing the PipeWire loop until it yields a value.
fn wait_for<T>(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
    deadline: Instant,
    description: &str,
    mut ready: impl FnMut() -> Option<T>,
) -> Result<T, StartError> {
    loop {
        if let Some(value) = ready() {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(unavailable(format!("timed out waiting for {description}")));
        }
        roundtrip(mainloop, core, deadline)?;
        thread::sleep(Duration::from_millis(5));
    }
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
    use std::sync::Mutex;
    use vrc_platform::PlatformError;

    const FIXTURE: &str = include_str!("../tests/fixtures/pw_dump_audio.json");

    fn node(node_id: u32, name: &str, app: &str) -> VrchatAudioNode {
        VrchatAudioNode {
            node_id,
            client_id: 0,
            name: name.to_owned(),
            app: app.to_owned(),
        }
    }

    fn config(source: &str) -> AudioSourceConfig {
        AudioSourceConfig {
            enabled: true,
            source: source.to_owned(),
            volume_db: 0.0,
        }
    }

    #[derive(Debug, Clone, Default)]
    struct FakeRunner {
        state: Arc<Mutex<FakeState>>,
    }

    #[derive(Debug, Default)]
    struct FakeState {
        stdout: String,
        fail: bool,
        calls: Vec<String>,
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

        fn calls(&self) -> Vec<String> {
            self.state.lock().unwrap().calls.clone()
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, _args: &[&str]) -> Result<String, PlatformError> {
            let mut state = self.state.lock().unwrap();
            state.calls.push(program.to_owned());

            if state.fail {
                Err(PlatformError::Unsupported)
            } else {
                Ok(state.stdout.clone())
            }
        }
    }

    #[test]
    fn parses_vrchat_playback_node() {
        let json = include_str!("../tests/fixtures/pw_dump_audio.json");
        let nodes = parse_playback_nodes(json);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].node_id, 77);
        assert_eq!(nodes[0].client_id, 0);
        assert_eq!(nodes[0].app, "VRChat.exe");
    }

    #[test]
    fn parses_client_id_and_falls_back_to_the_application_name() {
        let json = r#"[
            {
                "id": 12,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Audio",
                        "node.name": "PwPlay",
                        "application.name": "pw-play",
                        "client.id": "9"
                    }
                }
            }
        ]"#;

        let nodes = parse_playback_nodes(json);

        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].client_id, 9);
        assert_eq!(nodes[0].app, "pw-play");
    }

    #[test]
    fn parse_ignores_invalid_json_and_non_playback_nodes() {
        assert!(parse_playback_nodes("not json").is_empty());

        let json = r#"[
            {
                "id": 1,
                "type": "PipeWire:Interface:Node",
                "info": { "props": { "media.class": "Audio/Source" } }
            },
            {
                "id": 2,
                "type": "PipeWire:Interface:Port",
                "info": { "props": { "media.class": "Stream/Output/Audio" } }
            }
        ]"#;

        assert!(parse_playback_nodes(json).is_empty());
    }

    #[test]
    fn selects_vrchat_over_other_apps() {
        let nodes = vec![
            node(1, "Firefox", "firefox"),
            node(2, "VRChat", "VRChat.exe"),
        ];
        assert_eq!(select_vrchat_node(&nodes).unwrap().node_id, 2);
    }

    #[test]
    fn selection_prefers_an_exact_vrchat_binary_over_a_name_match() {
        let nodes = vec![
            node(1, "VRChat", "some-launcher"),
            node(2, "VRChat Stream", "VRChat.exe"),
        ];

        assert_eq!(select_vrchat_node(&nodes).unwrap().node_id, 2);
        assert_eq!(select_vrchat_node(&nodes).unwrap().app, "VRChat.exe");
    }

    #[test]
    fn selection_matches_case_insensitively() {
        let nodes = vec![node(4, "vrCHAT", "VRChat")];

        assert_eq!(select_vrchat_node(&nodes).unwrap().node_id, 4);
    }

    #[test]
    fn no_vrchat_node_means_unavailable() {
        let nodes = vec![node(1, "Firefox", "firefox")];
        assert!(select_vrchat_node(&nodes).is_none());
    }

    #[test]
    fn generic_app_selection_handles_test_apps() {
        let nodes = vec![
            node(7, "pw-play", "Pw-Play"),
            node(8, "VRChat", "VRChat.exe"),
        ];

        assert_eq!(select_node_for_app(&nodes, "pw-play").unwrap().node_id, 7);
        assert!(select_node_for_app(&nodes, "spotify").is_none());
    }

    #[test]
    fn explicit_numeric_source_requires_the_exact_node() {
        let nodes = vec![node(77, "VRChat", "VRChat.exe")];

        assert_eq!(
            select_source(&nodes, "77", DEFAULT_APP)
                .map(|node| node.node_id)
                .unwrap(),
            77
        );
        assert!(select_source(&nodes, "78", DEFAULT_APP).is_none());
    }

    #[test]
    fn explicit_name_source_must_match_exactly() {
        let nodes = vec![node(77, "VRChat", "VRChat.exe")];

        assert!(select_source(&nodes, "VRChat", DEFAULT_APP).is_some());
        assert!(select_source(&nodes, "vrchat", DEFAULT_APP).is_none());
        assert!(select_source(&nodes, "VRChat.exe", DEFAULT_APP).is_some());
    }

    #[test]
    fn probe_runs_pw_dump_and_reports_the_selected_node() {
        let input = LinuxVrchatInput::with_runner(FakeRunner::ok(FIXTURE));

        let probe = input.probe(&config(AUTO_SOURCE)).unwrap();

        assert!(probe.available);
        assert!(probe.description.contains("VRChat"));
        assert_eq!(input.runner.calls(), vec!["pw-dump".to_owned()]);
    }

    #[test]
    fn probe_without_vrchat_is_unavailable() {
        let input = LinuxVrchatInput::with_runner(FakeRunner::ok("[]"));

        let error = input.probe(&config(AUTO_SOURCE)).unwrap_err();

        assert_eq!(error, StartError::AudioUnavailable(DEFAULT_APP.to_owned()));
    }

    #[test]
    fn probe_maps_pw_dump_failures_to_audio_unavailable() {
        let input = LinuxVrchatInput::with_runner(FakeRunner::failing());

        let error = input.probe(&config(AUTO_SOURCE)).unwrap_err();

        assert!(
            matches!(error, StartError::AudioUnavailable(detail) if detail.contains("pw-dump"))
        );
    }

    #[test]
    fn build_src_with_a_missing_explicit_source_is_unavailable() {
        let input = LinuxVrchatInput::with_runner(FakeRunner::ok(FIXTURE));

        let result = input.build_src(&config("999"));
        let error = match result {
            Ok(_) => panic!("build_src unexpectedly succeeded"),
            Err(error) => error,
        };

        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("999")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn test_app_constructor_uses_the_override_without_a_live_server() {
        let input = LinuxVrchatInput::with_runner_and_app(FakeRunner::ok(FIXTURE), "SomeOtherApp");

        let error = input.probe(&config(AUTO_SOURCE)).unwrap_err();

        assert_eq!(
            error,
            StartError::AudioUnavailable("SomeOtherApp".to_owned())
        );
    }

    #[test]
    fn appsrc_is_live_timed_blocking_float_stereo() {
        gst::init().unwrap();
        if gst::ElementFactory::find("appsrc").is_none() {
            eprintln!("skipping: the appsrc plugin is not installed");
            return;
        }

        let appsrc = build_appsrc().unwrap();

        assert!(appsrc.is_live());
        assert!(appsrc.is_block());
        assert_eq!(appsrc.format(), gst::Format::Time);
        let caps = appsrc.caps().unwrap();
        let structure = caps.structure(0).unwrap();
        assert_eq!(structure.get::<&str>("format").unwrap(), "F32LE");
        assert_eq!(structure.get::<i32>("rate").unwrap(), 48_000);
        assert_eq!(structure.get::<i32>("channels").unwrap(), 2);
        assert_eq!(structure.get::<&str>("layout").unwrap(), "interleaved");
    }

    #[test]
    fn capture_handle_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<PipeWireAppCapture>();
    }

    #[test]
    fn port_matching_uses_audio_channels_then_falls_back_by_index() {
        let outputs = vec![
            PortRef {
                global_id: 10,
                channel: Some("FL".to_owned()),
                port_id: 0,
            },
            PortRef {
                global_id: 11,
                channel: Some("FR".to_owned()),
                port_id: 1,
            },
        ];
        let inputs = vec![
            PortRef {
                global_id: 20,
                channel: Some("FR".to_owned()),
                port_id: 0,
            },
            PortRef {
                global_id: 21,
                channel: Some("FL".to_owned()),
                port_id: 1,
            },
        ];
        assert_eq!(match_ports(&outputs, &inputs), vec![(10, 21), (11, 20)]);

        let unlabelled = vec![PortRef {
            global_id: 22,
            channel: None,
            port_id: 0,
        }];
        assert_eq!(match_ports(&outputs, &unlabelled), vec![(10, 22)]);
    }
}

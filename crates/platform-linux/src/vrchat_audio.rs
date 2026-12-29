// SPDX-License-Identifier: GPL-3.0-or-later

//! VRChat application audio capture through a PipeWire virtual sink, plus
//! optional system-wide capture.
//!
//! VRChat plays its audio on a normal PipeWire playback stream. Recording it
//! without also capturing the rest of the desktop needs a private sink: this
//! module creates an internal stereo sink, links VRChat's playback ports into
//! it, and captures the sink monitor through a `pw_stream`. The samples are
//! pushed into a GStreamer `appsrc`, which the recording engine consumes like
//! any other audio source.
//!
//! When [`AudioSourceConfig::system_audio`] is set, VRChat discovery is
//! skipped and the default output monitor is captured through PulseAudio /
//! PipeWire-Pulse (`pulsesrc device="@DEFAULT_MONITOR@"`). That mode does not
//! require a running VRChat or a `pw-dump` playback node. The `source` string
//! stays an application selector and is never treated as a mode marker.
//!
//! Application discovery reads `pw-dump`, so it works before any PipeWire
//! object is created locally. The capture itself owns a dedicated PipeWire
//! thread; none of the low-level PipeWire objects leave that thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError as SetupRecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{
    Receiver as ChunkReceiver, RecvTimeoutError as ChunkRecvTimeoutError, Sender as PoolSender,
    TrySendError as ChunkTrySendError,
};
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

use crate::audio::probe_device;
use crate::video::SystemCommandRunner;

/// Default application selector used by the normal (non-test) constructor.
const DEFAULT_APP: &str = "VRChat";

/// Selector that makes discovery pick the application automatically.
const AUTO_SOURCE: &str = "auto";

/// PulseAudio / PipeWire-Pulse name for the default output monitor.
const SYSTEM_MONITOR_DEVICE: &str = "@DEFAULT_MONITOR@";

/// Sample rate of the capture stream and the `appsrc` caps.
const SAMPLE_RATE: u32 = 48_000;

/// Channel count of the capture stream and the `appsrc` caps.
const CHANNELS: u32 = 2;

/// Bytes per F32LE sample.
const BYTES_PER_SAMPLE: usize = std::mem::size_of::<f32>();

/// Node name of the private sink; also used in diagnostics.
const SINK_NODE_NAME: &str = "vrc-stream-recorder-capture";

/// Maximum latency advertised by the live VRChat `appsrc` (one second).
///
/// `GstAppSrc` otherwise reports its startup latency as both min and max,
/// which is zero here. Mixing that with PulseAudio's 10–200 ms source makes
/// `audiomixer` reject the latency intersection and stall the recording.
const APPSRC_MAX_LATENCY_NS: i64 = 1_000_000_000;

/// Upper bound for creating and connecting the capture session.
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum time the caller waits for the capture thread's setup result.
const START_TIMEOUT: Duration = Duration::from_secs(6);

/// How long one setup loop iteration blocks while waiting for PipeWire.
const WAIT_STEP: Duration = Duration::from_millis(20);

/// Buffers kept between the realtime callback and the GStreamer pusher.
const QUEUE_CAPACITY: usize = 64;

/// Preallocated buffers shared by the realtime callback and the pusher.
///
/// Keeping one spare buffer per queue slot means a queue that fills up does
/// not immediately exhaust the pool: the callback drops instead of allocating.
const BUFFER_POOL_CAPACITY: usize = QUEUE_CAPACITY;

/// Capacity of a pooled buffer in bytes.
///
/// 64 KiB holds 8192 stereo F32 frames, the usual PipeWire maximum quantum.
/// A larger buffer is dropped and counted instead of reallocating on the
/// realtime thread.
const MAX_CAPTURE_BYTES: usize = 64 * 1024;

/// Maximum time Drop waits for the PipeWire capture thread.
///
/// libpipewire can wedge inside `mainloop.run()` or during teardown; joining
/// without a bound would freeze Stop/Quit on the UI thread.
const CAPTURE_STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum time Drop waits for the GStreamer pusher thread.
const PUSHER_STOP_TIMEOUT: Duration = Duration::from_secs(2);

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
    parse_playback_nodes_or_error(json).unwrap_or_default()
}

/// Fallible parser used by discovery so a corrupt `pw-dump` is distinguishable
/// from a valid dump that simply has no matching playback node.
fn parse_playback_nodes_or_error(json: &str) -> Result<Vec<VrchatAudioNode>, serde_json::Error> {
    let objects: Vec<serde_json::Value> = serde_json::from_str(json)?;

    Ok(objects
        .into_iter()
        .filter_map(parse_playback_node)
        .collect())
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

        parse_playback_nodes_or_error(&json)
            .map_err(|err| unavailable(format!("pw-dump returned invalid JSON: {err}")))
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
        if cfg.system_audio {
            return probe_system_audio();
        }

        let nodes = self.discover()?;
        let node = self.selected(&nodes, &cfg.source)?;

        Ok(AudioProbe {
            available: true,
            description: describe_node(node),
        })
    }

    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError> {
        if cfg.system_audio {
            return Ok(AudioSourceSpec {
                element: build_system_source()?,
                volume_db: cfg.volume_db,
                enabled: cfg.enabled,
                name: "system",
                handle: None,
            });
        }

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

/// Capture the default output monitor without looking for a VRChat node.
fn probe_system_audio() -> Result<AudioProbe, StartError> {
    probe_device(Some(SYSTEM_MONITOR_DEVICE)).map_err(system_probe_error)?;

    Ok(AudioProbe {
        available: true,
        description: "system audio output".to_owned(),
    })
}

/// Prefix a failed system-monitor probe with the selected source.
fn system_probe_error(err: StartError) -> StartError {
    match err {
        StartError::AudioUnavailable(detail) => {
            unavailable(format!("system audio output: {detail}"))
        }
        other => other,
    }
}

/// Build the PulseAudio / PipeWire-Pulse capture of the default monitor.
fn build_system_source() -> Result<gst::Element, StartError> {
    ensure_gst()?;
    gst::ElementFactory::make("pulsesrc")
        .property("device", SYSTEM_MONITOR_DEVICE)
        .build()
        .map_err(|err| unavailable(format!("pulsesrc: {err}")))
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
    appsrc.set_min_latency(0);
    appsrc.set_max_latency(APPSRC_MAX_LATENCY_NS);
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

/// Producer-side state for the realtime capture callback.
///
/// The callback runs on PipeWire's realtime thread, so this type deliberately
/// contains no GStreamer object: querying `appsrc.current_state()` would take
/// the GObject lock and a blocking send would park the audio thread. Buffers
/// come from a prefilled pool and travel over a lock-free bounded channel; the
/// pusher owns the `appsrc` and all state checks.
struct CaptureData {
    queue: crossbeam_channel::Sender<CapturedChunk>,
    pool: ChunkReceiver<Vec<u8>>,
    pool_return: PoolSender<Vec<u8>>,
    ready: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    format: spa::param::audio::AudioInfoRaw,
    sample_count: u64,
}

impl CaptureData {
    /// Copy one block into a pooled buffer and queue it, or drop it.
    ///
    /// Only `fill` touches the sample memory, and it runs before the send, so
    /// the realtime path performs one memcpy plus non-blocking channel
    /// operations. Pool exhaustion, a full queue, and a not-yet-ready pipeline
    /// all drop the block and bump the diagnostic counter.
    fn try_enqueue(&mut self, len: usize, frames: u64, pts: u64, fill: impl FnOnce(&mut [u8])) {
        if len == 0 {
            return;
        }
        if !self.ready.load(Ordering::Acquire) {
            self.note_drop();
            return;
        }

        let Ok(mut samples) = self.pool.try_recv() else {
            // The pusher has not returned a buffer yet: drop instead of
            // allocating on the realtime thread.
            self.note_drop();
            return;
        };

        if len > samples.capacity() {
            self.note_drop();
            let _ = self.pool_return.try_send(samples);
            return;
        }

        samples.resize(len, 0);
        fill(&mut samples);

        let chunk = CapturedChunk {
            samples,
            frames,
            pts,
        };
        if let Err(error) = self.queue.try_send(chunk) {
            let chunk = match error {
                ChunkTrySendError::Full(chunk) | ChunkTrySendError::Disconnected(chunk) => chunk,
            };
            let _ = self.pool_return.try_send(chunk.samples);
            self.note_drop();
        }
    }

    fn note_drop(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }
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

#[derive(Default)]
struct FailureState {
    failed: bool,
    detail: Option<String>,
}

/// Posts a fatal capture error, ends the `appsrc` stream, and stops the loop.
///
/// Clones share one failure state, so the first failure wins and every later
/// signal is ignored. The GStreamer error message is what makes the recording
/// engine surface the loss as an error; EOS alone is not treated as a loss by
/// the controller.
#[derive(Clone)]
struct CaptureFailure {
    state: Arc<Mutex<FailureState>>,
    shutdown: Arc<AtomicBool>,
    appsrc: gst_app::AppSrc,
    stop: pw::channel::Sender<()>,
}

impl CaptureFailure {
    fn new(
        appsrc: gst_app::AppSrc,
        stop: pw::channel::Sender<()>,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(FailureState::default())),
            shutdown,
            appsrc,
            stop,
        }
    }

    fn fail(&self, detail: impl Into<String>) {
        if self.shutdown.load(Ordering::Acquire) {
            return;
        }

        let detail = detail.into();
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.failed {
                return;
            }
            state.failed = true;
            state.detail = Some(detail.clone());
        }

        let _ = self
            .appsrc
            .post_message(gst::message::Error::new(gst::LibraryError::Failed, &detail));
        let _ = self.appsrc.end_of_stream();
        let _ = self.stop.send(());
    }

    fn failed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .failed
    }

    fn error(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .detail
            .clone()
    }
}

/// Owns the dedicated PipeWire thread and its GStreamer pusher.
///
/// Dropping the handle asks the capture thread to quit and joins both helper
/// threads. Tear the recording pipeline down before dropping the handle so
/// the final buffers are flushed; `Drop` ends the `appsrc` stream before
/// joining, so a live pipeline cannot leave the pusher blocked indefinitely.
/// PipeWire objects never leave the capture thread.
pub struct PipeWireAppCapture {
    stop: Option<pw::channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    pusher: Option<Pusher>,
    shutdown: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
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
        ensure_gst()?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let (stop_tx, stop_rx) = pw::channel::channel::<()>();
        let (setup_tx, setup_rx) = mpsc::sync_channel::<Result<(), StartError>>(1);
        let (queue_tx, queue_rx) = crossbeam_channel::bounded::<CapturedChunk>(QUEUE_CAPACITY);
        let (pool_tx, pool_rx) = buffer_pool();
        let failure = CaptureFailure::new(appsrc.clone(), stop_tx.clone(), Arc::clone(&shutdown));

        let mut pusher = Pusher::spawn(
            appsrc,
            queue_rx,
            pool_tx.clone(),
            Arc::clone(&ready),
            failure.clone(),
        )?;
        let thread_dropped = Arc::clone(&dropped);
        let thread = match thread::Builder::new()
            .name("vrchat-audio-pw".to_owned())
            .spawn(move || {
                capture_thread(
                    node,
                    queue_tx,
                    pool_rx,
                    pool_tx,
                    ready,
                    thread_dropped,
                    failure,
                    stop_rx,
                    setup_tx,
                );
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
                shutdown,
                dropped,
            }),
            Ok(Err(err)) => {
                shutdown.store(true, Ordering::Release);
                pusher.stop();
                stop_capture(&stop_tx, thread);
                Err(err)
            }
            Err(SetupRecvTimeoutError::Timeout) => {
                shutdown.store(true, Ordering::Release);
                pusher.stop();
                stop_capture(&stop_tx, thread);
                Err(unavailable(format!(
                    "timed out after {START_TIMEOUT:?} setting up VRChat audio capture"
                )))
            }
            Err(SetupRecvTimeoutError::Disconnected) => {
                shutdown.store(true, Ordering::Release);
                pusher.stop();
                stop_capture(&stop_tx, thread);
                Err(unavailable(
                    "the PipeWire capture thread exited before setup completed",
                ))
            }
        }
    }
}

impl Drop for PipeWireAppCapture {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);

        if let Some(mut pusher) = self.pusher.take() {
            // end_of_stream() broadcasts the appsrc queue condition, so a
            // pusher blocked in push_buffer() returns EOS before we join it.
            pusher.begin_shutdown();
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            join_bounded(thread, CAPTURE_STOP_TIMEOUT, "VRChat audio capture");
        }
        if let Some(mut pusher) = self.pusher.take() {
            pusher.stop();
        }

        let dropped = self.dropped.load(Ordering::Relaxed);
        if dropped > 0 {
            log::debug!("VRChat audio capture dropped {dropped} buffer(s)");
        }
    }
}

/// Send the stop signal and wait a bounded time for the capture thread.
fn stop_capture(stop: &pw::channel::Sender<()>, thread: JoinHandle<()>) {
    let _ = stop.send(());
    join_bounded(thread, CAPTURE_STOP_TIMEOUT, "VRChat audio capture");
}

/// Wait up to `timeout` for `handle`, then detach instead of blocking.
///
/// Returns `true` when the thread finished and was joined. A detached thread
/// is logged: libpipewire provides no cooperative cancellation, so a hard
/// limitation remains, but shutdown stays responsive.
fn join_bounded(handle: JoinHandle<()>, timeout: Duration, description: &str) -> bool {
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }

    if handle.is_finished() {
        let _ = handle.join();
        true
    } else {
        log::warn!(
            "{description} did not stop within {timeout:?}; detaching it to keep shutdown responsive"
        );
        false
    }
}

/// Create the prefilled buffer pool shared by the realtime callback and pusher.
fn buffer_pool() -> (PoolSender<Vec<u8>>, ChunkReceiver<Vec<u8>>) {
    let (pool_tx, pool_rx) = crossbeam_channel::bounded(BUFFER_POOL_CAPACITY);
    for _ in 0..BUFFER_POOL_CAPACITY {
        pool_tx
            .try_send(Vec::with_capacity(MAX_CAPTURE_BYTES))
            .expect("a fresh pool channel has room for every buffer");
    }
    (pool_tx, pool_rx)
}

/// GStreamer pusher that drains captured buffers off the realtime thread.
struct Pusher {
    appsrc: gst_app::AppSrc,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Pusher {
    fn spawn(
        appsrc: gst_app::AppSrc,
        queue: ChunkReceiver<CapturedChunk>,
        pool_return: PoolSender<Vec<u8>>,
        ready: Arc<AtomicBool>,
        failure: CaptureFailure,
    ) -> Result<Self, StartError> {
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = stopped.clone();
        let thread_appsrc = appsrc.clone();
        let thread_ready = Arc::clone(&ready);

        let thread = thread::Builder::new()
            .name("vrchat-audio-push".to_owned())
            .spawn(move || {
                push_loop(
                    thread_appsrc,
                    queue,
                    pool_return,
                    failure,
                    thread_stopped,
                    thread_ready,
                )
            })
            .map_err(|err| {
                unavailable(format!(
                    "failed to spawn the VRChat audio pusher thread: {err}"
                ))
            })?;

        Ok(Self {
            appsrc,
            stop: stopped,
            ready,
            thread: Some(thread),
        })
    }

    /// Mark the pusher as stopping and unblock a pending `push_buffer`.
    fn begin_shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.ready.store(false, Ordering::Release);
        let _ = self.appsrc.end_of_stream();
    }

    fn stop(&mut self) {
        self.begin_shutdown();
        if let Some(thread) = self.thread.take() {
            join_bounded(thread, PUSHER_STOP_TIMEOUT, "VRChat audio pusher");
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
/// This is the non-realtime owner of the `appsrc`: it checks the pipeline
/// state, publishes the resulting readiness flag for the capture callback, and
/// returns every pooled buffer after copying it into a GStreamer buffer.
///
/// Buffers that arrive before the recording pipeline reaches PAUSED are
/// dropped on purpose: `appsrc` has `block=true`, so pushing while the engine
/// is still assembling the pipeline would stall this thread. PTS is rebased
/// to the first buffer actually pushed so the capture-to-pipeline startup
/// delay does not become a constant audio offset.
fn push_loop(
    appsrc: gst_app::AppSrc,
    queue: ChunkReceiver<CapturedChunk>,
    pool_return: PoolSender<Vec<u8>>,
    failure: CaptureFailure,
    stopped: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
) {
    let mut failures = 0u32;
    let mut base_pts = None;
    let mut pipeline_ready = false;

    loop {
        if stopped.load(Ordering::Acquire) {
            break;
        }

        let now_ready = appsrc.current_state() >= gst::State::Paused;
        if now_ready != pipeline_ready {
            pipeline_ready = now_ready;
            ready.store(now_ready, Ordering::Release);
        }

        match queue.recv_timeout(WAIT_STEP) {
            Ok(chunk) => {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                if !pipeline_ready {
                    let _ = pool_return.try_send(chunk.samples);
                    continue;
                }

                // Copy into a fresh GstBuffer so the pooled Vec can go back
                // to the realtime producer. The copy happens here, never on
                // the PipeWire thread.
                let Some(mut buffer) = copy_to_gst_buffer(&chunk.samples) else {
                    failure.fail("failed to allocate a GStreamer audio buffer");
                    break;
                };
                if let Some(buffer) = buffer.get_mut() {
                    buffer.set_pts(gst::ClockTime::from_nseconds(rebase_pts(
                        chunk.pts,
                        &mut base_pts,
                    )));
                    buffer.set_duration(gst::ClockTime::from_nseconds(
                        chunk.frames * 1_000_000_000 / u64::from(SAMPLE_RATE),
                    ));
                }
                let _ = pool_return.try_send(chunk.samples);

                match appsrc.push_buffer(buffer) {
                    Ok(_) => failures = 0,
                    Err(gst::FlowError::Flushing) => {}
                    Err(gst::FlowError::Eos) => break,
                    Err(error) => {
                        failures += 1;
                        if failures >= 3 {
                            failure.fail(format!("failed to push VRChat audio: {error}"));
                            break;
                        }
                    }
                }
            }
            Err(ChunkRecvTimeoutError::Timeout) => {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
            }
            Err(ChunkRecvTimeoutError::Disconnected) => {
                if !stopped.load(Ordering::Acquire) {
                    failure.fail("the PipeWire capture thread stopped unexpectedly");
                }
                break;
            }
        }
    }

    ready.store(false, Ordering::Release);
}

/// Rebase a captured PTS to the first buffer that actually reaches GStreamer.
fn rebase_pts(pts: u64, base: &mut Option<u64>) -> u64 {
    let base = *base.get_or_insert(pts);
    pts.saturating_sub(base)
}

/// Copy a pooled block into a writable GStreamer buffer.
///
/// Runs on the pusher thread. The copy is intentional: the pooled `Vec` must
/// remain available to the realtime producer.
fn copy_to_gst_buffer(samples: &[u8]) -> Option<gst::Buffer> {
    let mut buffer = gst::Buffer::with_size(samples.len()).ok()?;
    {
        let buffer = buffer.get_mut()?;
        let mut map = buffer.map_writable().ok()?;
        map.copy_from_slice(samples);
    }
    Some(buffer)
}

/// Capture-thread entry point.
#[allow(clippy::too_many_arguments)]
fn capture_thread(
    node: VrchatAudioNode,
    queue: crossbeam_channel::Sender<CapturedChunk>,
    pool: ChunkReceiver<Vec<u8>>,
    pool_return: PoolSender<Vec<u8>>,
    ready: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    failure: CaptureFailure,
    stop_rx: pw::channel::Receiver<()>,
    setup_tx: mpsc::SyncSender<Result<(), StartError>>,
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

    let data = CaptureData {
        queue,
        pool,
        pool_return,
        ready,
        dropped,
        format: spa::param::audio::AudioInfoRaw::new(),
        sample_count: 0,
    };

    let deadline = Instant::now() + SETUP_TIMEOUT;
    match setup_session(&mainloop, &node, data, &failure, deadline) {
        Ok(session) => {
            if failure.failed() {
                let detail = failure
                    .error()
                    .unwrap_or_else(|| "unknown PipeWire failure".to_owned());
                let _ = setup_tx.send(Err(unavailable(format!(
                    "VRChat audio capture was lost during setup: {detail}"
                ))));
                drop(session);
                return;
            }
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
    _link_removed_listeners: Vec<pw::proxy::ProxyListener>,
    _links: Vec<pw::link::Link>,
    _sink_listener: pw::proxy::ProxyListener,
    _sink: pw::node::Node,
    _registry_listener: pw::registry::Listener,
    _registry: pw::registry::RegistryRc,
    _core_listener: pw::core::Listener,
    _core: pw::core::CoreRc,
}

fn setup_session(
    mainloop: &pw::main_loop::MainLoopRc,
    node: &VrchatAudioNode,
    data: CaptureData,
    failure: &CaptureFailure,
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
        let removed_failure = failure.clone();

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
                    removed_failure.fail("VRChat's playback node disappeared");
                }
            })
            .register()
    };

    let core_listener = {
        let failure = failure.clone();
        core.add_listener_local()
            .error(move |id, _seq, result, message| {
                if id == pw::core::PW_ID_CORE {
                    failure.fail(format!(
                        "the PipeWire core reported an error ({result}): {message}"
                    ));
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

    wait_for(
        mainloop,
        &core,
        deadline,
        failure,
        "the virtual sink",
        || (sink_id.get() != 0).then_some(sink_id.get()),
    )?;
    let sink_id = sink_id.get();

    let sink_inputs = wait_for(
        mainloop,
        &core,
        deadline,
        failure,
        "the virtual sink ports",
        || {
            let ports = node_ports(&globals, sink_id, "in");
            (!ports.is_empty()).then_some(ports)
        },
    )?;

    let output_ports = wait_for(
        mainloop,
        &core,
        deadline,
        failure,
        "VRChat's playback ports",
        || {
            let ports = node_ports(&globals, node.node_id, "out");
            (!ports.is_empty()).then_some(ports)
        },
    )?;

    let port_pairs = match_ports(&output_ports, &sink_inputs);
    if port_pairs.is_empty() {
        return Err(unavailable(
            "VRChat's playback node has no ports matching the virtual sink",
        ));
    }

    let mut links = Vec::with_capacity(port_pairs.len());
    let mut link_listeners = Vec::with_capacity(port_pairs.len());
    let mut link_removed_listeners = Vec::with_capacity(port_pairs.len());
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

        let info_failure = failure.clone();
        let listener = link
            .add_listener_local()
            .info(move |info| {
                if let pw::link::LinkState::Error(error) = info.state() {
                    info_failure.fail(format!("VRChat audio link error: {error}"));
                }
            })
            .register();
        let removed_failure = failure.clone();
        let removed_listener = link
            .upcast_ref()
            .add_listener_local()
            .removed(move || removed_failure.fail("a VRChat audio link was removed"))
            .register();
        links.push(link);
        link_listeners.push(listener);
        link_removed_listeners.push(removed_listener);
    }

    roundtrip(mainloop, &core, deadline)?;
    if let Some(error) = capture_failure_error(failure) {
        return Err(error);
    }

    let status = Rc::new(Cell::new(StreamStatus::Connecting));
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
        let was_ready = Rc::new(Cell::new(false));
        let state_failure = failure.clone();

        stream
            .add_local_listener_with_user_data(data)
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
                    was_ready.set(true);
                }
                pw::stream::StreamState::Unconnected => {
                    if was_ready.get() {
                        status.set(StreamStatus::Error);
                        state_failure.fail("the PipeWire capture stream disconnected");
                    }
                }
                pw::stream::StreamState::Error(message) => {
                    status.set(StreamStatus::Error);
                    state_failure.fail(format!("the capture stream failed: {message}"));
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
        failure,
        "the capture stream",
        || match status.get() {
            StreamStatus::Ready => Some(()),
            StreamStatus::Connecting => None,
            StreamStatus::Error => Some(()),
        },
    )?;
    if let Some(error) = capture_failure_error(failure) {
        return Err(error);
    }
    if status.get() == StreamStatus::Error {
        return Err(unavailable("the capture stream failed to connect"));
    }

    Ok(CaptureSession {
        _stream_listener: stream_listener,
        _stream: stream,
        _link_listeners: link_listeners,
        _link_removed_listeners: link_removed_listeners,
        _links: links,
        _sink_listener: sink_listener,
        _sink: sink,
        _registry_listener: registry_listener,
        _registry: registry,
        _core_listener: core_listener,
        _core: core,
    })
}

/// Copy one PipeWire buffer into the pool for the GStreamer pusher.
///
/// Runs on PipeWire's realtime thread: no allocation, no GObject access, and
/// no blocking locks. The only work beyond walking the plane metadata is the
/// single memcpy inside [`CaptureData::try_enqueue`].
fn process_buffer(stream: &pw::stream::Stream, data: &mut CaptureData) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };

    let mut total = 0usize;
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
            total += end - offset;
        }
    }

    let channels = if data.format.channels() == 0 {
        CHANNELS
    } else {
        data.format.channels()
    };
    let frame_bytes = channels as usize * BYTES_PER_SAMPLE;
    let frames = total / frame_bytes;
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

    data.try_enqueue(total, frames as u64, pts, |samples| {
        let mut written = 0usize;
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
                let len = (end - offset).min(samples.len() - written);
                samples[written..written + len].copy_from_slice(&bytes[offset..end]);
                written += len;
            }
        }
    });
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

/// Pair output ports with input ports without stealing a channel match.
///
/// A first pass reserves every exact `audio.channel` match. Only then are the
/// remaining ports paired by index. A naive one-pass fallback would let an
/// unlabelled output grab FL before the labelled FL output is considered,
/// swapping or misrouting stereo channels.
fn match_ports(outputs: &[PortRef], inputs: &[PortRef]) -> Vec<(u32, u32)> {
    let mut used = vec![false; inputs.len()];
    let mut pairs = Vec::new();
    let mut unmatched = Vec::new();

    for output in outputs {
        let by_channel = output.channel.as_ref().and_then(|channel| {
            inputs
                .iter()
                .enumerate()
                .position(|(index, input)| !used[index] && input.channel.as_ref() == Some(channel))
        });

        if let Some(index) = by_channel {
            used[index] = true;
            pairs.push((output.global_id, inputs[index].global_id));
        } else {
            unmatched.push(output);
        }
    }

    for output in unmatched {
        let index = inputs
            .iter()
            .enumerate()
            .position(|(index, _input)| !used[index]);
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
    failure: &CaptureFailure,
    description: &str,
    mut ready: impl FnMut() -> Option<T>,
) -> Result<T, StartError> {
    loop {
        if let Some(error) = capture_failure_error(failure) {
            return Err(error);
        }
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

/// Turn the first recorded capture failure into a start error.
fn capture_failure_error(failure: &CaptureFailure) -> Option<StartError> {
    if !failure.failed() {
        return None;
    }

    let detail = failure
        .error()
        .unwrap_or_else(|| "unknown PipeWire failure".to_owned());
    Some(unavailable(format!(
        "VRChat audio capture failed: {detail}"
    )))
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
        config_with_mode(source, false)
    }

    fn config_with_mode(source: &str, system_audio: bool) -> AudioSourceConfig {
        AudioSourceConfig {
            enabled: true,
            source: source.to_owned(),
            volume_db: 0.0,
            system_audio,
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
        timeout: bool,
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

        fn timing_out() -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeState {
                    timeout: true,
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

            if state.timeout {
                Err(PlatformError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out after 5s",
                )))
            } else if state.fail {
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
    fn parses_numeric_client_id() {
        let json = r#"[
            {
                "id": 12,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Audio",
                        "node.name": "VRChat",
                        "application.process.binary": "VRChat.exe",
                        "client.id": 9
                    }
                }
            }
        ]"#;

        let nodes = parse_playback_nodes(json);

        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].client_id, 9);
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
    fn probe_maps_a_pw_dump_timeout_to_audio_unavailable() {
        let input = LinuxVrchatInput::with_runner(FakeRunner::timing_out());

        let error = input.probe(&config(AUTO_SOURCE)).unwrap_err();

        assert!(
            matches!(&error, StartError::AudioUnavailable(detail)
                if detail.contains("pw-dump") && detail.contains("timed out")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn probe_with_invalid_pw_dump_reports_the_parse_error() {
        let input = LinuxVrchatInput::with_runner(FakeRunner::ok("not json"));

        let error = input.probe(&config(AUTO_SOURCE)).unwrap_err();

        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("invalid JSON")),
            "unexpected error: {error:?}"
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
        assert_eq!(appsrc.min_latency(), 0);
        assert_eq!(appsrc.max_latency(), APPSRC_MAX_LATENCY_NS);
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
    fn capture_failure_is_idempotent_and_ignores_shutdown() {
        gst::init().unwrap();
        if gst::ElementFactory::find("appsrc").is_none() {
            eprintln!("skipping: the appsrc plugin is not installed");
            return;
        }

        let appsrc = build_appsrc().unwrap();
        let (stop, _stop_rx) = pw::channel::channel::<()>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let failure = CaptureFailure::new(appsrc.clone(), stop, shutdown);

        assert!(!failure.failed());
        failure.fail("first failure");
        failure.fail("second failure");

        assert!(failure.failed());
        assert_eq!(failure.error().as_deref(), Some("first failure"));
        assert!(capture_failure_error(&failure).is_some());

        let (stopped_tx, _stopped_rx) = pw::channel::channel::<()>();
        let already_shutdown =
            CaptureFailure::new(appsrc, stopped_tx, Arc::new(AtomicBool::new(true)));
        already_shutdown.fail("must be ignored");
        assert!(!already_shutdown.failed());
        assert!(already_shutdown.error().is_none());
    }

    #[test]
    fn capture_failure_posts_a_gstreamer_error() {
        gst::init().unwrap();
        if gst::ElementFactory::find("appsrc").is_none()
            || gst::ElementFactory::find("fakesink").is_none()
        {
            eprintln!("skipping: appsrc/fakesink are not installed");
            return;
        }

        let appsrc = build_appsrc().unwrap();
        let (stop, _stop_rx) = pw::channel::channel::<()>();
        let failure = CaptureFailure::new(appsrc.clone(), stop, Arc::new(AtomicBool::new(false)));
        let element: gst::Element = appsrc.upcast();
        let sink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .unwrap();
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([&element, &sink]).unwrap();
        gst::Element::link_many([&element, &sink]).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let _ = pipeline.state(gst::ClockTime::from_mseconds(200));

        failure.fail("VRChat audio test failure");

        let bus = pipeline.bus().unwrap();
        let message =
            bus.timed_pop_filtered(gst::ClockTime::from_seconds(2), &[gst::MessageType::Error]);
        let detail = message.and_then(|message| match message.view() {
            gst::MessageView::Error(error) => Some(error.error().message().to_string()),
            _ => None,
        });

        let _ = pipeline.set_state(gst::State::Null);

        assert_eq!(detail.as_deref(), Some("VRChat audio test failure"));
    }

    #[test]
    fn system_mode_probe_skips_pw_dump() {
        let input = LinuxVrchatInput::with_runner(FakeRunner::failing());

        let result = input.probe(&config_with_mode("custom-app", true));

        assert!(
            input.runner.calls().is_empty(),
            "system mode must not discover VRChat nodes: {:?}",
            input.runner.calls()
        );
        match result {
            Ok(probe) => assert!(probe.available),
            Err(StartError::AudioUnavailable(detail)) => {
                assert!(
                    detail.contains("system audio output"),
                    "unexpected detail: {detail}"
                );
            }
            Err(other) => panic!("unexpected probe error: {other:?}"),
        }
    }

    #[test]
    fn system_mode_builds_the_default_monitor_source() {
        gst::init().unwrap();
        if gst::ElementFactory::find("pulsesrc").is_none() {
            eprintln!("skipping: pulsesrc is not installed");
            return;
        }

        let input = LinuxVrchatInput::with_runner(FakeRunner::failing());
        let spec = input
            .build_src(&config_with_mode("custom-app", true))
            .unwrap();

        assert_eq!(spec.element.factory().unwrap().name(), "pulsesrc");
        assert_eq!(
            spec.element.property::<String>("device"),
            "@DEFAULT_MONITOR@"
        );
        assert_eq!(spec.name, "system");
        assert!(spec.handle.is_none());
        assert!(
            input.runner.calls().is_empty(),
            "system mode must not discover VRChat nodes"
        );
    }

    #[test]
    fn system_probe_error_keeps_the_original_detail() {
        let error = system_probe_error(unavailable("pulsesrc: no server"));

        assert_eq!(
            error,
            StartError::AudioUnavailable("system audio output: pulsesrc: no server".to_owned())
        );
    }

    #[test]
    fn app_only_source_named_system_still_discovers_pw_dump() {
        let input = LinuxVrchatInput::with_runner(FakeRunner::failing());

        let error = input.probe(&config("system")).unwrap_err();

        assert_eq!(
            input.runner.calls(),
            vec!["pw-dump".to_owned()],
            "the source string must not select system-wide capture"
        );
        assert!(
            matches!(&error, StartError::AudioUnavailable(detail) if detail.contains("pw-dump")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn rebase_pts_subtracts_the_first_pushed_pts() {
        let mut base = None;

        assert_eq!(rebase_pts(500_000_000, &mut base), 0);
        assert_eq!(base, Some(500_000_000));
        assert_eq!(rebase_pts(520_833_333, &mut base), 20_833_333);
        assert_eq!(rebase_pts(541_666_666, &mut base), 41_666_666);
    }

    #[test]
    fn bounded_join_collects_a_finished_thread() {
        let handle = thread::spawn(|| thread::sleep(Duration::from_millis(1)));

        assert!(join_bounded(handle, Duration::from_secs(1), "test thread"));
    }

    #[test]
    fn bounded_join_detaches_a_wedged_thread_without_blocking() {
        let handle = thread::spawn(|| thread::sleep(Duration::from_secs(5)));
        let started = Instant::now();

        let joined = join_bounded(handle, Duration::from_millis(50), "wedged test thread");

        assert!(!joined);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "bounded join blocked for {:?}",
            started.elapsed()
        );
    }

    struct CaptureHarness {
        data: CaptureData,
        queue: ChunkReceiver<CapturedChunk>,
    }

    fn capture_harness(
        pool_buffers: usize,
        queue_capacity: usize,
        ready: bool,
        buffer_capacity: usize,
    ) -> CaptureHarness {
        let (queue_tx, queue_rx) = crossbeam_channel::bounded(queue_capacity);
        let (pool_tx, pool_rx) = crossbeam_channel::bounded(pool_buffers.max(1));
        for _ in 0..pool_buffers {
            pool_tx
                .try_send(Vec::with_capacity(buffer_capacity))
                .unwrap();
        }
        let dropped = Arc::new(AtomicU64::new(0));

        CaptureHarness {
            data: CaptureData {
                queue: queue_tx,
                pool: pool_rx,
                pool_return: pool_tx,
                ready: Arc::new(AtomicBool::new(ready)),
                dropped,
                format: spa::param::audio::AudioInfoRaw::new(),
                sample_count: 0,
            },
            queue: queue_rx,
        }
    }

    #[test]
    fn realtime_enqueue_uses_a_preallocated_buffer() {
        let mut harness = capture_harness(1, 2, true, 16);

        harness.data.try_enqueue(4, 2, 100, |samples| {
            samples.copy_from_slice(b"abcd");
        });

        let chunk = harness.queue.try_recv().unwrap();
        assert_eq!(chunk.samples, b"abcd");
        assert_eq!(chunk.samples.capacity(), 16, "buffer was reallocated");
        assert_eq!(chunk.frames, 2);
        assert_eq!(chunk.pts, 100);
        assert_eq!(harness.data.dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn realtime_enqueue_drops_when_the_pool_is_exhausted() {
        let mut harness = capture_harness(1, 1, true, 16);

        harness.data.try_enqueue(4, 2, 0, |samples| samples.fill(1));
        harness.data.try_enqueue(4, 2, 0, |samples| samples.fill(2));

        assert_eq!(harness.data.dropped.load(Ordering::Relaxed), 1);
        assert_eq!(harness.queue.len(), 1);
        assert_eq!(harness.queue.try_recv().unwrap().samples, [1, 1, 1, 1]);
    }

    #[test]
    fn realtime_enqueue_drops_before_the_pipeline_is_ready() {
        let mut harness = capture_harness(1, 1, false, 16);

        harness.data.try_enqueue(4, 2, 0, |samples| samples.fill(1));

        assert_eq!(harness.data.dropped.load(Ordering::Relaxed), 1);
        assert!(harness.queue.try_recv().is_err());
        assert_eq!(harness.data.pool.len(), 1, "buffer was not returned");
    }

    #[test]
    fn realtime_enqueue_returns_the_buffer_when_the_queue_is_full() {
        let mut harness = capture_harness(2, 1, true, 16);

        harness.data.try_enqueue(4, 2, 0, |samples| samples.fill(1));
        harness.data.try_enqueue(4, 2, 0, |samples| samples.fill(2));

        assert_eq!(harness.data.dropped.load(Ordering::Relaxed), 1);
        assert_eq!(harness.queue.len(), 1);
        assert_eq!(harness.data.pool.len(), 1, "full queue leaked a buffer");
    }

    #[test]
    fn realtime_enqueue_drops_an_oversized_block_and_returns_the_buffer() {
        let mut harness = capture_harness(1, 1, true, 8);

        harness.data.try_enqueue(9, 1, 0, |samples| samples.fill(1));

        assert_eq!(harness.data.dropped.load(Ordering::Relaxed), 1);
        assert!(harness.queue.try_recv().is_err());
        assert_eq!(
            harness.data.pool.len(),
            1,
            "oversized block leaked a buffer"
        );
    }

    #[test]
    fn gst_buffer_copy_preserves_the_samples() {
        gst::init().unwrap();

        let buffer = copy_to_gst_buffer(b"abcd").unwrap();

        let map = buffer.map_readable().unwrap();
        assert_eq!(map.as_slice(), b"abcd");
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

    #[test]
    fn port_matching_does_not_steal_a_labelled_stereo_channel() {
        let outputs = vec![
            PortRef {
                global_id: 10,
                channel: None,
                port_id: 0,
            },
            PortRef {
                global_id: 11,
                channel: Some("FL".to_owned()),
                port_id: 1,
            },
            PortRef {
                global_id: 12,
                channel: Some("FR".to_owned()),
                port_id: 2,
            },
        ];
        let inputs = vec![
            PortRef {
                global_id: 20,
                channel: Some("FL".to_owned()),
                port_id: 0,
            },
            PortRef {
                global_id: 21,
                channel: Some("FR".to_owned()),
                port_id: 1,
            },
        ];

        let mut pairs = match_ports(&outputs, &inputs);
        pairs.sort_unstable();

        assert_eq!(pairs, vec![(11, 20), (12, 21)]);
    }
}

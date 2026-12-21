// SPDX-License-Identifier: GPL-3.0-or-later

//! Recording engine: starts a live pipeline, reports bus events, and finalizes
//! the fragmented MP4 on stop.
//!
//! [`GstEngine`] tries the encoder candidates in [`StartRequest::encoders`]
//! order. Each candidate gets a fresh pipeline; a candidate that fails to
//! preroll or play is torn down and the next one is tried. The successfully
//! started pipeline is kept in an `ActivePipeline` until [`stop`] sends EOS
//! and the muxer writes the final fragment.
//!
//! [`stop`]: RecordingEngine::stop

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gst::prelude::*;
use gstreamer as gst;
use vrc_core::config::EncoderId;
use vrc_core::encoder::Platform;
use vrc_core::error::{FinalizeError, StartError};
use vrc_core::filename::{render_filename, unique_path};
use vrc_core::plan::RecordingPlan;
use vrc_core::state::{RecordingSession, ResolvedPath, StopReason};

use crate::audio::AudioTrackSet;
use crate::encoder::ResolvedEncoder;
use crate::video::{VideoProbe, build_video_chain};

/// Element message posted by `spout2src` when the sender size/format changes.
///
/// This is a non-fatal signal: the element keeps repeating its previous valid
/// texture until the controller splits the recording and rebuilds the pipeline.
const SPOUT_FORMAT_CHANGE_MESSAGE: &str = "spout2src-format-change";

/// Time budget for a candidate pipeline to preroll.
const PREROLL_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(10);

/// Time budget for a started pipeline to reach PLAYING.
const PLAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Time budget for a started pipeline to deliver its first encoded video
/// buffer, so a GPU path that fails on real DMABuf input can fall back.
const FIRST_BUFFER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Time budget for EOS to travel through the pipeline on stop.
const EOS_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(10);

/// MP4 fragment duration written by `mp4mux`, in milliseconds.
const FRAGMENT_DURATION_MS: u32 = 5000;

/// Shared source resolution slot, `None` until the first buffer is observed.
type ResolutionSlot = Arc<Mutex<Option<(u32, u32)>>>;

/// Shared flag telling the engine that the video chain is dropping buffers.
type BlockedSlot = Arc<AtomicBool>;

/// Shared count of encoded video buffers delivered to the muxer.
type MediaBufferCount = Arc<AtomicU64>;

/// Pipeline and state returned by a successful candidate start.
struct BuiltPipeline {
    pipeline: gst::Pipeline,
    bus: gst::Bus,
    resolution: ResolutionSlot,
    blocked: BlockedSlot,
    probe: VideoProbe,
    video_buffers: MediaBufferCount,
    audio_buffers: Vec<MediaBufferCount>,
    audio_expected: bool,
}

/// State returned after a candidate reaches PLAYING and delivers video.
struct PlayedPipeline {
    bus: gst::Bus,
    resolution: ResolutionSlot,
    blocked: BlockedSlot,
    probe: VideoProbe,
    video_buffers: MediaBufferCount,
    audio_buffers: Vec<MediaBufferCount>,
    audio_expected: bool,
}

/// Terminal bus event observed while polling the active pipeline.
///
/// The controller drains the bus before it asks the engine to stop. Once EOS
/// or an error has been observed, the pipeline will not produce another EOS
/// in response to [`stop`](RecordingEngine::stop); the engine finalizes the
/// output that already reached the muxer instead of waiting for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Terminal {
    Error,
    Eos,
}

/// Everything needed to attempt one recording start.
pub struct StartRequest {
    /// Immutable recording plan captured at start time.
    pub plan: RecordingPlan,
    /// Video source element. The engine takes ownership of it in the pipeline.
    pub video: gst::Element,
    /// Mixed and optional dedicated AAC tracks.
    pub audio: AudioTrackSet,
    /// Encoder candidates in preference order.
    pub encoders: Vec<ResolvedEncoder>,
    /// Host platform, selecting the conversion strategy.
    pub platform: Platform,
}

/// Event reported by the recording pipeline.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// A GStreamer error message; the text includes the source element name.
    Error(String),
    /// A GStreamer warning message; the text includes the source element name.
    Warning(String),
    /// The pipeline reached end of stream.
    Eos,
    /// The pipeline changed state.
    StateChanged(gst::State),
    /// The source resolution changed and a split is required.
    ResolutionChanged { width: u32, height: u32 },
}

/// Result of finalizing a recording file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizeResult {
    /// Final path of the written file.
    pub path: PathBuf,
    /// File size in bytes.
    pub bytes: u64,
}

/// Why a split failed.
///
/// A split first finalizes the old file and then starts the replacement. The
/// two failure kinds are kept apart so the controller can report a failed
/// finalization separately from a failed start.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SplitError {
    /// The previous recording could not be finalized.
    #[error("failed to finalize the previous recording: {0}")]
    Finalize(#[from] FinalizeError),
    /// The replacement recording could not be started.
    #[error(transparent)]
    Start(#[from] StartError),
}

/// Control surface of the recording engine.
pub trait RecordingEngine: Send {
    /// Build and start a recording pipeline.
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError>;
    /// Stop the active recording, finalizing the file.
    fn stop(&mut self, reason: StopReason) -> Result<FinalizeResult, FinalizeError>;
    /// Stop the active recording and start a new one.
    fn split(&mut self, req: StartRequest) -> Result<RecordingSession, SplitError>;
    /// Stop the active recording, then build and start the replacement.
    ///
    /// The default builds the request first for engines that cannot split
    /// atomically. [`GstEngine`] stops the old pipeline before invoking
    /// `build`, so the caller can re-probe the source and avoid starting the
    /// new file at a stale resolution.
    fn split_deferred(
        &mut self,
        build: &mut dyn FnMut() -> Result<StartRequest, StartError>,
    ) -> Result<RecordingSession, SplitError> {
        let req = build().map_err(SplitError::Start)?;
        self.split(req)
    }
    /// Drain pending pipeline events without blocking.
    fn poll_events(&mut self) -> Vec<EngineEvent>;
    /// Whether a recording pipeline is active.
    fn is_recording(&self) -> bool;
}

/// GStreamer-backed recording engine.
pub struct GstEngine {
    active: Option<ActivePipeline>,
}

impl GstEngine {
    /// Initialize GStreamer and create an idle engine.
    pub fn new() -> Result<GstEngine, StartError> {
        crate::init()?;
        Ok(GstEngine { active: None })
    }

    /// Start a replacement session and stamp the next split index.
    fn start_split_session(
        &mut self,
        req: StartRequest,
        previous: u32,
    ) -> Result<RecordingSession, StartError> {
        let mut session = self.start(req)?;
        let split_index = previous + 1;
        session.split_index = split_index;
        if let Some(active) = self.active.as_mut() {
            active.session.split_index = split_index;
        }
        Ok(session)
    }
}

/// Started pipeline and the session it records.
struct ActivePipeline {
    pipeline: gst::Pipeline,
    bus: gst::Bus,
    output_path: PathBuf,
    session: RecordingSession,
    /// Resolution most recently observed on the video source pad.
    resolution: ResolutionSlot,
    /// Set when the video chain starts dropping buffers after a resolution
    /// change; only a pipeline restart clears it.
    blocked: BlockedSlot,
    /// Resolution last reported to the controller.
    last_resolution: Option<(u32, u32)>,
    /// Whether the current blocked state has already been reported.
    blocked_reported: bool,
    /// Keeps the source-pad probe installed for this recording.
    _video_probe: Option<VideoProbe>,
    /// Terminal bus event already drained by [`poll_events`](RecordingEngine::poll_events).
    terminal: Option<Terminal>,
    /// Encoded video buffers delivered to the muxer.
    video_buffers: MediaBufferCount,
    /// Encoded AAC buffers delivered by each audio track, in mux order.
    audio_buffers: Vec<MediaBufferCount>,
    /// Whether the audio plan expects at least one live source.
    audio_expected: bool,
    /// Audio producer handles kept alive until the recording is finalized.
    _handles: Vec<Box<dyn Any + Send>>,
}

impl Drop for ActivePipeline {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl RecordingEngine for GstEngine {
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError> {
        if self.active.is_some() {
            return Err(StartError::Other("already recording".into()));
        }

        if !req.plan.output_dir.is_dir() {
            return Err(StartError::OutputDirUnavailable(
                req.plan.output_dir.display().to_string(),
            ));
        }

        let file_name = render_filename(&req.plan.filename_template, chrono::Local::now())
            .map_err(|err| StartError::Other(err.to_string()))?;
        let output_path = unique_path(&req.plan.output_dir, &file_name);

        let mut last_error = None;
        let mut started = None;
        for encoder in &req.encoders {
            match build_candidate(&req, encoder, &output_path) {
                Ok(candidate) => {
                    started = Some((candidate, encoder));
                    break;
                }
                Err(error) => {
                    let _ = std::fs::remove_file(&output_path);
                    // Every encoder consumes the same source. If the source
                    // itself produced no frame, trying another encoder only
                    // repeats the same timeout.
                    let try_next = should_try_next_encoder(&error);
                    last_error = Some(error);
                    if !try_next {
                        break;
                    }
                }
            }
        }

        let Some((candidate, encoder)) = started else {
            return Err(last_error
                .unwrap_or_else(|| StartError::EncoderUnavailable("no encoder candidate".into())));
        };

        let BuiltPipeline {
            pipeline,
            bus,
            resolution,
            blocked,
            probe,
            video_buffers,
            audio_buffers,
            audio_expected,
        } = candidate;
        let resolved = resolved_path(&req, encoder);
        let handles = req.audio.handles;
        let session = RecordingSession {
            path: output_path.clone(),
            started_at: req.plan.started_at,
            resolved,
            plan: req.plan,
            split_index: 0,
        };

        self.active = Some(ActivePipeline {
            pipeline,
            bus,
            output_path,
            session: session.clone(),
            resolution,
            blocked,
            last_resolution: None,
            blocked_reported: false,
            _video_probe: Some(probe),
            terminal: None,
            video_buffers,
            audio_buffers,
            audio_expected,
            _handles: handles,
        });

        Ok(session)
    }

    fn stop(&mut self, _reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        let active = self
            .active
            .take()
            .ok_or_else(|| FinalizeError::PipelineError("not recording".into()))?;

        stop_active(active)
    }

    fn split(&mut self, req: StartRequest) -> Result<RecordingSession, SplitError> {
        let previous = self
            .active
            .as_ref()
            .map_or(0, |active| active.session.split_index);

        self.stop(StopReason::ResolutionSplit)?;

        self.start_split_session(req, previous)
            .map_err(SplitError::Start)
    }

    fn split_deferred(
        &mut self,
        build: &mut dyn FnMut() -> Result<StartRequest, StartError>,
    ) -> Result<RecordingSession, SplitError> {
        let previous = self
            .active
            .as_ref()
            .map_or(0, |active| active.session.split_index);

        self.stop(StopReason::ResolutionSplit)?;

        let req = build().map_err(SplitError::Start)?;
        self.start_split_session(req, previous)
            .map_err(SplitError::Start)
    }

    fn poll_events(&mut self) -> Vec<EngineEvent> {
        let Some(active) = self.active.as_mut() else {
            return Vec::new();
        };

        let mut events = Vec::new();
        while let Some(message) = active.bus.pop_filtered(&[
            gst::MessageType::Error,
            gst::MessageType::Warning,
            gst::MessageType::Eos,
            gst::MessageType::StateChanged,
            gst::MessageType::Element,
        ]) {
            match message.view() {
                gst::MessageView::Error(error) => {
                    active.terminal.get_or_insert(Terminal::Error);
                    events.push(EngineEvent::Error(format!(
                        "{}: {}",
                        source_name(&message),
                        error.error()
                    )));
                }
                gst::MessageView::Warning(warning) => events.push(EngineEvent::Warning(format!(
                    "{}: {}",
                    source_name(&message),
                    warning.error()
                ))),
                gst::MessageView::Eos(_) => {
                    active.terminal.get_or_insert(Terminal::Eos);
                    events.push(EngineEvent::Eos);
                }
                gst::MessageView::StateChanged(state) => {
                    events.push(EngineEvent::StateChanged(state.current()));
                }
                gst::MessageView::Element(_) => {
                    if let Some((width, height)) = spout_format_change(&message) {
                        // The element does not renegotiate in place; leave the
                        // old pipeline running until the controller splits it.
                        events.push(EngineEvent::ResolutionChanged { width, height });
                    }
                }
                _ => {}
            }
        }

        let (observed, blocked) = {
            let observed = match active.resolution.lock() {
                Ok(slot) => *slot,
                Err(poisoned) => *poisoned.into_inner(),
            };
            // The probe updates both values under the resolution lock, so
            // reading the flag here keeps them consistent.
            (observed, active.blocked.load(Ordering::SeqCst))
        };

        if let Some((width, height)) = observed {
            if blocked {
                if !active.blocked_reported || active.last_resolution != Some((width, height)) {
                    active.last_resolution = Some((width, height));
                    active.blocked_reported = true;
                    events.push(EngineEvent::ResolutionChanged { width, height });
                }
            } else if active.last_resolution.is_none() {
                active.last_resolution = Some((width, height));
            }
        }

        events
    }

    fn is_recording(&self) -> bool {
        self.active.is_some()
    }
}

/// Stop one active pipeline and finalize its output.
///
/// When [`poll_events`](RecordingEngine::poll_events) already drained a
/// terminal EOS or error, the pipeline will not answer a second EOS: setting
/// it to NULL and validating the file that the muxer already wrote is the only
/// bounded finalization.
fn stop_active(active: ActivePipeline) -> Result<FinalizeResult, FinalizeError> {
    if active.terminal.is_none() {
        let _ = active.pipeline.send_event(gst::event::Eos::new());
        let message = active.bus.timed_pop_filtered(
            EOS_TIMEOUT,
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );

        match message {
            None => {
                let _ = active.pipeline.set_state(gst::State::Null);
                return Err(FinalizeError::EosTimeout);
            }
            Some(message) => {
                if let gst::MessageView::Error(error) = message.view() {
                    let _ = active.pipeline.set_state(gst::State::Null);
                    return Err(FinalizeError::PipelineError(format!(
                        "{}: {}",
                        source_name(&message),
                        error.error()
                    )));
                }
            }
        }
    }

    finish_active(active)
}

/// Set a stopped pipeline to NULL and validate its output file.
fn finish_active(active: ActivePipeline) -> Result<FinalizeResult, FinalizeError> {
    let _ = active.pipeline.set_state(gst::State::Null);

    let video_buffers = active.video_buffers.load(Ordering::SeqCst);
    let audio_buffers: Vec<u64> = active
        .audio_buffers
        .iter()
        .map(|count| count.load(Ordering::SeqCst))
        .collect();
    let bytes = finalize_output(
        &active.output_path,
        video_buffers,
        &audio_buffers,
        active.audio_expected,
    )?;
    Ok(FinalizeResult {
        path: active.session.path.clone(),
        bytes,
    })
}

/// Validate a finalized output and delete it when it contains no media.
///
/// A zero-byte file is always removed. A header-only file is removed when the
/// muxer never received an encoded video buffer, which covers `mp4mux`
/// writing `ftyp`/`moov` before any fragment was produced. When the audio plan
/// has an enabled source, every expected AAC track must also have delivered at
/// least one buffer; otherwise the file would silently lose an audio track.
fn finalize_output(
    path: &Path,
    video_buffers: u64,
    audio_buffers: &[u64],
    audio_expected: bool,
) -> Result<u64, FinalizeError> {
    let bytes = std::fs::metadata(path)
        .map_err(|err| FinalizeError::Io(err.to_string()))?
        .len();
    let audio_missing = audio_expected && (audio_buffers.is_empty() || audio_buffers.contains(&0));
    if bytes == 0 || video_buffers == 0 || audio_missing {
        let _ = std::fs::remove_file(path);
        return Err(FinalizeError::FileEmpty);
    }
    Ok(bytes)
}

/// Build a pipeline around one encoder candidate and bring it to PLAYING.
///
/// On failure the pipeline is set to NULL and dropped before the caller removes
/// the output file, so `filesink` releases the handle first.
fn build_candidate(
    req: &StartRequest,
    encoder: &ResolvedEncoder,
    output_path: &Path,
) -> Result<BuiltPipeline, StartError> {
    let pipeline = gst::Pipeline::new();
    match build_and_play(&pipeline, req, encoder, output_path) {
        Ok(played) => Ok(BuiltPipeline {
            pipeline,
            bus: played.bus,
            resolution: played.resolution,
            blocked: played.blocked,
            probe: played.probe,
            video_buffers: played.video_buffers,
            audio_buffers: played.audio_buffers,
            audio_expected: played.audio_expected,
        }),
        Err(error) => {
            let _ = pipeline.set_state(gst::State::Null);
            Err(error)
        }
    }
}

/// Build the full pipeline and wait for PAUSED, PLAYING, and the first encoded
/// video buffer.
fn build_and_play(
    pipeline: &gst::Pipeline,
    req: &StartRequest,
    encoder: &ResolvedEncoder,
    output_path: &Path,
) -> Result<PlayedPipeline, StartError> {
    let chain = build_video_chain(req.video.clone(), &req.plan, encoder.spec, req.platform)?;
    let crate::video::VideoChain {
        bin: video_bin,
        last_frame,
        resolution,
        blocked,
        probe,
    } = chain;

    let mux = gst::ElementFactory::make("mp4mux")
        .property("fragment-duration", FRAGMENT_DURATION_MS)
        .property("streamable", true)
        .build()
        .map_err(|err| pipeline_error(format!("failed to create `mp4mux`: {err}")))?;
    let sink = gst::ElementFactory::make("filesink")
        .property("location", output_path.to_string_lossy().to_string())
        .build()
        .map_err(|err| pipeline_error(format!("failed to create `filesink`: {err}")))?;

    pipeline
        .add(&video_bin)
        .map_err(|err| pipeline_error(format!("failed to add the video chain: {err}")))?;
    pipeline
        .add(&req.audio.bin)
        .map_err(|err| pipeline_error(format!("failed to add the audio tracks: {err}")))?;
    pipeline
        .add_many([&mux, &sink])
        .map_err(|err| pipeline_error(format!("failed to add the muxer and sink: {err}")))?;

    let video_src = video_bin
        .static_pad("src")
        .ok_or_else(|| pipeline_error("video chain has no static `src` pad"))?;
    let video_sink = mux
        .request_pad_simple("video_%u")
        .ok_or_else(|| pipeline_error("failed to request the `mp4mux` video pad"))?;
    let media_buffers = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&media_buffers);
    video_sink
        .add_probe(gst::PadProbeType::BUFFER, move |_pad, _info| {
            counter.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        })
        .ok_or_else(|| pipeline_error("failed to attach a probe to the muxer video pad"))?;
    video_src
        .link(&video_sink)
        .map_err(|err| pipeline_error(format!("failed to link video to the muxer: {err}")))?;

    let audio_buffers = attach_audio_probes(&req.audio.src_pads)?;
    for (index, pad) in req.audio.src_pads.iter().enumerate() {
        let audio_sink = mux
            .request_pad_simple("audio_%u")
            .ok_or_else(|| pipeline_error("failed to request an `mp4mux` audio pad"))?;
        pad.link(&audio_sink).map_err(|err| {
            pipeline_error(format!(
                "failed to link audio track {index} to the muxer: {err}"
            ))
        })?;
    }

    gst::Element::link(&mux, &sink)
        .map_err(|err| pipeline_error(format!("failed to link the muxer to the sink: {err}")))?;

    let bus = pipeline
        .bus()
        .ok_or_else(|| pipeline_error("pipeline has no message bus"))?;

    let preroll = pipeline
        .set_state(gst::State::Paused)
        .map_err(|err| pipeline_error(format!("failed to preroll: {err}")))?;
    if preroll == gst::StateChangeSuccess::Async {
        wait_for_preroll(&bus)?;
    }

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|err| pipeline_error(format!("failed to play: {err}")))?;
    wait_for_playing(&bus, pipeline)?;
    wait_for_first_video_buffer(&bus, &media_buffers, &last_frame)?;

    Ok(PlayedPipeline {
        bus,
        resolution,
        blocked,
        probe,
        video_buffers: media_buffers,
        audio_buffers,
        audio_expected: req.plan.audio.vrchat_enabled || req.plan.audio.mic_enabled,
    })
}

/// Count encoded AAC buffers on every audio track exported to the muxer.
///
/// A probe is attached to each track's ghost `src` pad (after `aacparse`), so
/// finalization can distinguish a file that really contains the expected audio
/// tracks from one whose AAC branch produced nothing.
fn attach_audio_probes(pads: &[gst::Pad]) -> Result<Vec<MediaBufferCount>, StartError> {
    let mut counts = Vec::with_capacity(pads.len());
    for (index, pad) in pads.iter().enumerate() {
        let counter = Arc::new(AtomicU64::new(0));
        let probe_counter = Arc::clone(&counter);
        pad.add_probe(gst::PadProbeType::BUFFER, move |_pad, _info| {
            probe_counter.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        })
        .ok_or_else(|| {
            pipeline_error(format!("failed to attach a probe to audio track {index}"))
        })?;
        counts.push(counter);
    }
    Ok(counts)
}

/// Wait for `ASYNC_DONE` or `ERROR` while the pipeline prerolls.
fn wait_for_preroll(bus: &gst::Bus) -> Result<(), StartError> {
    let message = bus.timed_pop_filtered(
        PREROLL_TIMEOUT,
        &[gst::MessageType::AsyncDone, gst::MessageType::Error],
    );

    match message {
        None => Err(StartError::Timeout("preroll")),
        Some(message) => match message.view() {
            gst::MessageView::Error(error) => Err(pipeline_error(format!(
                "{}: {}",
                source_name(&message),
                error.error()
            ))),
            _ => Ok(()),
        },
    }
}

/// Wait for the pipeline to reach PLAYING or report an error.
fn wait_for_playing(bus: &gst::Bus, pipeline: &gst::Pipeline) -> Result<(), StartError> {
    let deadline = std::time::Instant::now() + PLAY_TIMEOUT;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(StartError::Timeout("play"));
        }
        let remaining = deadline - now;
        let timeout = gst::ClockTime::from_nseconds(remaining.as_nanos() as u64);
        let Some(message) = bus.timed_pop_filtered(
            timeout,
            &[gst::MessageType::StateChanged, gst::MessageType::Error],
        ) else {
            return Err(StartError::Timeout("play"));
        };

        match message.view() {
            gst::MessageView::Error(error) => {
                return Err(pipeline_error(format!(
                    "{}: {}",
                    source_name(&message),
                    error.error()
                )));
            }
            gst::MessageView::StateChanged(state) => {
                let from_pipeline = message
                    .src()
                    .is_some_and(|src| src == pipeline.upcast_ref::<gst::Object>());
                if from_pipeline && state.current() == gst::State::Playing {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}

/// Wait until the muxer receives its first encoded video buffer.
///
/// A GPU encoder can preroll successfully and then fail on the first real
/// buffer (for example a DMABuf modifier mismatch). This bounded wait makes
/// auto mode try the next candidate instead of ending the recording after the
/// state already reports success.
///
/// The source-pad probe records whether the source produced any frame at all.
/// If it did not, every encoder candidate would hit the same starvation, so
/// the caller reports a video-source failure instead of cycling encoders.
fn wait_for_first_video_buffer(
    bus: &gst::Bus,
    media_buffers: &AtomicU64,
    last_frame: &Mutex<Option<Instant>>,
) -> Result<(), StartError> {
    let deadline = Instant::now() + FIRST_BUFFER_TIMEOUT;
    loop {
        if media_buffers.load(Ordering::SeqCst) > 0 {
            return Ok(());
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(first_buffer_error(last_frame));
        }

        let timeout = gst::ClockTime::from_nseconds(remaining.as_nanos() as u64);
        let Some(message) =
            bus.timed_pop_filtered(timeout, &[gst::MessageType::Error, gst::MessageType::Eos])
        else {
            if media_buffers.load(Ordering::SeqCst) > 0 {
                return Ok(());
            }
            return Err(first_buffer_error(last_frame));
        };

        match message.view() {
            gst::MessageView::Error(error) => {
                return Err(pipeline_error(format!(
                    "{}: {}",
                    source_name(&message),
                    error.error()
                )));
            }
            gst::MessageView::Eos(_) => {
                if source_frame_seen(last_frame) {
                    return Err(pipeline_error(
                        "pipeline reached end of stream before the first video buffer",
                    ));
                }
                return Err(StartError::VideoUnavailable(
                    "the video source reached end of stream without producing a frame".into(),
                ));
            }
            _ => {}
        }
    }
}

/// Whether a failed candidate should fall back to the next encoder.
///
/// A source that produced no frame is independent of the encoder; everything
/// else (including an encoder that produced no output from real frames) keeps
/// the candidate fallback.
fn should_try_next_encoder(error: &StartError) -> bool {
    !matches!(error, StartError::VideoUnavailable(_))
}

/// Error for a first-buffer wait that expired or starved.
///
/// A source that never produced a frame is terminal for the whole start; an
/// encoder that failed after the source delivered frames keeps the existing
/// encoder fallback.
fn first_buffer_error(last_frame: &Mutex<Option<Instant>>) -> StartError {
    if source_frame_seen(last_frame) {
        StartError::Timeout("first video buffer")
    } else {
        StartError::VideoUnavailable("the video source produced no frame".into())
    }
}

/// Whether the source-pad probe observed at least one buffer.
fn source_frame_seen(last_frame: &Mutex<Option<Instant>>) -> bool {
    match last_frame.lock() {
        Ok(slot) => slot.is_some(),
        Err(poisoned) => poisoned.into_inner().is_some(),
    }
}

/// Factory name of the selected source, looking through source bins.
fn source_factory_name(src: &gst::Element) -> String {
    if let Some(factory) = src.factory() {
        return factory.name().to_string();
    }
    if let Ok(bin) = src.clone().downcast::<gst::Bin>() {
        if let Some(name) = bin
            .children()
            .into_iter()
            .filter_map(|child| child.factory())
            .map(|factory| factory.name().to_string())
            .find(|name| name != "capsfilter")
        {
            return name;
        }
    }
    "video".to_string()
}

/// Describe the selected source, conversion, and encoder for the UI.
fn resolved_path(req: &StartRequest, encoder: &ResolvedEncoder) -> ResolvedPath {
    let video = source_factory_name(&req.video);

    let convert = if encoder.spec.id == EncoderId::Va {
        "vapostproc"
    } else if req.platform == Platform::Windows && encoder.spec.hardware {
        "d3d11convert"
    } else {
        "videoconvert"
    };

    ResolvedPath {
        video,
        convert: convert.to_string(),
        encoder: encoder.spec.factory.to_string(),
        zero_copy: encoder.zero_copy,
        cpu_fallback: !encoder.spec.hardware,
    }
}

/// Name of the element that posted `message`, or `pipeline` when it has none.
fn source_name(message: &gst::Message) -> String {
    message
        .src()
        .map_or_else(|| "pipeline".to_string(), |src| src.name().to_string())
}

/// Parse a `spout2src-format-change` element message.
///
/// Only messages with the documented structure and positive dimensions are
/// accepted, so unrelated element messages cannot stop a recording.
fn spout_format_change(message: &gst::Message) -> Option<(u32, u32)> {
    let structure = message.structure()?;
    if structure.name().as_str() != SPOUT_FORMAT_CHANGE_MESSAGE {
        return None;
    }

    let width = structure.get::<u32>("width").ok()?;
    let height = structure.get::<u32>("height").ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

fn pipeline_error(detail: impl std::fmt::Display) -> StartError {
    StartError::PipelineError(detail.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use vrc_core::config::Config;

    use super::*;

    struct DropProbe(Arc<AtomicBool>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn idle_session() -> RecordingSession {
        let plan =
            RecordingPlan::from_config(&Config::default(), chrono::Local::now(), Path::new("/tmp"));
        RecordingSession {
            path: PathBuf::from("/tmp/out.mp4"),
            started_at: plan.started_at,
            resolved: ResolvedPath {
                video: "videotestsrc".into(),
                convert: "videoconvert".into(),
                encoder: "x264enc".into(),
                zero_copy: false,
                cpu_fallback: true,
            },
            plan,
            split_index: 0,
        }
    }

    #[test]
    fn finalize_output_removes_empty_and_header_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.mp4");
        std::fs::write(&empty, b"").unwrap();
        assert!(matches!(
            finalize_output(&empty, 0, &[1], true),
            Err(FinalizeError::FileEmpty)
        ));
        assert!(!empty.exists(), "zero-byte output must be deleted");

        let header = dir.path().join("header.mp4");
        std::fs::write(&header, b"ftypmoov").unwrap();
        assert!(matches!(
            finalize_output(&header, 0, &[1], true),
            Err(FinalizeError::FileEmpty)
        ));
        assert!(
            !header.exists(),
            "header-only output must be deleted when no media was muxed"
        );

        let media = dir.path().join("media.mp4");
        std::fs::write(&media, b"ftypmoovfragment").unwrap();
        assert_eq!(finalize_output(&media, 1, &[1], true).unwrap(), 16);
        assert!(media.exists(), "a file with media must be kept");
    }

    #[test]
    fn finalize_output_requires_each_expected_audio_track() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media.mp4");

        std::fs::write(&media, b"ftypmoovfragment").unwrap();
        assert!(matches!(
            finalize_output(&media, 1, &[4, 0], true),
            Err(FinalizeError::FileEmpty)
        ));
        assert!(
            !media.exists(),
            "a file missing an expected AAC track must be deleted"
        );

        std::fs::write(&media, b"ftypmoovfragment").unwrap();
        assert_eq!(
            finalize_output(&media, 1, &[4, 0], false).unwrap(),
            16,
            "disabled audio must keep the video-only result"
        );

        std::fs::write(&media, b"ftypmoovfragment").unwrap();
        assert_eq!(finalize_output(&media, 1, &[4, 2], true).unwrap(), 16);
    }

    #[test]
    fn first_buffer_error_distinguishes_source_starvation() {
        let no_frame = Mutex::new(None);
        assert!(matches!(
            first_buffer_error(&no_frame),
            StartError::VideoUnavailable(_)
        ));

        let frame = Mutex::new(Some(Instant::now()));
        assert!(matches!(
            first_buffer_error(&frame),
            StartError::Timeout("first video buffer")
        ));
    }

    #[test]
    fn encoder_fallback_is_only_kept_when_the_source_produced_frames() {
        assert!(!should_try_next_encoder(&StartError::VideoUnavailable(
            "no frame".into()
        )));
        assert!(should_try_next_encoder(&StartError::Timeout(
            "first video buffer"
        )));
        assert!(should_try_next_encoder(&StartError::PipelineError(
            "encoder failed".into()
        )));
    }

    #[test]
    fn terminal_error_finalizes_without_waiting_for_eos() {
        crate::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mp4");
        std::fs::write(&path, b"ftypmoovfragment").unwrap();

        let mut session = idle_session();
        session.path = path.clone();
        let pipeline = gst::Pipeline::new();
        let bus = pipeline.bus().unwrap();

        let active = ActivePipeline {
            pipeline,
            bus,
            output_path: path.clone(),
            session,
            resolution: Arc::new(Mutex::new(None)),
            blocked: Arc::new(AtomicBool::new(false)),
            last_resolution: None,
            blocked_reported: false,
            _video_probe: None,
            terminal: Some(Terminal::Error),
            video_buffers: Arc::new(AtomicU64::new(1)),
            audio_buffers: vec![Arc::new(AtomicU64::new(1))],
            audio_expected: true,
            _handles: Vec::new(),
        };

        let started = Instant::now();
        let result = stop_active(active).expect("a media file must finalize");
        assert_eq!(result.path, path);
        assert!(result.bytes > 0);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "a terminal event must not wait for another EOS"
        );
    }

    #[test]
    fn spout_format_change_message_reports_the_new_resolution() {
        crate::init().unwrap();
        let structure = gst::Structure::builder(SPOUT_FORMAT_CHANGE_MESSAGE)
            .field("width", 1280u32)
            .field("height", 720u32)
            .field("dxgi-format", 87u32)
            .build();
        let message = gst::message::Element::new(structure);

        assert_eq!(spout_format_change(&message), Some((1280, 720)));
    }

    #[test]
    fn unrelated_or_malformed_element_messages_do_not_change_resolution() {
        crate::init().unwrap();

        let unrelated = gst::message::Element::new(
            gst::Structure::builder("unrelated")
                .field("width", 1280u32)
                .field("height", 720u32)
                .build(),
        );
        assert_eq!(spout_format_change(&unrelated), None);

        let missing_height = gst::message::Element::new(
            gst::Structure::builder(SPOUT_FORMAT_CHANGE_MESSAGE)
                .field("width", 1280u32)
                .build(),
        );
        assert_eq!(spout_format_change(&missing_height), None);

        let zero_width = gst::message::Element::new(
            gst::Structure::builder(SPOUT_FORMAT_CHANGE_MESSAGE)
                .field("width", 0u32)
                .field("height", 720u32)
                .build(),
        );
        assert_eq!(spout_format_change(&zero_width), None);
    }

    #[test]
    fn spout_format_change_element_message_is_reported_as_a_resolution_change() {
        crate::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let bus = pipeline.bus().unwrap();
        let structure = gst::Structure::builder(SPOUT_FORMAT_CHANGE_MESSAGE)
            .field("width", 1280u32)
            .field("height", 720u32)
            .field("dxgi-format", 87u32)
            .build();
        pipeline
            .post_message(
                gst::message::Element::builder(structure)
                    .src(&pipeline)
                    .build(),
            )
            .unwrap();

        let mut engine = GstEngine {
            active: Some(ActivePipeline {
                pipeline,
                bus,
                output_path: PathBuf::new(),
                session: idle_session(),
                resolution: Arc::new(Mutex::new(None)),
                blocked: Arc::new(AtomicBool::new(false)),
                last_resolution: None,
                blocked_reported: false,
                _video_probe: None,
                terminal: None,
                video_buffers: Arc::new(AtomicU64::new(0)),
                audio_buffers: Vec::new(),
                audio_expected: false,
                _handles: Vec::new(),
            }),
        };

        let events = engine.poll_events();
        assert!(
            events.iter().any(|event| matches!(
                event,
                EngineEvent::ResolutionChanged {
                    width: 1280,
                    height: 720
                }
            )),
            "unexpected events: {events:?}"
        );
    }

    #[test]
    fn active_pipeline_owns_audio_handles_until_dropped() {
        crate::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let bus = pipeline.bus().unwrap();
        let session = idle_session();
        let dropped = Arc::new(AtomicBool::new(false));
        let handle: Box<dyn Any + Send> = Box::new(DropProbe(Arc::clone(&dropped)));

        let active = ActivePipeline {
            pipeline,
            bus,
            output_path: session.path.clone(),
            session,
            resolution: Arc::new(Mutex::new(None)),
            blocked: Arc::new(AtomicBool::new(false)),
            last_resolution: None,
            blocked_reported: false,
            _video_probe: None,
            terminal: None,
            video_buffers: Arc::new(AtomicU64::new(0)),
            audio_buffers: Vec::new(),
            audio_expected: false,
            _handles: vec![handle],
        };

        assert!(
            !dropped.load(Ordering::SeqCst),
            "audio producer handle must stay alive while recording"
        );
        drop(active);
        assert!(
            dropped.load(Ordering::SeqCst),
            "audio producer handle must drop with the active pipeline"
        );
    }
}

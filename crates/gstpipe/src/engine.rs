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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
use crate::video::build_video_chain;

/// Time budget for a candidate pipeline to preroll.
const PREROLL_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(10);

/// Time budget for a started pipeline to reach PLAYING.
const PLAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Time budget for EOS to travel through the pipeline on stop.
const EOS_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(10);

/// MP4 fragment duration written by `mp4mux`, in milliseconds.
const FRAGMENT_DURATION_MS: u32 = 5000;

/// Shared source resolution slot, `None` until the first buffer is observed.
type ResolutionSlot = Arc<Mutex<Option<(u32, u32)>>>;

/// Shared flag telling the engine that the video chain is dropping buffers.
type BlockedSlot = Arc<AtomicBool>;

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

/// Control surface of the recording engine.
pub trait RecordingEngine: Send {
    /// Build and start a recording pipeline.
    fn start(&mut self, req: StartRequest) -> Result<RecordingSession, StartError>;
    /// Stop the active recording, finalizing the file.
    fn stop(&mut self, reason: StopReason) -> Result<FinalizeResult, FinalizeError>;
    /// Stop the active recording and start a new one.
    fn split(&mut self, req: StartRequest) -> Result<RecordingSession, StartError>;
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
                Ok((pipeline, bus, resolution, blocked)) => {
                    started = Some((pipeline, bus, resolution, blocked, encoder));
                    break;
                }
                Err(error) => {
                    let _ = std::fs::remove_file(&output_path);
                    last_error = Some(error);
                }
            }
        }

        let Some((pipeline, bus, resolution, blocked, encoder)) = started else {
            return Err(last_error
                .unwrap_or_else(|| StartError::EncoderUnavailable("no encoder candidate".into())));
        };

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
            _handles: handles,
        });

        Ok(session)
    }

    fn stop(&mut self, _reason: StopReason) -> Result<FinalizeResult, FinalizeError> {
        let active = self
            .active
            .take()
            .ok_or_else(|| FinalizeError::PipelineError("not recording".into()))?;

        let _ = active.pipeline.send_event(gst::event::Eos::new());
        let message = active.bus.timed_pop_filtered(
            EOS_TIMEOUT,
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );

        match message {
            None => {
                let _ = active.pipeline.set_state(gst::State::Null);
                Err(FinalizeError::EosTimeout)
            }
            Some(message) => match message.view() {
                gst::MessageView::Error(error) => {
                    let _ = active.pipeline.set_state(gst::State::Null);
                    Err(FinalizeError::PipelineError(format!(
                        "{}: {}",
                        source_name(&message),
                        error.error()
                    )))
                }
                _ => {
                    let _ = active.pipeline.set_state(gst::State::Null);
                    let bytes = std::fs::metadata(&active.output_path)
                        .map_err(|err| FinalizeError::Io(err.to_string()))?
                        .len();
                    if bytes == 0 {
                        return Err(FinalizeError::FileEmpty);
                    }
                    Ok(FinalizeResult {
                        path: active.session.path.clone(),
                        bytes,
                    })
                }
            },
        }
    }

    fn split(&mut self, req: StartRequest) -> Result<RecordingSession, StartError> {
        let previous = self
            .active
            .as_ref()
            .map_or(0, |active| active.session.split_index);

        self.stop(StopReason::ResolutionSplit)
            .map_err(|error| StartError::Other(error.to_string()))?;

        let mut session = self.start(req)?;
        let split_index = previous + 1;
        session.split_index = split_index;
        if let Some(active) = self.active.as_mut() {
            active.session.split_index = split_index;
        }
        Ok(session)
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
        ]) {
            match message.view() {
                gst::MessageView::Error(error) => events.push(EngineEvent::Error(format!(
                    "{}: {}",
                    source_name(&message),
                    error.error()
                ))),
                gst::MessageView::Warning(warning) => events.push(EngineEvent::Warning(format!(
                    "{}: {}",
                    source_name(&message),
                    warning.error()
                ))),
                gst::MessageView::Eos(_) => events.push(EngineEvent::Eos),
                gst::MessageView::StateChanged(state) => {
                    events.push(EngineEvent::StateChanged(state.current()));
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

/// Build a pipeline around one encoder candidate and bring it to PLAYING.
///
/// On failure the pipeline is set to NULL and dropped before the caller removes
/// the output file, so `filesink` releases the handle first.
fn build_candidate(
    req: &StartRequest,
    encoder: &ResolvedEncoder,
    output_path: &Path,
) -> Result<(gst::Pipeline, gst::Bus, ResolutionSlot, BlockedSlot), StartError> {
    let pipeline = gst::Pipeline::new();
    match build_and_play(&pipeline, req, encoder, output_path) {
        Ok((bus, resolution, blocked)) => Ok((pipeline, bus, resolution, blocked)),
        Err(error) => {
            let _ = pipeline.set_state(gst::State::Null);
            Err(error)
        }
    }
}

/// Build the full pipeline and wait for PAUSED and PLAYING.
fn build_and_play(
    pipeline: &gst::Pipeline,
    req: &StartRequest,
    encoder: &ResolvedEncoder,
    output_path: &Path,
) -> Result<(gst::Bus, ResolutionSlot, BlockedSlot), StartError> {
    let chain = build_video_chain(req.video.clone(), &req.plan, encoder.spec, req.platform)?;
    let resolution = Arc::clone(&chain.resolution);
    let blocked = Arc::clone(&chain.blocked);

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
        .add(&chain.bin)
        .map_err(|err| pipeline_error(format!("failed to add the video chain: {err}")))?;
    pipeline
        .add(&req.audio.bin)
        .map_err(|err| pipeline_error(format!("failed to add the audio tracks: {err}")))?;
    pipeline
        .add_many([&mux, &sink])
        .map_err(|err| pipeline_error(format!("failed to add the muxer and sink: {err}")))?;

    let video_src = chain
        .bin
        .static_pad("src")
        .ok_or_else(|| pipeline_error("video chain has no static `src` pad"))?;
    let video_sink = mux
        .request_pad_simple("video_%u")
        .ok_or_else(|| pipeline_error("failed to request the `mp4mux` video pad"))?;
    video_src
        .link(&video_sink)
        .map_err(|err| pipeline_error(format!("failed to link video to the muxer: {err}")))?;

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

    Ok((bus, resolution, blocked))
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

/// Describe the selected source, conversion, and encoder for the UI.
fn resolved_path(req: &StartRequest, encoder: &ResolvedEncoder) -> ResolvedPath {
    let video = req
        .video
        .factory()
        .map_or_else(|| "video".to_string(), |factory| factory.name().to_string());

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

fn pipeline_error(detail: impl std::fmt::Display) -> StartError {
    StartError::PipelineError(detail.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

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

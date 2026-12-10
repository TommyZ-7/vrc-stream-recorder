// SPDX-License-Identifier: GPL-3.0-or-later

//! GStreamer initialization and runtime element availability checks.
//!
//! Call [`init()`] once before building pipelines. [`check()`] reports missing
//! elements and usable encoders so the UI can surface environment problems
//! before a recording starts.

pub mod audio;
pub mod check;
pub mod encoder;
pub mod engine;
pub mod video;

pub use check::{
    CheckReport, aac_factory, check, init, optional_elements, required_elements, runtime_version,
};
pub use encoder::{
    ResolvedEncoder, apply_encoder_properties, probe_encoder, resolve_encoder, resolve_encoders,
};
pub use engine::{
    EngineEvent, FinalizeResult, GstEngine, RecordingEngine, SplitError, StartRequest,
};

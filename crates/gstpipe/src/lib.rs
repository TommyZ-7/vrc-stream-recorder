// SPDX-License-Identifier: GPL-3.0-or-later

//! GStreamer initialization and runtime element availability checks.
//!
//! Call [`init()`] once before building pipelines. [`check()`] reports missing
//! elements and usable encoders so the UI can surface environment problems
//! before a recording starts.

pub mod audio;
pub mod check;
pub mod video;

pub use check::{CheckReport, aac_factory, check, init, optional_elements, required_elements};

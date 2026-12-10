// SPDX-License-Identifier: GPL-3.0-or-later

//! Video input discovery and pipeline source construction.
//!
//! A platform implementation lists the available video sources, probes the
//! one that carries the VRChat camera (Spout2PW's `VRCSender1`), and builds the
//! GStreamer source element for the recording pipeline.

use std::time::Instant;

use gstreamer as gst;
use vrc_core::error::StartError;

use crate::PlatformError;

/// A video source advertised by the platform's capture layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoNode {
    /// Platform-specific node identifier.
    pub id: u32,
    /// Machine-readable node name.
    pub name: String,
    /// Human-readable node description.
    pub description: String,
}

/// Format and capabilities of the selected video source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoInputInfo {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// GStreamer raw video format name, such as `BGRA` or `I420`.
    pub format: String,
    /// Identifier of the selected platform node, when the platform has one.
    pub node_id: Option<u32>,
    /// Whether frames can stay in GPU memory from capture to encoder.
    pub zero_copy: bool,
}

/// A capture device that can be probed and turned into a GStreamer source.
pub trait VideoInput: Send + Sync {
    /// Inspect the source and report its current format.
    fn probe(&self) -> Result<VideoInputInfo, StartError>;

    /// Build the source element for a recording pipeline.
    fn build_src(&self, info: &VideoInputInfo) -> Result<gst::Element, StartError>;

    /// Whether a sender is currently publishing a signal.
    ///
    /// This is a lightweight check for the immediate-mode watcher. It must not
    /// build a capture pipeline or wait for a frame. A missing sender is
    /// `Ok(false)`; only an inability to determine presence is an error.
    fn signal_present(&self) -> Result<bool, StartError>;

    /// When the source last delivered a new frame, if it ever has.
    ///
    /// The recording controller uses this to detect a stalled capture without
    /// relying on GStreamer's pipeline clock.
    fn last_new_frame(&self) -> Option<Instant>;
}

/// Runs a helper program and returns its standard output.
pub trait CommandRunner: Send + Sync {
    /// Run `program` with `args`, failing when it cannot start or exits
    /// unsuccessfully.
    fn run(&self, program: &str, args: &[&str]) -> Result<String, PlatformError>;
}

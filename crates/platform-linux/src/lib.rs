// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(target_os = "linux")]

//! Linux implementations of the [`vrc_platform`] traits.
//!
//! On non-Linux targets the crate-level `cfg` above removes every item, so the
//! crate still builds as an empty library there.

pub mod audio;
pub mod autostart;
pub mod notify;
pub mod paths;
pub mod tray;
pub mod video;
pub mod vrchat_audio;

/// Application name used in desktop integration (tray title, notifications).
pub(crate) const APP_NAME: &str = "VRC Stream Recorder";

pub use audio::{AudioDevice, LinuxMicInput, build_mic_source, list_input_devices};
pub use autostart::LinuxAutostart;
pub use notify::LinuxNotifier;
pub use paths::LinuxPaths;
pub use tray::{LinuxTray, tray_labels};
#[cfg(feature = "test-source")]
pub use video::TestVideoInput;
pub use video::{PipeWireVideoInput, SystemCommandRunner};
pub use vrc_platform::tray::{TrayBackend, TrayCommand, TrayLabels, TrayModel, TrayState};
pub use vrchat_audio::{
    LinuxVrchatInput, PipeWireAppCapture, VrchatAudioNode, parse_playback_nodes, select_vrchat_node,
};

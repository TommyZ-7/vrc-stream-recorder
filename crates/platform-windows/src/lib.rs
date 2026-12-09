// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(windows)]

//! Windows implementations of the [`vrc_platform`] traits.
//!
//! The crate-level `cfg` above removes every item on other targets, so the
//! workspace still builds on Linux while the Windows modules are filled in by
//! later tasks.

pub mod audio;
pub mod notify;
pub mod spout;
pub mod tray;

pub use audio::{
    AudioDevice, VrchatProcess, WindowsMicInput, WindowsVrchatAudio, build_mic_source,
    build_wasapi2_process_source, find_vrchat_processes, has_active_render_stream,
    list_input_devices,
};
pub use notify::WindowsNotifier;
pub use spout::{
    SpoutFormat, SpoutSenderInfo, WindowsVideoInput, probe_spout_sender, validate_sender,
};
pub use tray::{Balloon, BalloonKind, BalloonSender, WindowsTray};

/// Platform bundle for Windows.
///
/// This is an empty shell until the paths, media, tray, and notification
/// modules are implemented.
pub struct WindowsPlatform;

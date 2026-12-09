// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(windows)]

//! Windows implementations of the [`vrc_platform`] traits.
//!
//! The crate-level `cfg` above removes every item on other targets, so the
//! workspace still builds on Linux while the Windows modules are exercised by
//! the Windows CI job.

pub mod audio;
pub mod autostart;
pub mod ipc;
pub mod notify;
pub mod os;
pub mod paths;
pub mod spout;
pub mod tray;

pub use audio::{
    AudioDevice, VrchatProcess, WindowsMicInput, WindowsVrchatAudio, build_mic_source,
    build_wasapi2_process_source, find_vrchat_processes, has_active_render_stream,
    list_input_devices,
};
pub use autostart::{WindowsAutostart, autostart_command};
pub use ipc::{
    IpcError, IpcListener, IpcMessage, PIPE_NAME, default_socket_path, pipe_path, send_message,
};
pub use notify::WindowsNotifier;
pub use os::{MIN_WINDOWS_11_BUILD, ensure_windows_11, is_supported_build, windows_build_number};
pub use paths::WindowsPaths;
pub use spout::{
    SpoutFormat, SpoutSenderInfo, WindowsVideoInput, probe_spout_sender, validate_sender,
};
pub use tray::{Balloon, BalloonKind, BalloonSender, WindowsTray, tray_labels};
pub use vrc_platform::tray::{TrayBackend, TrayCommand, TrayLabels, TrayModel, TrayState};

/// Platform bundle for Windows.
///
/// This is an empty shell until the application wires the Video, audio, tray,
/// and notification implementations together.
pub struct WindowsPlatform;

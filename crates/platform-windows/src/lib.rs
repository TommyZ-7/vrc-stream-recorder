// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(windows)]

//! Windows implementations of the [`vrc_platform`] traits.
//!
//! The crate-level `cfg` above removes every item on other targets, so the
//! workspace still builds on Linux while the Windows modules are exercised by
//! the Windows CI job.

pub mod audio;
pub mod autostart;
pub mod console;
pub mod ipc;
pub mod notify;
pub mod os;
pub mod paths;
pub mod plugins;
pub mod spout;
#[cfg(feature = "test-source")]
pub mod test_source;
pub mod tray;

pub use audio::{
    AudioDevice, VrchatProcess, WindowsMicInput, WindowsVrchatAudio, build_mic_source,
    build_wasapi2_process_source, build_wasapi2_system_source, find_vrchat_processes,
    has_active_render_stream, has_default_render_endpoint, list_input_devices,
};
pub use autostart::{WindowsAutostart, autostart_command};
pub use console::{attach_parent_console, install_quit_handler};
pub use ipc::{
    FrameConnection, FrameListener, GuiFocusReply, GuiFocusRequest, IpcError, MAX_FRAME_BYTES,
    PIPE_NAME_PREFIX, PROTOCOL_VERSION, daemon_endpoint, gui_endpoint, pipe_name, pipe_path,
    send_focus_request, serve_one_focus_request,
};
pub use notify::WindowsNotifier;
pub use os::{
    MIN_WINDOWS_11_BUILD, ensure_windows_11, is_supported_build, show_error_dialog,
    windows_build_number,
};
pub use paths::WindowsPaths;
pub use plugins::{
    BUNDLED_PLUGIN_SUBDIR, SPOUT2_PLUGIN_FILE, bundled_plugin_dir, configure_plugin_path,
    expected_plugin_dir, has_spout2_plugin, plugin_search_paths,
};
pub use spout::{
    SpoutFormat, SpoutSenderInfo, WindowsVideoInput, probe_spout_sender, spout_sender_present,
    validate_sender,
};
#[cfg(feature = "test-source")]
pub use test_source::{WindowsTestAudioInput, WindowsTestVideoInput};
pub use tray::{Balloon, BalloonKind, BalloonSender, WindowsTray, tray_labels};
pub use vrc_platform::tray::{TrayBackend, TrayCommand, TrayLabels, TrayModel, TrayState};

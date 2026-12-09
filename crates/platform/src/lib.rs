// SPDX-License-Identifier: GPL-3.0-or-later

//! Platform abstractions shared by every supported operating system.
//!
//! OS-specific crates (`vrc-platform-linux`, `vrc-platform-windows`) provide
//! the platform implementations; this crate defines the shared contracts and a
//! few system-backed helpers such as [`SystemClock`] and [`RealDiskSpace`].

use std::path::{Path, PathBuf};

pub mod audio;
pub mod tray;
pub mod video;

pub use audio::{
    AudioInput, AudioProbe, AudioSourceConfig, AudioSourceSpec, Clock, DiskSpace, Notification,
    Notifier, OscSink, RealDiskSpace, SYSTEM_AUDIO_SOURCE, SystemClock,
};
pub use tray::{TrayBackend, TrayCommand, TrayLabels, TrayModel, TrayState, icon_argb};
pub use video::{CommandRunner, VideoInput, VideoInputInfo, VideoNode};

/// Standard application directories plus the platform's "open folder" action.
pub trait AppPaths: Send + Sync {
    /// Directory holding the application's configuration files.
    fn config_dir(&self) -> PathBuf;

    /// Directory holding disposable cache data.
    fn cache_dir(&self) -> PathBuf;

    /// Directory for files that must not outlive the session, such as the
    /// single-instance socket.
    fn runtime_dir(&self) -> PathBuf;

    /// Directory suggested when the user has not chosen an output folder.
    fn default_videos_dir(&self) -> PathBuf;

    /// Open `path` in the desktop's file manager.
    fn open_folder(&self, path: &Path) -> Result<(), PlatformError>;
}

/// Why a platform operation failed.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// A filesystem operation failed.
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),

    /// A helper command could not be started.
    #[error("failed to run `{command}`: {source}")]
    Command {
        /// Program that was about to run.
        command: String,
        /// Reason the program could not be started.
        source: std::io::Error,
    },

    /// The platform has no implementation for the requested feature.
    #[error("operation is not supported on this platform")]
    Unsupported,
}

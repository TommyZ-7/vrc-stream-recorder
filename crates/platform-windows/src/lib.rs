// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(windows)]

//! Windows implementations of the [`vrc_platform`] traits.
//!
//! The crate-level `cfg` above removes every item on other targets, so the
//! workspace still builds on Linux while the Windows modules are filled in by
//! later tasks.

/// Platform bundle for Windows.
///
/// This is an empty shell until the paths, media, tray, and notification
/// modules are implemented.
pub struct WindowsPlatform;

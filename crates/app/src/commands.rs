// SPDX-License-Identifier: GPL-3.0-or-later

//! Commands accepted by the controller and the origin that issued them.

use vrc_core::config::Config;
use vrc_core::state::StopReason;
use vrc_osc::OscEvent;

/// Where a start request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartOrigin {
    /// The tray menu.
    Tray,
    /// The OSC record parameter.
    Osc,
    /// The settings window.
    Ui,
    /// The immediate Spout signal watcher.
    Immediate,
}

/// Where a stop request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOrigin {
    /// The tray menu.
    Tray,
    /// The OSC record parameter.
    Osc,
    /// The settings window.
    Ui,
    /// The application is shutting down.
    AppExit,
    /// The controller itself, with the reason for the automatic stop.
    Auto(StopReason),
}

/// A command handled synchronously by the controller.
///
/// Task 25 adds `Osc(OscEvent)` and Plan 3 replaces `CheckUpdate` and
/// `ApplyUpdate` with the updater.
// The public contract uses `SaveConfig(Config)` verbatim; boxing it would make
// every match arm and caller unwrap the config for no meaningful benefit.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Start a recording from `origin`.
    Start {
        /// Component that requested the start.
        origin: StartOrigin,
    },
    /// Stop the active recording from `origin`.
    Stop {
        /// Component that requested the stop.
        origin: StopOrigin,
    },
    /// Stop any recording and exit the application.
    Quit,
    /// Apply a change received over OSC.
    Osc(OscEvent),
    /// The immediate Spout watcher reports that signal presence changed.
    ImmediateSignal {
        /// Whether a stable Spout signal is present.
        present: bool,
    },
    /// Validate and apply new settings.
    SaveConfig(Config),
    /// Open or focus the settings window.
    ShowSettings,
    /// Open the resolved output folder in the file manager.
    OpenOutputFolder,
    /// Check for an update. A no-op until Plan 3.
    CheckUpdate,
    /// Apply a pending update. A no-op until Plan 3.
    ApplyUpdate,
    /// Drain recording-engine events.
    Tick,
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Application controller and command surface.
//!
//! The controller is synchronous so it can be driven from a worker thread by
//! the app shell and exercised directly by tests.

pub mod commands;
pub mod controller;
pub mod snapshot;

pub use commands::{Command, StartOrigin, StopOrigin};
pub use controller::{Controller, ControllerDeps, SideEffect};
pub use snapshot::AppSnapshot;

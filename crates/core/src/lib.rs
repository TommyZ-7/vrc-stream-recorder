// SPDX-License-Identifier: GPL-3.0-or-later

pub mod audio;
pub mod bitrate;
pub mod config;
pub mod encoder;
pub mod error;
pub mod filename;
pub mod i18n;
pub mod plan;
pub mod state;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

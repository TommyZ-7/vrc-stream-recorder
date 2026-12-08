// SPDX-License-Identifier: GPL-3.0-or-later

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Build script for the `spout2src` GStreamer element.
//!
//! The element is implemented in C++ starting with Task W3. Until those
//! sources exist there is nothing to compile, so this script is a no-op on
//! every platform, including the Windows CI check.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
}

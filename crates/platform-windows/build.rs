// SPDX-License-Identifier: GPL-3.0-or-later

//! Build script for the Windows platform crate.
//!
//! The immediate-mode watcher needs a lightweight Spout sender-name check.
//! On Windows this compiles the small FFI bridge plus the vendored Spout2
//! sender-name/shared-memory/utility sources into a static library. The
//! regular recording preflight still uses the `spout2src` GStreamer element.
//!
//! On every other platform this is a no-op so Linux CI can check the
//! workspace.

use std::env;
use std::path::PathBuf;

/// Vendored Spout2 sources needed by sender-name enumeration.
const SPOUT_SOURCES: &[&str] = &[
    "SpoutSenderNames.cpp",
    "SpoutSharedMemory.cpp",
    "SpoutUtils.cpp",
];

/// Windows system libraries referenced by the vendored Spout2 sources.
const SYSTEM_LIBS: &[&str] = &[
    "d3d9", "d3d11", "dxgi", "advapi32", "user32", "shell32", "shlwapi", "version",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/spout_presence.cpp");
    println!("cargo:rerun-if-changed=../../third_party/spout2/SPOUTSDK/SpoutGL");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env != "msvc" {
        panic!(
            "vrc-platform-windows uses the MSVC-only vendored Spout2 sources, \
             but the target environment is '{target_env}'"
        );
    }

    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let spout_gl = manifest_dir.join("../../third_party/spout2/SPOUTSDK/SpoutGL");

    let mut build = cc::Build::new();
    build
        .cargo_metadata(false)
        .cpp(true)
        .std("c++17")
        // Spout2 code uses try/catch in a few utility paths. Match the MSVC
        // default used by the existing spout2src build.
        .flag("/EHsc")
        .include(&spout_gl)
        .file(manifest_dir.join("src/spout_presence.cpp"))
        .files(SPOUT_SOURCES.iter().map(|name| spout_gl.join(name)));

    build.compile("vrc_spout_presence");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=vrc_spout_presence");
    for lib in SYSTEM_LIBS {
        println!("cargo:rustc-link-lib={lib}");
    }
}

// SPDX-License-Identifier: LGPL-2.1-or-later

//! Build script for the `spout2src` GStreamer element.
//!
//! On Windows this compiles the C++ element and the vendored Spout2 DirectX
//! subset into a static library with `cc`, then links that library into the
//! Rust `cdylib` with MSVC `/WHOLEARCHIVE` semantics. Without whole-archive
//! the linker would drop the plugin entry point because the Rust code never
//! references it directly.
//!
//! On every other platform this is a no-op: the element is Windows-only and
//! Linux CI still has to be able to check the workspace.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const PLUGIN_SOURCES: &[&str] = &["plugin.cpp", "spout2src.cpp"];

/// Sources listed in `third_party/spout2/CMakeLists.txt`.
const SPOUT2_SOURCES: &[&str] = &[
    "SPOUTSDK/SpoutDirectX/SpoutDX/SpoutDX.cpp",
    "SPOUTSDK/SpoutGL/SpoutSharedMemory.cpp",
    "SPOUTSDK/SpoutGL/SpoutSenderNames.cpp",
    "SPOUTSDK/SpoutGL/SpoutDirectX.cpp",
    "SPOUTSDK/SpoutGL/SpoutFrameCount.cpp",
    "SPOUTSDK/SpoutGL/SpoutCopy.cpp",
    "SPOUTSDK/SpoutGL/SpoutUtils.cpp",
];

const GSTREAMER_LIBS: &[&str] = &[
    "gstreamer-1.0",
    "gstbase-1.0",
    "gstvideo-1.0",
    "gstd3d11-1.0",
    "gobject-2.0",
    "glib-2.0",
];

const SPOUT2_SYSTEM_LIBS: &[&str] = &[
    "d3d11", "dxgi", "d3d9", "shlwapi", "shell32", "advapi32", "version", "ole32", "oleaut32",
    "uuid",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=plugin.cpp");
    println!("cargo:rerun-if-changed=spout2src.cpp");
    println!("cargo:rerun-if-changed=spout2src.h");
    println!("cargo:rerun-if-changed=../../third_party/spout2");
    println!("cargo:rerun-if-env-changed=GSTREAMER_1_0_ROOT_MSVC_X86_64");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    build_windows_plugin();
}

fn build_windows_plugin() {
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env != "msvc" {
        panic!(
            "vrc-spout2src supports only the MSVC toolchain on Windows, \
             but the target environment is '{target_env}'"
        );
    }

    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let spout2_dir = manifest_dir.join("../../third_party/spout2");
    let gstreamer_root = gstreamer_root();

    let include_dirs = [
        gstreamer_root.join("include/gstreamer-1.0"),
        gstreamer_root.join("include/glib-2.0"),
        gstreamer_root.join("lib/glib-2.0/include"),
        // gstd3d11config.h is generated into the library include directory,
        // not into the normal GStreamer header directory.
        gstreamer_root.join("lib/gstreamer-1.0/include"),
    ];
    for dir in &include_dirs {
        if !dir.is_dir() {
            panic!(
                "GStreamer development headers not found at '{}'; \
                 check GSTREAMER_1_0_ROOT_MSVC_X86_64 or pkg-config",
                dir.display()
            );
        }
    }

    validate_gstreamer_libs(&gstreamer_root);

    let mut build = cc::Build::new();
    build
        .cargo_metadata(false)
        .cpp(true)
        .std("c++17")
        // Spout2 has try/catch blocks. Match CMake's MSVC default so stack
        // unwinding works and C4530 is not emitted.
        .flag("/EHsc")
        // The GStreamer D3D11 library is explicitly marked unstable API.
        .define("GST_USE_UNSTABLE_API", None)
        .include(&include_dirs[0])
        .include(&include_dirs[1])
        .include(&include_dirs[2])
        .include(&include_dirs[3])
        .include(spout2_dir.join("SPOUTSDK/SpoutDirectX/SpoutDX"))
        .include(spout2_dir.join("SPOUTSDK/SpoutGL"))
        .files(PLUGIN_SOURCES.iter().map(|name| manifest_dir.join(name)))
        .files(SPOUT2_SOURCES.iter().map(|name| spout2_dir.join(name)));

    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let version_define = format!("\"{version}\"");
    build.define("SPOUT2SRC_VERSION", Some(version_define.as_str()));

    build.compile("gstspout2_plugin");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!(
        "cargo:rustc-link-search=native={}",
        gstreamer_root.join("lib").display()
    );
    println!(
        "cargo:rustc-link-search=native={}",
        gstreamer_root.join("lib/gstreamer-1.0").display()
    );

    for lib in GSTREAMER_LIBS.iter().chain(SPOUT2_SYSTEM_LIBS) {
        println!("cargo:rustc-link-lib={lib}");
    }

    // `cc` is configured with `cargo_metadata(false)`, so this is the only
    // link directive for the plugin archive. Whole-archive keeps
    // `gst_plugin_spout2_get_desc` (and the element type) in the final DLL.
    println!("cargo:rustc-link-arg-cdylib=/WHOLEARCHIVE:gstspout2_plugin.lib");
}

fn gstreamer_root() -> PathBuf {
    if let Some(root) = env::var_os("GSTREAMER_1_0_ROOT_MSVC_X86_64") {
        if !root.is_empty() {
            return PathBuf::from(root);
        }
    }

    // Convenience fallback for developer shells where only pkg-config is
    // configured. CI sets GSTREAMER_1_0_ROOT_MSVC_X86_64 explicitly.
    for package in ["gstreamer-d3d11-1.0", "gstreamer-1.0"] {
        let output = match Command::new("pkg-config")
            .args(["--variable=prefix", package])
            .output()
        {
            Ok(output) if output.status.success() => output,
            _ => continue,
        };
        let prefix = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !prefix.is_empty() {
            println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
            return PathBuf::from(prefix);
        }
    }

    panic!(
        "GSTREAMER_1_0_ROOT_MSVC_X86_64 must point at the GStreamer MSVC \
         x86_64 installation (the directory containing include/ and lib/), \
         or pkg-config must report gstreamer-d3d11-1.0/gstreamer-1.0"
    );
}

fn validate_gstreamer_libs(gstreamer_root: &Path) {
    let lib_dir = gstreamer_root.join("lib");
    for lib in GSTREAMER_LIBS {
        let path = lib_dir.join(format!("{lib}.lib"));
        if !path.is_file() {
            panic!(
                "GStreamer import library not found at '{}'; \
                 check GSTREAMER_1_0_ROOT_MSVC_X86_64 or pkg-config",
                path.display()
            );
        }
    }
}

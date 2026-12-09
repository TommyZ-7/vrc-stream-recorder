// SPDX-License-Identifier: LGPL-2.1-or-later

//! Inspect test for the `spout2src` GStreamer element.
//!
//! The plugin is built only on Windows. This test points GStreamer at the
//! Cargo output directory, loads the plugin, and checks the public element
//! contract from task W3: factory registration, properties, defaults, and
//! D3D11 caps.

#![cfg(windows)]

use std::ffi::OsString;
use std::path::PathBuf;

use gst::prelude::*;
use gstreamer as gst;

/// `cargo build` writes `gstspout2.dll` to the profile directory, while
/// `cargo test` writes it to the `deps` directory next to the test executable.
fn plugin_search_path() -> OsString {
    // The integration-test executable lives under target/<profile>/build,
    // not target/<profile>/deps, so walk up until the built plugin is found.
    let exe = std::env::current_exe().expect("current test executable");
    let mut dir = exe.parent().expect("test executable directory");
    for _ in 0..8 {
        if dir.join("gstspout2.dll").is_file() {
            return dir.as_os_str().to_owned();
        }
        let Some(parent) = dir.parent() else {
            break;
        };
        dir = parent;
    }

    let deps_dir = exe.parent().expect("test executable directory");
    let profile_dir = deps_dir.parent().expect("target profile directory");
    std::env::join_paths([deps_dir, profile_dir]).expect("join plugin search path")
}

fn isolated_paths() -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("vrc-spout2src-gst-{}", std::process::id()));
    let system_plugins = root.join("no-system-plugins");
    std::fs::create_dir_all(&system_plugins).expect("create isolated plugin directory");

    let registry = root.join("registry.bin");
    let _ = std::fs::remove_file(&registry);

    (registry, system_plugins)
}

#[test]
fn spout2src_is_registered_and_has_properties() {
    let search_path = plugin_search_path();
    let (registry, system_plugins) = isolated_paths();

    // SAFETY: the test process has not initialized GStreamer and no other test
    // in this binary reads or writes the environment. A fresh registry and an
    // empty system plugin path keep a stale registry from masking the plugin.
    unsafe {
        std::env::set_var("GST_PLUGIN_PATH", &search_path);
        std::env::set_var("GST_PLUGIN_PATH_1_0", &search_path);
        std::env::set_var("GST_REGISTRY", &registry);
        std::env::set_var("GST_REGISTRY_1_0", &registry);
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH", &system_plugins);
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", &system_plugins);
    }

    gst::init().expect("GStreamer initialization");

    let element = gst::ElementFactory::make("spout2src")
        .build()
        .expect("spout2src factory is registered");

    for property in [
        "sender-name",
        "framerate",
        "last-frame-time",
        "adapter-luid",
    ] {
        assert!(
            element.has_property(property),
            "missing property {property}"
        );
    }

    assert_eq!(element.property::<String>("sender-name"), "VRCSender1");
    assert_eq!(element.property::<u32>("framerate"), 60);
    assert_eq!(element.property::<u64>("last-frame-time"), 0);
    assert_eq!(element.property::<i64>("adapter-luid"), 0);

    let framerate_pspec = element
        .find_property("framerate")
        .expect("framerate property spec")
        .downcast::<gst::glib::ParamSpecUInt>()
        .expect("framerate is a uint property");
    assert_eq!(framerate_pspec.minimum(), 30, "framerate minimum");
    assert_eq!(framerate_pspec.maximum(), 60, "framerate maximum");

    for property in ["last-frame-time", "adapter-luid"] {
        let pspec = element
            .find_property(property)
            .unwrap_or_else(|| panic!("missing property spec {property}"));
        let flags = pspec.flags();
        assert!(
            flags.contains(gst::glib::ParamFlags::READABLE),
            "{property} is not readable"
        );
        assert!(
            !flags.contains(gst::glib::ParamFlags::WRITABLE),
            "{property} must be read-only"
        );
    }

    let pad = element.static_pad("src").expect("spout2src has a src pad");
    let caps = pad.pad_template_caps().to_string();

    assert!(
        caps.contains("memory:D3D11Memory"),
        "caps are not D3D11 caps: {caps}"
    );
    for format in ["BGRA", "RGBA"] {
        assert!(caps.contains(format), "caps are missing {format}: {caps}");
    }
    assert!(
        !caps.contains("BGRx"),
        "BGRx must not be advertised (DXGI 88 mismatch): {caps}"
    );
    for dimension in ["720", "3840", "2160"] {
        assert!(
            caps.contains(dimension),
            "caps are missing dimension {dimension}: {caps}"
        );
    }
    for frame_rate in ["30/1", "60/1"] {
        assert!(
            caps.contains(frame_rate),
            "caps are missing framerate {frame_rate}: {caps}"
        );
    }
}

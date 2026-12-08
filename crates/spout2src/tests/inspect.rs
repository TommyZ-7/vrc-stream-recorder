// SPDX-License-Identifier: LGPL-2.1-or-later

//! Inspect test for the `spout2src` GStreamer element.
//!
//! The plugin is built only on Windows. This test points GStreamer at the
//! Cargo output directory, loads the plugin, and checks the public element
//! contract from task W3: factory registration, properties, defaults, and
//! D3D11 caps.

#![cfg(windows)]

use std::ffi::OsString;

use gst::prelude::*;
use gstreamer as gst;

/// `cargo build` writes `gstspout2.dll` to the profile directory, while
/// `cargo test` writes it to the `deps` directory next to the test executable.
fn plugin_search_path() -> OsString {
    let exe = std::env::current_exe().expect("current test executable");
    let deps_dir = exe.parent().expect("test executable directory");
    let profile_dir = deps_dir.parent().expect("target profile directory");

    std::env::join_paths([deps_dir, profile_dir]).expect("join plugin search path")
}

#[test]
fn spout2src_is_registered_and_has_properties() {
    let search_path = plugin_search_path();

    // SAFETY: the test process has not initialized GStreamer and no other test
    // in this binary reads or writes the environment.
    unsafe {
        std::env::set_var("GST_PLUGIN_PATH", search_path);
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
    for format in ["BGRA", "RGBA", "BGRx"] {
        assert!(caps.contains(format), "caps are missing {format}: {caps}");
    }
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

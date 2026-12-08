// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared helpers for integration tests that build GStreamer pipelines.

use std::path::Path;

use gst::glib::Value;
use gst::prelude::*;
use gstreamer as gst;

pub mod fake;

/// Create an element and set every property in `props`.
///
/// Panics with the element and property name when creation or a property set
/// fails, so a broken fixture is reported at the exact call site.
pub fn element(name: &str, props: &[(&str, Value)]) -> gst::Element {
    let element = gst::ElementFactory::make(name)
        .build()
        .unwrap_or_else(|err| panic!("failed to create element `{name}`: {err}"));

    for (property, value) in props {
        // gstreamer-rs property setters panic instead of returning an error, so
        // catch the panic to report which element and property failed.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            element.set_property(property, value);
        }));
        if result.is_err() {
            panic!("failed to set `{name}.{property}`");
        }
    }

    element
}

/// Link `src` to `sink`, panicking with both element names on failure.
///
/// Integration tests use this instead of `gst::Element::link` so a broken
/// fixture reports which two elements failed to negotiate.
pub fn link<S: IsA<gst::Element>, D: IsA<gst::Element>>(src: &S, sink: &D) {
    let src = src.upcast_ref();
    let sink = sink.upcast_ref();
    if let Err(err) = src.link(sink) {
        panic!(
            "failed to link `{}` to `{}`: {err}",
            src.name(),
            sink.name()
        );
    }
}

/// Run `ffprobe` on `path` and return its JSON output.
pub fn ffprobe_json(path: &Path) -> serde_json::Value {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .unwrap_or_else(|err| panic!("failed to run ffprobe on `{}`: {err}", path.display()));

    assert!(
        output.status.success(),
        "ffprobe failed on `{}`: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );

    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("ffprobe output for `{}` is not JSON: {err}", path.display()))
}

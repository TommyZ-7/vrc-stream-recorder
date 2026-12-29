// SPDX-License-Identifier: GPL-3.0-or-later

//! Static regression checks for Linux package runtime contents.
//!
//! The Linux recording pipeline imports Spout2PW DMA-BUF frames through
//! `glupload ! gldownload`. Every Linux package must therefore ship the
//! GStreamer OpenGL plugin and treat both elements as required.

use vrc_core::encoder::Platform;

const PLUGIN_LIST: &str = include_str!("../../../packaging/linux/gstreamer-plugins.txt");
const BUNDLED_LIBRARIES: &str = include_str!("../../../packaging/linux/BUNDLED_LIBRARIES.txt");
const BUILD_GSTREAMER: &str = include_str!("../../../scripts/build-gstreamer-linux.sh");
const CHECK_PACKAGES: &str = include_str!("../../../scripts/check-linux-packages.sh");

#[test]
fn linux_required_elements_include_gl_dma_buf_path() {
    let required = vrc_gstpipe::required_elements(Platform::Linux);
    assert!(required.contains(&"glupload"), "{required:?}");
    assert!(required.contains(&"gldownload"), "{required:?}");

    let optional = vrc_gstpipe::optional_elements(Platform::Linux);
    assert!(!optional.contains(&"glupload"), "{optional:?}");
    assert!(!optional.contains(&"gldownload"), "{optional:?}");
}

#[test]
fn linux_plugin_manifest_bundles_opengl_plugin() {
    assert!(
        PLUGIN_LIST
            .lines()
            .any(|line| line.trim() == "libgstopengl.so"),
        "packaging/linux/gstreamer-plugins.txt must bundle libgstopengl.so"
    );
    assert!(
        BUNDLED_LIBRARIES.contains("libgstopengl.so"),
        "packaging/linux/BUNDLED_LIBRARIES.txt must inventory libgstopengl.so"
    );
    assert!(
        CHECK_PACKAGES.contains("libgstopengl.so"),
        "scripts/check-linux-packages.sh must require libgstopengl.so"
    );
}

#[test]
fn portable_prefix_build_enables_and_verifies_opengl_plugin() {
    let base_start = BUILD_GSTREAMER
        .find("build_module gst-plugins-base")
        .expect("gst-plugins-base build invocation");
    let base_end = BUILD_GSTREAMER[base_start..]
        .find("build_module gst-plugins-good")
        .map(|offset| base_start + offset)
        .expect("gst-plugins-good build invocation follows gst-plugins-base");
    let base_options = &BUILD_GSTREAMER[base_start..base_end];

    assert!(
        base_options.contains("-Dgl=enabled"),
        "gst-plugins-base must build the OpenGL plugin"
    );
    assert!(
        !base_options.contains("-Dgl=disabled"),
        "gst-plugins-base must not disable OpenGL"
    );
    assert!(
        BUILD_GSTREAMER.contains("glupload") && BUILD_GSTREAMER.contains("gldownload"),
        "scripts/build-gstreamer-linux.sh must verify glupload and gldownload"
    );
}

// SPDX-License-Identifier: LGPL-2.1-or-later

//! Manual receive test for `spout2src`.
//!
//! This test needs a real Windows GPU, a working Spout2 shared texture, and
//! `spout2-test-sender.exe`. It is ignored by default because GitHub Actions
//! runners cannot provide that environment.
//!
//! To run it manually:
//!
//! ```text
//! cargo build -p vrc-spout2src
//! cargo test -p vrc-spout2src --test receive -- --ignored
//! ```
//!
//! By default the test looks for
//! `build-spout2-sender/Release/spout2-test-sender.exe`. Set
//! `SPOUT2_TEST_SENDER` to override the path.

#![cfg(windows)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gst::prelude::*;
use gstreamer as gst;

struct SenderGuard {
    child: Child,
}

impl SenderGuard {
    fn start(path: &Path) -> Self {
        let child = Command::new(path)
            .args([
                "--sender",
                "VRCSender1",
                "--width",
                "1920",
                "--height",
                "1080",
                "--fps",
                "60",
                "--seconds",
                "15",
            ])
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|error| {
                panic!(
                    "failed to start spout2-test-sender at {}: {error}",
                    path.display()
                )
            });

        // Give the sender time to create its shared texture before the
        // pipeline queries the sender name.
        std::thread::sleep(Duration::from_millis(1500));

        Self { child }
    }
}

impl Drop for SenderGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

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

fn sender_path() -> PathBuf {
    if let Some(path) = std::env::var_os("SPOUT2_TEST_SENDER") {
        return PathBuf::from(path);
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let candidates = [
        manifest_dir.join("../../build-spout2-sender/Release/spout2-test-sender.exe"),
        manifest_dir.join("../../build-spout2-sender/spout2-test-sender.exe"),
    ];

    candidates
        .iter()
        .find(|path| path.is_file())
        .cloned()
        .unwrap_or_else(|| candidates[0].clone())
}

#[test]
#[ignore = "requires spout2-test-sender"]
fn receives_1080p_bgra_frames() {
    let sender_path = sender_path();
    assert!(
        sender_path.is_file(),
        "spout2-test-sender not found at {}; set SPOUT2_TEST_SENDER or build \
         tools/spout2-test-sender",
        sender_path.display()
    );

    let _sender = SenderGuard::start(&sender_path);

    let search_path = plugin_search_path();
    let registry = std::env::temp_dir().join(format!(
        "vrc-spout2src-receive-registry-{}.bin",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&registry);

    // SAFETY: this integration test is a single test in its own process and
    // has not initialized GStreamer yet.
    unsafe {
        std::env::set_var("GST_PLUGIN_PATH", &search_path);
        std::env::set_var("GST_PLUGIN_PATH_1_0", &search_path);
        std::env::set_var("GST_REGISTRY", &registry);
        std::env::set_var("GST_REGISTRY_1_0", &registry);
        // GST_PLUGIN_SYSTEM_PATH is deliberately left alone: d3d11convert,
        // fakesink, and the core elements come from the GStreamer install.
    }

    gst::init().expect("GStreamer initialization");

    let pipeline = gst::parse::launch(
        "spout2src name=src sender-name=VRCSender1 ! \
         video/x-raw(memory:D3D11Memory) ! \
         d3d11convert ! video/x-raw,format=NV12 ! \
         fakesink name=sink sync=false num-buffers=30",
    )
    .expect("receive pipeline parses")
    .downcast::<gst::Pipeline>()
    .expect("receive pipeline is a GstPipeline");

    let sink = pipeline.by_name("sink").expect("fakesink is named sink");
    let sinkpad = sink.static_pad("sink").expect("fakesink has a sink pad");
    let buffers = Arc::new(AtomicUsize::new(0));
    let probe_buffers = buffers.clone();

    let probe = sinkpad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        probe_buffers.fetch_add(1, Ordering::SeqCst);
        gst::PadProbeReturn::Ok
    });
    assert!(probe.is_some(), "failed to install buffer probe");

    pipeline
        .set_state(gst::State::Playing)
        .expect("pipeline plays");

    let bus = pipeline.bus().expect("pipeline bus");
    let message = match bus.timed_pop_filtered(
        gst::ClockTime::from_seconds(20),
        &[gst::MessageType::Eos, gst::MessageType::Error],
    ) {
        Some(message) => message,
        None => {
            let _ = pipeline.set_state(gst::State::Null);
            panic!(
                "receive pipeline timed out after {} buffers",
                buffers.load(Ordering::SeqCst)
            );
        }
    };

    pipeline
        .set_state(gst::State::Null)
        .expect("pipeline stops");

    match message.view() {
        gst::MessageView::Eos(_) => {}
        gst::MessageView::Error(error) => {
            panic!(
                "receive pipeline failed: {} ({:?})",
                error.error(),
                error.debug()
            );
        }
        _ => panic!("unexpected pipeline message: {:?}", message.type_()),
    }

    let received = buffers.load(Ordering::SeqCst);
    assert!(
        received >= 30,
        "expected at least 30 output buffers, received {received}"
    );
}

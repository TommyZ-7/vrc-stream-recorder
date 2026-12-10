// SPDX-License-Identifier: LGPL-2.1-or-later

//! Host-side syntax/policy test for `receive_policy.h`.
//!
//! The element itself is Windows-only, but the heartbeat policy is pure C++.
//! Compiling and running it here catches policy regressions on Linux CI even
//! though the real Spout receiver cannot run on the host.

#![cfg(not(windows))]

use std::path::PathBuf;
use std::process::Command;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn receive_policy_cpp_unit_tests_pass() {
    let compiler = std::env::var_os("CXX").unwrap_or_else(|| "c++".into());
    let source = manifest_dir().join("tests/receive_policy.cpp");
    let include = manifest_dir();
    let dir = tempfile::tempdir().expect("create compiler temp directory");
    let executable = dir.path().join("receive_policy");

    let compile = Command::new(&compiler)
        .arg("-std=c++17")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg(format!("-I{}", include.display()))
        .arg(&source)
        .arg("-o")
        .arg(&executable)
        .status();
    let status = match compile {
        Ok(status) => status,
        Err(err) => {
            eprintln!(
                "skipping receive_policy C++ test: cannot run {}: {err}",
                compiler.to_string_lossy()
            );
            return;
        }
    };
    assert!(
        status.success(),
        "receive_policy.cpp failed to compile with {}",
        compiler.to_string_lossy()
    );

    let run = Command::new(&executable)
        .output()
        .expect("run receive_policy test");
    assert!(
        run.status.success(),
        "receive_policy test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

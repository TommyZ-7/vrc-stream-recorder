// SPDX-License-Identifier: GPL-3.0-or-later

//! Embed the release public key and refuse release builds without one.

use std::env;

fn main() {
    println!("cargo:rerun-if-env-changed=UPDATE_PUBLIC_KEY");
    println!("cargo:rerun-if-changed=dev-public-key.txt");

    let configured = env::var("UPDATE_PUBLIC_KEY")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let release = env::var("PROFILE").as_deref() == Ok("release");
    let allow_dev_key = env::var_os("CARGO_FEATURE_DEV_KEY").is_some();

    if let Some(keys) = configured {
        // May be a comma-separated trusted set during key rotation.
        println!("cargo:rustc-env=VRC_UPDATE_PUBLIC_KEY={keys}");
    } else if release && !allow_dev_key {
        panic!(
            "UPDATE_PUBLIC_KEY is required for release builds. Set it to a comma-separated \
             list of base64 Ed25519 public keys, or build with --features dev-key only for \
             development. A release build must never silently trust the development key."
        );
    }
}

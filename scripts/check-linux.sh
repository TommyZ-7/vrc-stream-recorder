#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Run the full Linux verification used by CI and local acceptance.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

echo "==> cargo fmt --check"
cargo fmt --check

echo "==> cargo clippy --workspace --all-targets -- -D warnings"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> cargo test --workspace -- --test-threads=1"
# The real-GStreamer controller_split tests have a pre-existing parallel
# flake; keep the workspace suite single-threaded.
cargo test --workspace -- --test-threads=1

echo "==> cargo test -p vrc-app --features test-source --test process_split -- --test-threads=1"
cargo test -p vrc-app --features test-source --test process_split -- --test-threads=1

echo "==> cargo run -p vrc-app -- --check"
cargo run -p vrc-app -- --check

# Recording Start Failure Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Determine why recording start always fails on Linux and Windows even when a video source exists, pin the failure at its real boundary with a regression test, and make recording start and finalize an MP4 with both synthetic and real inputs.

**Architecture:** This plan runs before the daemon / GUI split and keeps the current single-process layout. Use the existing `--check`, `--debug`, diagnostics ring buffer, test-source mode, GStreamer pipeline tests, and real-input acceptance scripts to separate a shared engine/controller fault from an OS capture or packaging fault. Every fix is preceded by a failing regression test at the boundary where the start actually fails; hardware-only checks require recorded acceptance evidence instead of a guessed code change.

**Tech Stack:** Rust 1.85+ (edition 2024), GStreamer 1.24 API with the bundled 1.28 runtime, x264 / AAC, PipeWire / Spout2PW on Linux, Spout2 / D3D11 on Windows, crossbeam-channel, cargo tests, existing acceptance scripts.

**Spec:** `docs/superpowers/specs/2026-12-21-daemon-gui-separation-design.md`, `docs/vrc-stream-recorder-requirements.md`, `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`

## Global Constraints

- Do not start the daemon / GUI split in this plan. Fix the current single-process start path first.
- No log files in the product. Use the in-memory diagnostics buffer and `--debug` stderr only.
- SDR only. HDR inputs still fail start with a notification; do not add tone mapping.
- Do not work around the failure by disabling audio, disabling encoder probes, forcing one encoder, lowering the disk threshold, or swallowing probe errors unless the evidence proves the existing check itself is wrong.
- Preserve failed-start cleanup: no zero-byte or header-only MP4 may remain, OSC REC must return to false, and the tray/UI must receive a start-failure notification with the failing detail.
- Keep Linux and Windows behavior aligned. A fix in shared `vrc-core` / `vrc-gstpipe` / `vrc-app` code must be covered on both platforms; an OS adapter fix needs its own platform evidence.
- Keep the bundled GStreamer runtime and packaging layout unchanged unless evidence shows the runtime path is the root cause.
- `--test-source` behavior is currently unverified; do not assume real-input failure reproduces there or vice versa.
- Product code, comments, and tests are in English. User-facing docs remain in Japanese.
- Do not claim a hardware-dependent check passed without the actual OS/device evidence.

## Review Focus

- **Synthetic input vs real input:** `--test-source` may succeed while real PipeWire / Spout input fails (or the opposite). Record both results before choosing which subsystem to edit.
- **Failure step visibility:** A failure during video probe, audio probe, disk check, encoder resolution, pipeline build, preroll, playing, first video buffer, or finalization must be identifiable from `--debug` / diagnostics. Do not replace distinct errors with a generic “failed to start”.
- **All start origins:** Manual UI/tray start, OSC REC, and immediate mode all funnel through the controller; verify the fix at the controller boundary rather than only through one call site.
- **Encoder fallback / probe ordering:** Automatic mode tries candidates in table order and manual mode never falls back. A probe that times out or a failed first buffer must not be masked, and one bad encoder must not hide a working candidate.
- **Cleanup on failure:** Any partially opened output file and any active engine left after a failed start must be cleaned up; stopping a recording after the fix must produce a valid fragmented MP4.
- **Build/runtime mismatch:** The packaged binary may fail because of plugin search paths, missing runtime libraries, or a stale `GST_PLUGIN_PATH`. Check the packaged runtime before changing capture code.

## Task 1: Capture Reproduction Evidence and Isolate the Failing Stage

**Files:**
- Inspect: `crates/app/src/controller.rs` (`start`, `preflight_and_start`, `fail_start`)
- Inspect: `crates/app/src/platform_linux.rs`, `crates/app/src/platform_windows.rs`
- Inspect: `crates/platform-linux/src/video.rs`, `crates/platform-linux/src/audio.rs`, `crates/platform-linux/src/vrchat_audio.rs`
- Inspect: `crates/platform-windows/src/spout.rs`, `crates/platform-windows/src/audio.rs`
- Inspect: `crates/gstpipe/src/engine.rs`, `crates/gstpipe/src/video.rs`, `crates/gstpipe/src/audio.rs`, `crates/gstpipe/src/encoder.rs`
- Evidence destination: PR description / execution notes; do not commit logs or add a log file to the product.

**Interfaces:**
- Consumes: existing `vrc-stream-recorder --check`, `--debug`, `--test-source`, `--autostart`, OSC/tray/UI start actions, and `docs/acceptance.md`.
- Produces: a completed evidence table that names the exact failing stage, error text, input mode, OS, build/package form, and whether the failure happens before or after a pipeline is built.

- [ ] **Step 1: Run the existing automated baseline**

Run and save only the pass/fail summary:

```bash
cargo test --workspace -- --test-threads=1
```

On Linux also run the live end-to-end and the environment report:

```bash
cargo test -p vrc-app --test end_to_end_linux -- --test-threads=1
cargo run -p vrc-app --features test-source -- --check
```

On Windows run the checks from `.github/workflows/windows.yml` (or the same commands locally) and:

```powershell
cargo run -p vrc-app --features test-source -- --check
```

Expected: record whether baseline tests pass. If `end_to_end_linux` already fails, its error is the first root-cause clue and takes priority over manual reproduction.

- [ ] **Step 2: Reproduce with `--test-source` on both OSes**

Build a debug `test-source` binary and launch it with debug diagnostics. On Linux, run the current app in a desktop session with a temporary config/output directory if possible:

```bash
cargo run -p vrc-app --features test-source -- --test-source --debug --show-settings
```

On Windows (PowerShell, from a terminal or debug build):

```powershell
cargo run -p vrc-app --features test-source -- --test-source --debug --show-settings
```

For each OS, trigger Start from every available origin (settings window button, tray menu, OSC REC if enabled), and capture:
- the `start:` diagnostic lines from video probe through pipeline/file open,
- the exact `recording start failed: ...` message and its stage,
- the UI/Error snapshot detail and whether a notification appeared,
- whether any output file was created and removed,
- `--check` output and the GStreamer runtime path.

If the settings window cannot be closed because of the separate close-freeze bug, terminate the test process after recording the evidence. Do not mix that bug into this task.

- [ ] **Step 3: Reproduce with real inputs on both OSes**

Repeat the same start-origin matrix with the real input on each OS:
- Linux: VRChat camera via Spout2PW / PipeWire `VRCSender1`, plus real VRChat audio / microphone state.
- Windows: VRChat Spout2 `VRCSender1`, plus real WASAPI VRChat audio / microphone state.

Also run `--check` from the installed/package form (not only `cargo run`) so a bundled-plugin or plugin-path failure is visible. Capture the same evidence fields as Step 2. Note whether the failure is identical for all origins and for both `--test-source` and real input.

- [ ] **Step 4: Classify the failure from evidence**

Fill in this table in the execution notes (one row per OS × input mode):

| OS | Input | Failure stage (`VideoProbe` / `AudioProbe` / `Disk` / `EncoderProbe` / `PipelineBuild` / `Preroll` / `Play` / `FirstVideoBuffer` / `Finalize`) | Exact error text | Packaged vs dev build | Reproducible in automated test? |
|---|---|---|---|---|---|
| Linux | test-source | | | | |
| Linux | real | | | | |
| Windows | test-source | | | | |
| Windows | real | | | | |

Decision rules:
- If `--test-source` also fails on both OSes, start from the shared controller / `vrc-gstpipe` candidate in Task 2.
- If only real input fails, inspect the OS capture adapter and packaging path first; check whether the Common `vrc-gstpipe` engine succeeds with a fake platform source on the same OS.
- If dev builds succeed but packaged builds fail, treat plugin/runtime path and `--check` reporting as the first suspect.
- If some origins fail and others succeed, inspect origin-specific gating in `controller.rs` / `shell.rs` (immediate mode, OSC mapping, UI action forwarding) before touching capture code.

- [ ] **Step 5: Stop if evidence requires a user environment that is unavailable**

If an OS or real-input environment cannot be exercised in the current session, do not invent a root cause. Record the unverified cell as “未検証”, add the exact command/manual step needed, and continue only with the cells that have evidence. A later fix for an unverified cell is not complete until that evidence is added.

- [ ] **Step 6: Commit no code**

This task only records evidence. If temporary files were created outside the repo, remove them. Do not commit debug logs.

## Task 2: Pin the Failure Boundary with a Failing Regression Test

**Files (choose the row matching Task 1's evidence; list the exact chosen files in the commit message):**
- Controller / preflight / origin gating:
  - Test: `crates/app/tests/controller_start_stop.rs`, new `crates/app/tests/start_preflight.rs`
  - Reference: `crates/app/src/controller.rs`, `crates/app/src/shell.rs`, `crates/app/src/commands.rs`
- Video/audio/encoder/pipeline engine:
  - Test: `crates/gstpipe/tests/video_pipeline.rs`, `crates/gstpipe/tests/audio_pipeline.rs`, `crates/gstpipe/tests/audio_tracks.rs`, `crates/gstpipe/tests/encoder_selection.rs`, `crates/gstpipe/tests/engine.rs`
  - Reference: `crates/gstpipe/src/engine.rs`, `crates/gstpipe/src/video.rs`, `crates/gstpipe/src/audio.rs`, `crates/gstpipe/src/encoder.rs`
- Linux capture adapter:
  - Test/reference: `crates/platform-linux/src/video.rs`, `crates/platform-linux/src/audio.rs`, `crates/platform-linux/src/vrchat_audio.rs`, `crates/platform-linux/tests/vrchat_audio_pw.rs`
- Windows capture adapter:
  - Test/reference: `crates/platform-windows/src/spout.rs`, `crates/platform-windows/src/audio.rs`, `crates/app/tests/windows_platform.rs`
  - CI: `.github/workflows/windows.yml` if a new Windows-only test must run there
- Packaging / bundled runtime / `--check`:
  - Test/reference: `crates/app/tests/windows_platform.rs`, `crates/platform-linux/src/video.rs` / `crates/app/src/platform_linux.rs` check helpers, `scripts/check-linux-packages.sh`, `scripts/check-windows-stage.ps1`, `scripts/stage-windows.ps1`

**Interfaces:**
- Consumes: the failing stage and exact error from Task 1.
- Produces: at least one deterministic regression test (or, for a strictly hardware-gated stage, a deterministic boundary test plus an explicit manual acceptance row) that fails on the current code for the same reason as the reported bug.

- [ ] **Step 1: Write the failing test at the observed boundary**

Choose the narrowest test that reproduces the observed failure:
- For a controller/preflight failure, construct `Controller` with fakes that expose the same failing probe/state and assert the current wrong outcome (e.g. wrong stage, missing notification, leaked engine, or rejected valid start). The test must assert the expected fixed behavior, not merely `is_err()`.
- For a GStreamer pipeline failure, use `videotestsrc` / `audiotestsrc` or `vrc_test_support` sources with the real `GstEngine` at the smallest configuration that triggers the bug. Assert `start` returns `Ok` and `stop` finalizes a file whose ffprobe result has the expected video and audio streams. Reuse the existing `end_to_end_linux.rs` / `gstpipe/tests` helpers instead of adding a second harness.
- For a Linux adapter failure, prefer a `pw-dump` fixture or captured metadata test for parsing/selection/validation bugs. If the failure is inside a live PipeWire element, add a deterministic probe/command-construction test and a scripted acceptance case, and state why CI cannot run the live part.
- For a Windows adapter failure, add a pure parser/validation test where possible and a `windows_platform` / `windows.yml` test where the sender or WASAPI path is available. If it needs a live VRChat sender, record the exact hardware test command and do not mark it verified until the Windows machine runs it.
- For a packaging/runtime failure, add a check against the staged/installed tree (plugin lookup result, required element report, or `--check` exit code) that fails with the old layout and passes with the fix.

Write the test in the existing style and make sure failure output includes the actual error detail rather than only a boolean.

- [ ] **Step 2: Run the new test and verify it fails for the reported reason**

Run the focused test command (Linux examples):

```bash
cargo test -p vrc-app --test controller_start_stop -- --test-threads=1
cargo test -p vrc-gstpipe --test engine -- --test-threads=1
cargo test -p vrc-platform-linux video::tests -- --test-threads=1
```

On Windows use the corresponding `cargo test -p vrc-app --test windows_platform -- --test-threads=1` or the package test command added to `windows.yml`.

Expected: FAIL with the same stage/error or the same invalid outcome observed in Task 1. If the test passes before any fix, it is not pinning the bug; move to the actual failing boundary or strengthen it until it fails for the observed reason.

- [ ] **Step 3: Commit the failing regression test separately**

```bash
git add <chosen test and fixture files>
git commit -m "test: reproduce recording start failure on <platform/input>"
```

## Task 3: Fix the Root Cause with the Smallest Change

**Files:**
- Modify: the implementation files identified in Task 2 (only those needed by the proven cause).

**Interfaces:**
- Consumes: the failing regression test from Task 2 and the evidence table from Task 1.
- Produces: the failing test passes; start succeeds through every previously failing origin/input, and failure paths still clean up and report the exact stage.

- [ ] **Step 1: Apply the minimal fix at the proven cause**

Examples of the kind of change the evidence may justify (choose only what the evidence supports; do not apply all blindly):
- Correct a wrong property, caps field, or pipeline link/order in `vrc-gstpipe` or an OS capture adapter.
- Correct a wrong preflight check/order or missing cleanup in `controller.rs`.
- Correct a wrong command-line/runtime path or plugin lookup in `platform_linux.rs` / `platform_windows.rs` / packaging scripts.
- Preserve explicit error variants and the failing step detail; never collapse a specific probe/pipeline error into a generic one.
- If the fix needs multiple independent causes (for example a shared pipeline bug plus a Windows adapter bug), implement and commit each behind its own failing test.

Do not add retries that hide a broken probe, do not disable audio checks, and do not remove HDR rejection or the manual-encoder no-fallback rule.

- [ ] **Step 2: Run the new regression test**

```bash
cargo test -p <crate> --test <test_name> -- --test-threads=1
```

Expected: PASS.

- [ ] **Step 3: Run the adjacent test suites**

Run the relevant crate tests plus the controller start/stop suite:

```bash
cargo test -p vrc-core
cargo test -p vrc-platform
cargo test -p vrc-gstpipe -- --test-threads=1
cargo test -p vrc-app --test controller_start_stop -- --test-threads=1
cargo test -p vrc-app --test controller_osc -- --test-threads=1
```

On Windows also run:

```powershell
cargo test -p vrc-app --test windows_platform -- --test-threads=1
cargo test -p vrc-app --test windows_platform --features test-source -- --test-threads=1
```

Expected: all PASS, with any platform-only tests reported separately if the OS cannot run them.

- [ ] **Step 4: Commit the fix**

```bash
git add <implementation files>
git commit -m "fix: <specific recording start failure>"
```

## Task 4: Verify Start-to-Finalize on Linux and Windows

**Files:**
- Modify (only if verification reveals a missing regression): the relevant tests from Task 2.
- Modify: `docs/acceptance.md` (record the verified rows/evidence and any remaining unverified hardware rows).

**Interfaces:**
- Consumes: the Task 3 fix and existing end-to-end / acceptance tooling.
- Produces: recorded evidence that both `--test-source` and real input can start, record, stop, and produce a valid MP4 on each OS, or an explicit unverified list with commands.

- [ ] **Step 1: Run the Linux live end-to-end test**

```bash
cargo test -p vrc-app --test end_to_end_linux -- --test-threads=1
```

Expected: PASS; the test records with the real `GstEngine` and x264/AAC and verifies the finalized file.

- [ ] **Step 2: Run the real app with test-source and real input on Linux**

With the fixed binary:
1. Start with `--test-source --debug` (or test-source feature build), start from settings, tray, and OSC if available; wait a few seconds; stop; confirm the MP4 exists, is non-empty, and `ffprobe` shows the expected video/audio streams and duration.
2. Repeat with real VRChat Spout2PW / PipeWire input and audio. Confirm no error notification remains and the file finalizes.
3. Trigger an intentional failure (e.g. stop the sender before start) and confirm no empty file remains and OSC REC returns false.

- [ ] **Step 3: Run the Windows verification and acceptance script**

On a Windows 11 machine (or the project’s Windows CI plus real device):
1. Run the Windows CI test commands from `.github/workflows/windows.yml`.
2. Run the installed/staged app with `--test-source --debug` and repeat the start/stop/ffprobe check from all origins.
3. Repeat with real VRChat Spout2 input and WASAPI audio.
4. Run the existing Windows acceptance script / checklist for the recording start section. Record the exact build, GPU/encoder, agent outcome, and any remaining unverified items.

If a real Windows machine is not available in the execution session, mark that row as **未検証** in `docs/acceptance.md` and report the exact commands required; do not claim it passed.

- [ ] **Step 4: Update `docs/acceptance.md` with the result**

Add or update the relevant start / finalize rows, including the root cause summary, the regression test name(s), and whether each OS/input mode was verified automatically or manually.

- [ ] **Step 5: Commit the acceptance update**

```bash
git add docs/acceptance.md
git commit -m "docs: record recording start verification"
```

## Task 5: Final Regression and Quality Gate

**Files:**
- No new production files unless a failing test is found.

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces: clean formatting, lint, tests, and a concise result summary.

- [ ] **Step 1: Run formatting and lint**

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

Expected: PASS (fix any warnings introduced by the change).

- [ ] **Step 2: Run the full Linux workspace tests**

```bash
cargo test --workspace -- --test-threads=1
```

Expected: PASS.

- [ ] **Step 3: Run Windows CI-equivalent tests**

Run the Windows jobs/commands from `.github/workflows/windows.yml` on Windows (including `vrc-ipc`, `vrc-app`, `vrc-gstpipe`, `windows_platform`, and `--features test-source`). Expected: PASS, or record the exact unavailable environment as unverified.

- [ ] **Step 4: Report results and remaining unverified items**

Summarize the root cause, the regression tests added, commands run, and any real-hardware checks that still require the user. Do not begin the GUI close fix or process split until this plan’s acceptance is confirmed.

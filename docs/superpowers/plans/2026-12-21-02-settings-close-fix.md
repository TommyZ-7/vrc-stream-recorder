# Settings Window Close Freeze Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make closing the settings window complete promptly on both Linux and Windows in every state (idle, recording, after Save, first run, tray Quit, OS window close), with a regression test or recorded native acceptance check at the proven blocking boundary.

**Architecture:** This plan runs after the recording-start fix and before the daemon / GUI split. First capture whether the native window fails to return from `eframe::run_native` (eframe / winit / GL / window-system layer inside the same process as GStreamer/GLib) or gets stuck after return in shell close orchestration (`finish_settings_window`, save wait, config reload / OSC restart, queue draining, tray / D-Bus / joins). Then add a failing regression at that boundary and make the close path non-blocking and bounded. Do not rely on the later process split to hide this defect.

**Tech Stack:** Rust 1.85+, eframe 0.32 / egui / winit, Linux X11/Wayland + ksni D-Bus / tray, Windows Win32 tray + message loop, GStreamer 1.28 runtime, crossbeam-channel, cargo tests, platform acceptance scripts.

**Spec:** `docs/superpowers/specs/2026-12-21-daemon-gui-separation-design.md`, `docs/vrc-stream-recorder-requirements.md`, `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`

## Global Constraints

- Do not start the daemon / GUI split in this plan.
- The window must close on both Linux and Windows for: the UI Close button, the OS window close button, Save followed immediately by Close, first-run close, tray Quit / terminating signal while the window is open, and close while recording or while a start/stop is in progress.
- Closing the settings window must leave the application and any active recording running in the tray; it must never stop or interrupt recording.
- No unbounded waits on the UI thread or in close handling. Save acknowledgement, OSC restart, autostart, tray/D-Bus updates, and thread joins must be bounded or moved off the UI path.
- No log files. Temporary/permanent diagnostics use the existing ring buffer and `--debug` stderr only.
- Preserve the existing settings, save, first-run, tray, OSC, and startup semantics.
- Keep code/comments/tests in English; user-facing docs remain Japanese.
- A native window close that cannot be automated in CI must be verified on both OSes and recorded as manual acceptance evidence, not assumed fixed from unit tests.

## Review Focus

- **Before vs after `run_native` returns:** A hang inside the eframe/winit event loop is a different bug from a hang in shell post-window cleanup. Capture a stack before editing.
- **OS window close vs UI Close button:** The title-bar close event and the in-window Close button take different paths; test both. Also verify Close after clicking Save, when `save_requested` is set.
- **Close during recording:** Closing the window must not send Quit/Stop or wait for controller pipeline work; recording must continue after the window disappears.
- **Tray / Quit / signal interaction:** Closing the window via tray Quit or SIGTERM while eframe blocks the main thread must still terminate/bound cleanly without a second loop or hidden window.
- **Blocking post-window work:** `finish_settings_window`, save acknowledgement timeout, `reload_config` (OSC restart, autostart), draining queued effects, tray model pushes, tray bridge joins, and shutdown joins are the first places to check after `run_native` returns.
- **Same-process runtime teardown:** Check whether eframe/winit/GL teardown interacts badly with GStreamer/GLib, tray threads, or notification threads on both Linux and Windows; fix the real interaction rather than disabling tray/recording.

## Task 1: Reproduce and Locate the Exact Hang Point

**Files:**
- Inspect: `crates/ui/src/app.rs` (Close button, `SettingsApp::update`, `run_settings_with_config`)
- Inspect: `crates/ui/src/lib.rs` (`request_close`, `SharedUiContext`)
- Inspect: `crates/app/src/shell.rs` (`open_settings`, `finish_settings_window`, `await_config_save_ack`, `reload_config`, `restart_osc_if_changed`, `drain_queued_after_window`, `shutdown`, UI action / tray / signal bridges)
- Inspect: `crates/app/src/main.rs` (launch, signal bridges, tray setup)
- Inspect: `crates/app/src/platform_linux.rs` / `crates/platform-linux/src/tray.rs`, `crates/app/src/platform_windows.rs` / `crates/platform-windows/src/tray.rs`
- Inspect: `crates/app/tests/app_shell.rs` and shell unit tests (existing close/save-wait/quit tests)
- Evidence destination: execution notes / PR description; do not commit stack dumps or add log files to the product.

**Interfaces:**
- Consumes: current debug binary (preferably with `--test-source` so recording does not require VRChat), `--debug`, settings window, tray, and OS debugging tools.
- Produces: a completed matrix naming whether the process hangs before or after `run_native` returns, the blocking function/thread from a stack sample, and the exact close paths that reproduce it.

- [ ] **Step 1: Run the existing related tests as baseline**

```bash
cargo test -p vrc-app --lib -- --test-threads=1
cargo test -p vrc-app --test app_shell -- --test-threads=1
cargo test -p vrc-app --test update_guard -- --test-threads=1
cargo test -p vrc-ui
```

Expected: record the baseline pass/fail list. Note that existing tests cover save-close waits and tray/OSC behavior with fake windows; they do not prove a real native window closes.

- [ ] **Step 2: Add temporary or permanent close-stage diagnostics**

Add `log::info!`/`log::debug!` lines (visible with `--debug`, no log files) at these points if not already observable:
- before and after `vrc_ui::run_settings_with_config(...)` returns in `Shell::open_settings`,
- start/end of `finish_settings_window` and each branch (save wait, first-run config write, reload config, drain queued effects),
- when `UiAction::Close` is received by the UI action bridge and when `ctx.send_viewport_cmd(ViewportCommand::Close)` is issued,
- start/end of `shutdown` and each bounded join.

These may stay as useful production diagnostics in the ring buffer; keep them low-noise.

- [ ] **Step 3: Reproduce on Linux across the close matrix**

Run the debug `--test-source` build in a Linux desktop session. For each row, open the settings window, trigger the close action, and measure whether the window disappears within 5 seconds:

| Scenario | Close action(s) |
|---|---|
| Idle, existing config | UI Close button; OS title-bar close |
| First run (no config file) | UI Close button; OS title-bar close |
| Recording active (test-source) | UI Close button; OS title-bar close; confirm recording continues |
| Save clicked, then Close immediately | both close actions |
| Tray Quit while settings open | tray Quit |
| Start/Stop in progress (if reproducible) | UI Close button |
| OSC enabled with restart-on-save settings | save a port change then Close |

If a row hangs, capture:
- the stage log lines up to the last line,
- two thread stack dumps a few seconds apart (for example `gdb -p <pid> -batch -ex "thread apply all bt"`, `eu-stack -p <pid>`, or `gcore` + debugger),
- whether the window still repaints (move/resize) or is completely unresponsive,
- whether the tray icon still responds and whether recording continues.

- [ ] **Step 4: Reproduce the same matrix on Windows**

Run the debug `--test-source` build from a terminal on Windows 11 (or a console build with `--debug`). Repeat the close matrix. If hung, capture stacks with WinDbg / `procdump -ma <pid>` and inspect all threads; note the top frames of the main/UI thread and whether the window message loop is blocked.

Record the evidence table in the execution notes:

| OS | Scenario/close action | Hung? | Last stage log | Blocking thread/frames | Recording/tray still alive? |
|---|---|---|---|---|---|
| Linux | | | | | |
| Windows | | | | | |

- [ ] **Step 5: Classify the hang location**

- **Before `run_native` returns** (no `run_native returned` log; stack in winit/egui/GL/OS event loop): investigate event-loop close handling, pending repaint/close command delivery, window-system callbacks, and same-process GLib/GStreamer or tray interactions.
- **After `run_native` returns** (stage log after return; stack in shell cleanup): identify the exact unbounded wait/lock/blocking call and fix that path.
- **At shutdown after tray Quit / signal:** verify whether the hang is the window close itself or a join/quit path that waits on the window; fix the shutdown ordering/wait bounds.
- If only one OS reproduces, fix the platform-specific path without regressing the other.

- [ ] **Step 6: Do not change product behavior yet**

Only the diagnostic log lines may be committed from this task. If you added them, commit separately:

```bash
git add crates/ui/src/app.rs crates/ui/src/lib.rs crates/app/src/shell.rs
git commit -m "chore: add settings window close diagnostics"
```

## Task 2: Add a Failing Regression Test or Native Acceptance Reproduction

**Files:**
- Test (headless close orchestration): `crates/app/tests/app_shell.rs`, `crates/app/src/shell.rs` unit tests
- Test (UI close action / viewport command): `crates/ui/src/app.rs`, `crates/ui/src/lib.rs` unit tests
- Native window smoke (add or extend under existing scripts/acceptance tooling):
  - Linux: `scripts/` GUI close smoke helper or manual step in `docs/acceptance.md` (detect the settings window by PID/title via available X11/Wayland tooling; window must disappear within 5 seconds while the process/tray stays alive)
  - Windows: `scripts/acceptance-windows.ps1` or a focused PowerShell helper using `Process.MainWindowHandle` / `CloseMainWindow()` with a 5-second timeout; assert the window disappears while the process/tray remains alive
- Documentation: `docs/acceptance.md` (add the close matrix rows)

**Interfaces:**
- Consumes: the exact blocking boundary from Task 1.
- Produces: a test that fails on the current code for the same reason as the reported freeze, plus a repeatable native close check for both OSes where automation is possible.

- [ ] **Step 1: Write the failing headless regression at the proven boundary**

Pick the row matching Task 1:
- **Post-window wait / save / reload / queue / shutdown bug:** add a test in `app_shell.rs` or a shell unit test that installs a fake window-close path and a deliberately unresponsive controller/save/tray/OSC dependency; assert that close returns within a tight bound (e.g. the existing 2-second save timeout plus small margin), does not stop an active recording, and does not block on tray/D-Bus/thread join. Use existing `Shell` test helpers and fake channels rather than creating a window.
- **UI close command not delivered:** add a test around the UI action bridge / `SettingsModel` / `SharedUiContext` that asserts Close is handled without waiting for the controller and that the viewport close command is issued on the next frame. If the bug is in `UiAction::Close` forwarding, assert the bridge does not deadlock or drop the close path.
- **Native eframe/winit/OS event-loop bug:** add or extend the native close smoke described below so it fails (window remains after 5 seconds) on the current build, and use that reproduction as the regression check after the fix. If the environment cannot run a GUI, record the manual step and evidence requirement instead of claiming automated coverage.
- **Tray Quit / signal ordering bug:** add a test where a tray Quit arrives while a fake window is “blocked” and assert the close request is delivered once, the loop terminates within the bound, and the recording stop/finalize command still runs before exit.

The test must fail because of the observed hang/behavior, not because of setup flakiness.

- [ ] **Step 2: Add/execute the native close check**

For both OSes, run the real debug `--test-source` app with the settings window open and close it via the UI button and the OS title-bar close. The check passes only if:
- the window disappears within 5 seconds,
- the application process / tray remains alive (idle case), and
- if recording was active, the recording continues and can be stopped/finalized afterward.

Run the new check against the unfixed build and record the observed failure (timeout / stack / stage log).

- [ ] **Step 3: Run the focused regression test and verify it fails**

Run the test command(s) associated with the boundary chosen above. Expected: FAIL on the current code. For native-only checks, the recorded smoke run must time out or hang in the same way as Task 1.

- [ ] **Step 4: Commit the failing regression test / acceptance script**

```bash
git add <test/script/doc files>
git commit -m "test: reproduce settings window close freeze"
```

## Task 3: Fix the Close Path at the Root Cause

**Files:**
- Modify: the boundary files from Task 1/Task 2 (`crates/ui/src/app.rs`, `crates/ui/src/lib.rs`, `crates/app/src/shell.rs`, `crates/app/src/main.rs`, platform tray/signal files as indicated by the stack).

**Interfaces:**
- Consumes: the failing test/smoke from Task 2 and stack evidence from Task 1.
- Produces: close completes within the bound for every matrix row, without breaking save/first-run/tray/quit/recording semantics.

- [ ] **Step 1: Implement the minimal fix for the proven cause**

Apply only the change(s) supported by the evidence. Likely directions (verify against the stack before choosing):
- **Inside eframe/winit/GL:** ensure the close command is processed and the event loop is woken/repainted; correct the close-request ordering (for example do not rely on a command queued from a dead/blocked context); remove any work done synchronously inside the egui frame that can block close; fix interaction with platform event loops or GL/GLib teardown. If a dependency bug requires an upgrade or workaround, pin it and test both OSes.
- **After `run_native` returns:** remove unbounded waits from the close path; bound or background save acknowledgement / OSC restart / autostart / tray model updates; do not synchronously restart OSC, join threads, or lock shared state while holding another lock; drain only queued effects needed for correctness and never reopen a window just closed; ensure close during recording does not stop it and close during tray Quit preserves the stop/finalize path.
- **Shutdown / tray Quit:** make window close and quitting independent; deliver close best-effort and never require the window thread to confirm before the quit stop/finalize can run; ensure the event loop exits even if the window was already closed or is blocked.
- **Save + Close:** keep the existing bounded save wait/ack semantics (or move it fully to the controller worker), but a Save request that is in flight must still be persisted; closing must not hang forever if the controller is slow or disconnected.
- **First run:** closing the first-run window without Save still writes defaults and marks initialization so settings do not reopen every time.
- **Platform-specific fixes:** on Linux verify ksni/dbus updates do not block the shell; on Windows verify tray PostMessage/PostQuitMessage and hidden tray window teardown do not deadlock the settings window. Do not disable the tray or force recording/controller teardown just to make close finish.

Keep all waits bounded and all blocking work off the UI thread.

- [ ] **Step 2: Run the new regression test**

```bash
cargo test -p vrc-app --test app_shell -- --test-threads=1
cargo test -p vrc-app --lib -- --test-threads=1
cargo test -p vrc-ui
```

Expected: PASS within the timeout bound.

- [ ] **Step 3: Run related shell/OSC/UI tests**

```bash
cargo test -p vrc-app --lib -- --test-threads=1
cargo test -p vrc-app --test controller_osc -- --test-threads=1
cargo test -p vrc-app --test controller_start_stop -- --test-threads=1
cargo test -p vrc-ui
```

Expected: PASS. Verify existing save-timeout, first-run, OSC restart, tray, and shutdown tests still pass.

- [ ] **Step 4: Re-run the native close matrix on Linux and Windows**

Repeat every row from Task 1 on both OSes. Confirm:
- both UI Close and OS close complete within 5 seconds everywhere,
- the process/tray stays alive in the normal single-process build and recording continues if it was active,
- Save+Close still persists the settings,
- first-run close writes defaults,
- tray Quit and SIGTERM / session-end still stop and finalize an active recording and exit.

Record the before/after results in the execution notes. If either OS environment is unavailable, mark it unverified and do not declare this plan complete.

- [ ] **Step 5: Commit the fix**

```bash
git add <implementation files>
git commit -m "fix: close the settings window without freezing"
```

## Task 4: Update Acceptance Documentation and Final Regression

**Files:**
- Modify: `docs/acceptance.md`

**Interfaces:**
- Consumes: Tasks 1–3 evidence.
- Produces: documented close acceptance coverage and a clean workspace verification.

- [ ] **Step 1: Record the close acceptance rows**

Add/update rows in `docs/acceptance.md` for idle close, first-run close, Save+Close, close during recording, tray Quit while open, and both UI/OS close actions on Linux and Windows. Include root cause, regression test names, and manual evidence status.

- [ ] **Step 2: Run formatting and lint**

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

Expected: PASS.

- [ ] **Step 3: Run the full workspace tests**

```bash
cargo test --workspace -- --test-threads=1
```

Expected: PASS. On Windows run the CI-equivalent commands from `.github/workflows/windows.yml`.

- [ ] **Step 4: Commit the documentation update**

```bash
git add docs/acceptance.md
git commit -m "docs: record settings close verification"
```

- [ ] **Step 5: Report outcome and stop before the process split**

Summarize the root cause, fix, tests, and any unverified native checks. Confirm with the user before starting `2026-12-21-03-daemon-gui-separation.md`.

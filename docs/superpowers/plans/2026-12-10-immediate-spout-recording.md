# Immediate Spout2 Recording Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an immediate mode that starts recording automatically after a stable Spout2 signal, disables manual start/stop while active, latches failed starts until a signal edge or mode re-enable, and works on Linux and Windows. Remove the chatbox feature entirely.

**Architecture:** `VideoInput` gains a lightweight `signal_present` query shared through `Arc`. A dedicated app-level watcher polls it, applies a 1-second stability filter, and sends `Command::ImmediateSignal` transitions to the controller. The controller owns the mode, latch, and state transitions; the watcher never starts recording directly. The shell/UI/tray only render `AppSnapshot.immediate_mode` and `immediate_signal` and disable manual controls while immediate mode is ON. OSC exposes a fifth Bool for the mode and the existing record Bool is ignored while ON.

**Tech Stack:** Rust 1.85+, GStreamer 1.28 API (1.24 floor), PipeWire/Spout2PW, SpoutDX on Windows, crossbeam-channel, eframe/egui, rosc.

**Spec:** `docs/superpowers/specs/2026-12-10-immediate-spout-recording-design.md`

## Global Constraints

- Immediate mode default **OFF**; Linux and Windows both supported.
- Auto-start only after **1 second** of stable signal presence; a signal present at startup also starts after that 1 second.
- While immediate mode is ON: tray/UI Start/Stop are disabled and OSC Record is ignored. Auto/AppExit stops still work. Turning the mode OFF while recording leaves the current recording running and returns manual control.
- Start failure while signal presence continues: notify once and latch. Retry only after signal disappears and reappears, or immediate mode OFF→ON. No periodic retry.
- Signal loss while recording uses the existing 5-second input-loss auto-stop; a later reappearance auto-starts again.
- No chatbox feature: no config key, UI, OSC `/chatbox/input`, `SideEffect`, `OscSink` method, localized strings, tests, or docs. Old configs containing `chatbox` must still load.
- Existing OSC ports: receive 9001, send 9000. New OSC param default `VRCStreamCam_ImmediateMode`.
- Keep existing recording/audio/update behavior unchanged.
- Linux bundles GStreamer 1.28.8 (Arch 1.28.x); Windows 11 22000+ / AMD AMF primary; SDR only; no logs; GPL-3.0-or-later; no code signing.
- No subagents inside implementers; code/comments/tests in English, user docs in Japanese.

## Review Focus

- Auto-start must not occur from a one-frame flicker, while immediate mode is OFF, after a latched failure, or twice concurrently.
- Manual Start/Stop and OSC Record must be ignored while ON, but **Auto** stops, input loss, AppExit, Quit, and update-related stops must still work.
- Turning the mode OFF mid-recording must not stop the file; turning it ON mid-recording must not start a second file.
- A signal edge or mode OFF→ON must re-arm exactly once; stale latches must not suppress a later legitimate start.
- The watcher must not create a capture pipeline and must not block the controller or eframe. Linux uses `pw-dump` only; Windows uses a lightweight PAUSED sender-presence check, not the PLAYING first-frame probe.
- Chatbox removal must be complete, and old `chatbox` keys must not fail config loading.

---

### Task 1: Add immediate-mode configuration and OSC parameter

**Files:**
- Modify: `crates/core/src/config.rs`
- Test: `crates/core/src/config.rs` (unit tests)

**Interfaces:**
- `SystemConfig { disk_threshold_gb, autostart, auto_update, language, immediate_mode: bool }`; default `false`.
- `OscConfig { ..., vrchat_audio_source_param, immediate_mode_param: String, ... }`; default `VRCStreamCam_ImmediateMode`.
- Validation includes `("osc.immediate_mode_param", &self.osc.immediate_mode_param)` in the existing parameter-name uniqueness/charset loop.
- Keep `chatbox` temporarily; Task 2 removes it.

- [ ] **Step 1: Write failing config tests**

Add tests asserting:
- `Config::default().system.immediate_mode == false`.
- `Config::default().osc.immediate_mode_param == "VRCStreamCam_ImmediateMode"`.
- TOML contains `immediate_mode = false` and `immediate_mode_param = "VRCStreamCam_ImmediateMode"`.
- A TOML without `immediate_mode`/`immediate_mode_param` loads defaults.
- Duplicate `immediate_mode_param` (equal to any other OSC param) yields `ConfigFieldError.field == "osc.immediate_mode_param"` and `must be unique`.
- Invalid `immediate_mode_param` (`not valid!`) is rejected.
- The four existing parameter defaults remain valid.

Run: `cargo test -p vrc-core config::tests`
Expected: FAIL.

- [ ] **Step 2: Implement fields, defaults, validation**

Add fields/defaults and extend the validation parameter array. Keep the existing `chatbox` field until Task 2. Update any exhaustive `Config` construction in tests if the compiler requires it.

- [ ] **Step 3: Run tests and commit**

Run: `cargo test -p vrc-core config::tests`
Expected: PASS.

```bash
git add crates/core/src/config.rs
git commit -m "feat: add immediate Spout mode configuration"
```

---

### Task 2: Remove the chatbox feature end to end

**Files:**
- Modify: `crates/core/src/config.rs`, `crates/core/src/i18n.rs`, `crates/core/locales/{en,ja}.toml`
- Modify: `crates/platform/src/audio.rs`
- Modify: `crates/osc/src/lib.rs`
- Modify: `crates/app/src/controller.rs`, `crates/app/src/shell.rs`, `crates/app/tests/{controller_start_stop,controller_osc,controller_split,end_to_end_linux,app_shell}.rs`
- Modify: `crates/ui/src/model.rs`, `crates/ui/src/app.rs`
- Modify: `crates/test-support/src/fake.rs`
- Modify: `crates/app/src/platform_linux.rs`, `crates/app/src/platform_windows.rs`
- Modify docs: `docs/osc.md`, `docs/setup/linux.md`, `docs/setup/windows.md`, `docs/acceptance.md`, `README.md`
- Test: focused unit/integration tests in the above files

**Interfaces:**
- Remove `OscConfig.chatbox` entirely.
- `OscSink` becomes `fn set_record(&self, on: bool);` only.
- Remove `OscService::chatbox`, `CHATBOX_ADDRESS`, and all chatbox send tests.
- Remove `SideEffect::Chatbox(String)`.
- Remove Controller start/stop chatbox construction and `origin_wants_chatbox`.
- Remove UI `Field::Chatbox`, controls, and locale keys.
- Old TOML with `chatbox = true/false` loads successfully and ignores the key.

- [ ] **Step 1: Write/adjust tests**

Add a config test that feeds a default TOML plus `chatbox = true` and asserts it loads. Add/retain assertions that start/stop effects contain only `OscRecord`, notifications, config/snapshot effects, and no chatbox field (the type no longer has it). Remove chatbox test helpers/assertions.

Run: `cargo test -p vrc-core config::tests` / `cargo test -p vrc-osc` / `cargo test -p vrc-app --test controller_start_stop`
Expected: compile failures from removed feature, then PASS.

- [ ] **Step 2: Remove code and locales**

Run `rg -n "chatbox|Chatbox"` and remove every production/test/doc occurrence except historical design/plan documents and the backward-compatibility config test. In particular:
- `OscConfig.chatbox`/default row.
- `SideEffect::Chatbox` and its remote/shell handling.
- `OscSink::chatbox`; `FakeOsc` field/method/call recorder.
- `OscService::chatbox` and UDP chatbox test.
- Controller start/stop and `origin_wants_chatbox`.
- UI field/control and `settings.osc.chatbox`.
- Locale `chatbox.start`, `chatbox.stop`, and any required-key list entry.
- Docs sections mentioning `/chatbox/input`.

- [ ] **Step 3: Verify and commit**

Run:
- `cargo test -p vrc-core`
- `cargo test -p vrc-osc`
- `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`
- `cargo test -p vrc-app --test controller_osc -- --test-threads=1`
- `cargo test -p vrc-ui`
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`

```bash
git add -A
git commit -m "refactor: remove the VRChat chatbox feature"
```

---

### Task 3: Add `VideoInput::signal_present`, share video through `Arc`, and implement platform presence checks

**Files:**
- Modify: `crates/platform/src/video.rs`
- Modify: `crates/platform-linux/src/video.rs`
- Modify: `crates/platform-windows/src/spout.rs`
- Modify: `crates/platform-windows/src/lib.rs`
- Modify: `crates/test-support/src/fake.rs`
- Modify: `crates/app/src/controller.rs`, `crates/app/src/platform_linux.rs`, `crates/app/src/platform_windows.rs`, `crates/app/src/main.rs`
- Modify: `crates/app/tests/{controller_start_stop,controller_osc,controller_split,end_to_end_linux,app_shell}.rs` for `Arc`
- Test: module tests in the platform crates and fakes

**Interfaces:**
- `VideoInput: Send + Sync` adds:
  ```rust
  fn signal_present(&self) -> Result<bool, StartError>;
  ```
- `ControllerDeps.video: Arc<dyn VideoInput>`; `Controller.video: Arc<dyn VideoInput>`.
- `PipeWireVideoInput::signal_present` discovers nodes with the existing `pw-dump` runner and returns `Ok(true)` iff `select_vrc_node` finds one; no GStreamer pipeline. `TestVideoInput` returns `Ok(true)`.
- `WindowsVideoInput::signal_present` calls a new `probe_spout_sender_presence(name)`, which uses the existing `spout2src` element at PAUSED (no PLAYING, no first-buffer probe) and returns `Ok(true)` when its caps/adapter are readable; missing sender is `Ok(false)`.
- `FakeVideoInput::signal_present` returns `!missing`.
- `build_platform` returns `Arc<dyn VideoInput>`; the main clones it for the watcher before moving it into `ControllerDeps`.

- [ ] **Step 1: Write failing platform tests**

Add:
- Linux: fixture with a selected VRChat node -> `signal_present == Ok(true)`; fixture with only unrelated nodes -> `Ok(false)`; runner failure -> `Err`.
- Windows: pure presence parser/decision tests where possible; the element probe is Windows-only.
- Fake: `FakeVideoInput::set_missing(true)` -> false; default -> true.
- `Arc` controller construction compiles and calls probe/build.

Run focused tests; expected FAIL until methods exist.

- [ ] **Step 2: Implement trait, platform methods, and Arc plumbing**

For Windows, factor the PAUSED setup from the existing `probe_spout_sender` if practical, or add:
```rust
pub fn probe_spout_sender_presence(name: &str) -> Result<bool, StartError>
```
It must create `spout2src`, set `sender-name`, set PAUSED, wait bounded for ASYNC/ERROR, read caps (or adapter) and set NULL. Do not require PLAYING or a frame. Map no sender to `Ok(false)`.

Update `Controller::new`/field and all test deps to `Arc::new(...)`. Use `video.as_ref()` where the old Box was used; avoid moving the Arc into the pipeline.

- [ ] **Step 3: Verify and commit**

Run:
- `cargo test -p vrc-platform-linux video::tests`
- `cargo test -p vrc-platform-windows` (Linux only compiles; Windows tests CI)
- `cargo test -p vrc-test-support`
- `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`
- `cargo check --workspace`
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`

```bash
git add crates/platform crates/platform-linux crates/platform-windows crates/test-support crates/app
git commit -m "feat: expose lightweight Spout signal presence"
```

---

### Task 4: Implement the controller immediate-mode state machine

**Files:**
- Modify: `crates/app/src/commands.rs`, `crates/app/src/controller.rs`, `crates/core/src/state.rs`
- Test: `crates/app/tests/controller_start_stop.rs` (or a new `controller_immediate.rs`)

**Interfaces:**
- `Command::ImmediateSignal { present: bool }`.
- `StartOrigin::Immediate`.
- `AppSnapshot` adds `immediate_mode: bool`, `immediate_signal: bool`; default false/false.
- Controller fields: `immediate_signal: bool`, `immediate_latched: bool`.
- `Controller::snapshot` copies `config.system.immediate_mode` and `immediate_signal`.

Behavior:
- `ImmediateSignal { present }`: update signal, emit `SnapshotChanged`; when `present`:
  - if mode ON, state Idle/Error, not latched -> set latch, call `start(StartOrigin::Immediate)`; otherwise no start.
  - when `present == false`: clear latch.
- `Start { origin }`: if mode ON and origin != Immediate -> return empty (no engine start). Manual start still works when OFF.
- `Stop { origin }`: if mode ON and origin is Tray/Ui/Osc -> return empty. Auto/AppExit still stop.
- `SaveConfig`: on successful save, detect immediate mode transition; OFF→ON clears latch; if mode ON and signal present and state Idle/Error, start after saving. ON→OFF never starts/stops current recording.
- `fail_start`: if origin immediate, latch remains set; no periodic retry.
- `quit`: unchanged; auto/AppExit stops still work even if mode ON.
- `provisional_snapshot` must return `Starting(CheckVideo)` for `ImmediateSignal { present: true }` only when immediate mode is ON, not latched, AND state is Idle/Error; otherwise None. Do not fake a state for invalid/manual commands.

- [ ] **Step 1: Write failing controller tests**

Use the existing `TestHarness` (or a new harness) and `FakeEngine`:
1. `immediate_mode_ignores_manual_start_and_osc_record`: mode ON; Start Tray and Osc Record(true) -> no engine start, Idle.
2. `immediate_signal_starts_once`: mode ON; signal true -> Recording, one engine start, `OscRecord(true)`; signal true again -> no second start.
3. `immediate_signal_latches_failure_until_absence`: video missing + signal true -> Error/Notify once; signal true again -> no retry; signal false then true -> new start attempt.
4. `mode_off_on_rearms_latch`: failure; OFF→ON resets latch; signal still true -> start.
5. `mode_off_while_recording_keeps_file_and_enables_manual_stop`: mode ON recording; SaveConfig OFF -> still Recording; Stop Tray -> finalized.
6. `mode_on_while_recording_does_not_split`: manual recording; mode ON -> still same session, no extra engine.start.
7. `signal_loss_auto_stops_and_reappearance_restarts`: recording; signal false; advance FakeClock >5s + Tick -> stopped; signal true -> starts new.
8. `manual_stop_ignored_while_on_but_auto_stop_works`: Stop Tray ignored; engine error/disk auto stop works.
9. `immediate_signal_publishes_starting_snapshot`: mode ON, signal true, Idle -> `provisional_snapshot(ImmediateSignal(true))` is `Starting(CheckVideo)`; manual Start and signal false are `None`.

Run focused tests; expected FAIL.

- [ ] **Step 2: Implement state machine**

Add a helper `immediate_mode_enabled()`/`try_immediate_start()` to avoid duplicating the start gate. Ensure `start` never reenters `handle`; call the private `start` directly. Keep `OscRecord` effects exactly once per successful start/stop. No chatbox.

Update `provisional_snapshot` only where it can predict a start; otherwise None.

- [ ] **Step 3: Verify and commit**

Run:
- `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`
- `cargo test -p vrc-app --test controller_osc -- --test-threads=1`
- `cargo test -p vrc-core`
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`

```bash
git add crates/app crates/core
git commit -m "feat: add immediate recording state machine"
```

---

### Task 5: Add the signal watcher, shell/tray status, and main wiring

**Files:**
- Create: `crates/app/src/immediate.rs`
- Modify: `crates/app/src/lib.rs`, `crates/app/src/main.rs`, `crates/app/src/shell.rs`
- Modify: `crates/core/locales/{en,ja}.toml`
- Test: `crates/app/src/immediate.rs` (pure stability tests), `crates/app/tests/app_shell.rs`

**Interfaces:**
- `pub struct SignalWatcher { stop: Arc<AtomicBool>, thread: Option<JoinHandle<()>> }`.
- `pub fn spawn_signal_watcher(video: Arc<dyn VideoInput>, commands: Sender<Command>) -> SignalWatcher`.
- Poll interval 500 ms; stability threshold 1 s; send only presence transitions as `Command::ImmediateSignal { present }`.
- `SignalWatcher::Drop` sets stop and joins with a bound (do not hang).
- Main: clone `Arc<VideoInput>` from deps, build `commands_tx`, spawn watcher after controller; hold the handle until `shell.run()` returns.
- `tray_model` when `snapshot.immediate_mode`:
  - Recording -> `tray.immediate_recording`;
  - Error -> `tray.immediate_failed`;
  - Idle/Starting/Stopping -> `tray.immediate_waiting`;
  - `can_start=false`, `can_stop=false`.
- Add locale keys in en/ja: `tray.immediate_waiting`, `tray.immediate_recording`, `tray.immediate_failed`, `settings.state.immediate_waiting`, `settings.state.immediate_recording`, `settings.state.immediate_failed`.

- [ ] **Step 1: Write failing watcher/tray tests**

Extract `StabilityFilter::observe(now, present) -> Option<bool>` or equivalent and test:
- two present samples 500 ms apart -> no edge until 1 s;
- one flicker present->absent->present before 1 s -> no edge;
- 1 s stable present -> `Some(true)` once;
- 1 s stable absent after present -> `Some(false)`;
- missing/error is treated as absent and logs, no panic.
Tray test: `tray_model` with immediate_mode true/signal false/recording false -> waiting label and both buttons disabled; recording -> immediate recording label; error -> failed label.
Main/watcher wiring is compile-tested; no real thread sleeps.

Run focused tests; expected FAIL.

- [ ] **Step 2: Implement watcher and tray/main wiring**

Use a pure `StabilityFilter` inside `immediate.rs`; the thread loops until stop, calls `video.signal_present()`, maps `Err` to `false` with a log, and sends only stable transitions. Do not poll faster than 500 ms; use `thread::sleep` with stop checks in 50 ms slices. Ensure Drop does not block indefinitely.

Update `tray_model` and main. `test-source` `TestVideoInput` always present, so immediate mode can start in test builds.

- [ ] **Step 3: Verify and commit**

Run:
- `cargo test -p vrc-app --test app_shell -- --test-threads=1`
- `cargo test -p vrc-app` (serial if needed)
- `cargo test --workspace -- --test-threads=1`
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`

```bash
git add crates/app crates/core
git commit -m "feat: watch for Spout signals and expose immediate status"
```

---

### Task 6: Add OSC immediate-mode control and tracker state

**Files:**
- Modify: `crates/osc/src/lib.rs`
- Modify: `crates/app/src/controller.rs`, `crates/app/src/shell.rs`, `crates/app/src/main.rs`
- Modify: `crates/core/src/config.rs` (param already added; validation)
- Test: `crates/osc/src/lib.rs`, `crates/app/tests/controller_osc.rs`, `crates/app/tests/app_shell.rs`

**Interfaces:**
- `OscEvent::ImmediateMode(bool)`.
- `TrackedParameter::ImmediateMode` with key `immediate_mode`, index 4, address matching `OscConfig.immediate_mode_param`.
- `OscInitialState` adds `immediate_mode: bool`; `app_default` false; `current(record, mic, vrchat_audio, vrchat_system_audio, immediate_mode)`.
- `EdgeTracker` `last: [bool; 5]`, `with_state` populates index 4.
- `OscService::start_with_state(config, tx, OscInitialState)` (public); keep `start`/`start_with_source` wrappers for tests/compatibility, with immediate false.
- Shell `osc_initial_state` reads `snapshot.immediate_mode`; main starts with the same state.
- Controller `OscEvent::ImmediateMode(on)` clones config, sets `system.immediate_mode`, calls `save_config`, then applies the same OFF→ON re-arm/start behavior as `SaveConfig`.

- [ ] **Step 1: Write failing OSC/controller tests**

- EdgeTracker: default immediate false; `ImmediateMode` true after grace emits once; same value suppressed; initial true is ignored.
- Address matches configured param.
- `start_with_state` initial immediate true avoids a false→true edge.
- Controller: OSC immediate true with signal present starts; false while recording continues; false then manual Stop works; true while recording does not start a second engine; config persisted (`ConfigSaved`).
- Duplicate/charset validation already covered Task 1; add if missing.

Run focused tests; expected FAIL.

- [ ] **Step 2: Implement event/tracker/service and shell initial state**

Update all `OscInitialState::current` call sites and tests (Linux/Windows main and shell restart). Keep the 2-second grace; restart uses zero grace with actual state. No chatbox.

- [ ] **Step 3: Verify and commit**

Run:
- `cargo test -p vrc-osc`
- `cargo test -p vrc-app --test controller_osc -- --test-threads=1`
- `cargo test -p vrc-app --test app_shell -- --test-threads=1`
- `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`

```bash
git add crates/osc crates/app crates/core
git commit -m "feat: control immediate mode over OSC"
```

---

### Task 7: Update the settings UI for immediate mode and remove chatbox controls

**Files:**
- Modify: `crates/ui/src/model.rs`, `crates/ui/src/app.rs`
- Modify: `crates/core/locales/{en,ja}.toml`
- Modify: `crates/ui/tests` or inline tests
- May modify `crates/app/src/shell.rs` for snapshot labels

**Interfaces:**
- `Field::ImmediateMode` (System tab; not pipeline-locked); `Field::Chatbox` removed.
- `SettingsModel` fields `immediate_mode: bool`, `immediate_signal: bool`, populated by `set_snapshot`.
- System tab checkbox/label `settings.system.immediate_mode`, hint `settings.system.immediate_mode_hint`.
- OSC tab field `settings.osc.immediate_mode_param`.
- Header/state labels:
  - immediate ON + Recording -> `settings.state.immediate_recording`;
  - immediate ON + Error -> `settings.state.immediate_failed`;
  - immediate ON + Idle -> `settings.state.immediate_waiting` (or signal present -> waiting/arming).
- Start/Stop buttons disabled when `immediate_mode` is true (Stop also while not recording as today).
- Remove all chatbox UI/labels.

- [ ] **Step 1: Write failing UI model tests**

- Immediate mode field is editable while recording (`pipeline_locked` true; `Field::ImmediateMode` not pipeline).
- Snapshot immediate fields update model; manual start/stop availability is false while ON.
- State label keys match the three immediate states.
- Chatbox field/key is absent from `Field::ALL` and locale parity remains.
- OSC param field edits `draft.osc.immediate_mode_param`.

Run `cargo test -p vrc-ui`; expected FAIL.

- [ ] **Step 2: Implement checkbox/fields/labels/buttons**

Use `ui.checkbox` for system immediate mode and `TextEdit` for the OSC param. Update `combo`/header logic to use `model.immediate_mode`. Remove chatbox labels and controls. Add ja/en keys with matching key sets.

- [ ] **Step 3: Verify and commit**

Run:
- `cargo test -p vrc-ui`
- `cargo test -p vrc-core i18n::tests`
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`

```bash
git add crates/ui crates/core
git commit -m "feat: expose immediate mode in settings"
```

---

### Task 8: Documentation, acceptance, and end-to-end coverage

**Files:**
- Modify: `docs/osc.md`, `docs/setup/linux.md`, `docs/setup/windows.md`, `docs/acceptance.md`, `README.md`
- Modify: `docs/superpowers/specs/2026-12-10-immediate-spout-recording-design.md` only if implementation details change
- Test: `crates/app/tests/end_to_end_linux.rs` and/or a focused `controller_immediate.rs`

**Interfaces:**
- Document `system.immediate_mode` default false, UI/OSC toggle, 1 s stable detection, manual disable, latch/re-arm, 5 s loss, chatbox removal, both platforms.
- Acceptance: add immediate mode rows; mark real Spout2PW/Spout detection unverified; chatbox removed.
- E2E: use `FakeVideoInput` with signal true, real `GstEngine`, controller `Command::ImmediateSignal`, verify automatic start, file, and `OscRecord(true)`; then signal false + FakeClock 5 s + Tick -> auto-stop and `OscRecord(false)`. No manual Start.
- If e2e is too slow, add a controller-level full-engine test and document the watcher as separately tested.

- [ ] **Step 1: Write failing e2e/controller test**

Use the existing RealHarness/FakeEngine patterns. Configure immediate mode ON, fake signal true, call `Command::ImmediateSignal { present: true }`; assert Recording, one file after stop; signal false + time; assert auto-stop. Also assert `FakeOsc.record_calls` only true/false and no chatbox API exists.

Run `cargo test -p vrc-app --test end_to_end_linux -- --test-threads=1`; expected FAIL.

- [ ] **Step 2: Implement docs and test**

Update docs/acceptance/README. Remove chatbox references from user docs. Add immediate mode section to OSC docs with `oscsend ... T/F` for the new parameter. Note manual Start/Stop disabled while ON.

- [ ] **Step 3: Verify and commit**

Run:
- `cargo test --workspace -- --test-threads=1`
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo run -p vrc-app -- --check` (no release claim)
- `rg -n "chatbox|Chatbox" docs crates` should only show historical design/plan or the backward-compat config test; production/user docs must be clean.

```bash
git add docs README.md crates/app/tests crates/app/src
git commit -m "docs: document immediate Spout recording"
```

---

## Self-Review

**Spec coverage:**
- Immediate config/OSC toggle, default OFF: Tasks 1, 6, 7.
- Manual Start/Stop/OSC Record disabled: Task 4.
- Mode changes while recording: Task 4.
- 1 s stability and startup signal: Tasks 4, 5.
- Failure latch/retry edges: Task 4.
- 5 s loss and reappearance: Task 4 (existing watchdog + signal).
- Linux Spout2PW and Windows Spout2: Task 3 (Linux) and Task 3 (Windows presence); real hardware remains acceptance.
- Chatbox removal: Task 2, UI in Task 7, docs in Task 8.
- Watcher lightweight/no capture pipeline: Task 5, platform methods Task 3.
- Tray/UI status: Tasks 5, 7.
- Tests/docs/acceptance: Task 8.

**Type consistency:** `signal_present() -> Result<bool, StartError>`, `ImmediateSignal { present }`, `StartOrigin::Immediate`, `immediate_mode`/`immediate_signal` snapshot fields, `OscEvent::ImmediateMode`, `OscInitialState.immediate_mode`, `Field::ImmediateMode`, `settings.state.immediate_*`, `tray.immediate_*` are used consistently.

**Review Focus:** flicker/duplicate starts, manual-vs-auto stop semantics, latch reset, mode mid-recording, watcher blocking, Windows light probe, and chatbox migration are pinned by tests.

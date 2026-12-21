# Daemon / Settings GUI Process Separation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Split the single-process application into a recording daemon process (controller, GStreamer, OSC, tray, notifications, config, updates, autostart, diagnostics) and a separate settings GUI process (eframe window + IPC client), so GUI close, freeze, crash, disconnect, or launch failure can never stop or block recording, while preserving all existing user-facing behavior.

**Architecture:** One executable is launched in explicit roles (`--daemon` / `--autostart` for the daemon, `--settings` / `--show-settings` for the GUI, default launcher/self-spawn logic) and different OS processes communicate only over versioned length-prefixed JSON frames on a local UNIX socket (Linux) or duplex named pipe (Windows). The daemon owns all recording and system state and never performs blocking GUI I/O; the GUI owns only a local state cache and an eframe window, with IPC on background threads. Tray/settings-launch operations are asynchronous, and closing the GUI window simply exits the GUI process.

**Tech Stack:** Rust 1.85+ (edition 2024), serde/serde_json, crossbeam-channel, UNIX domain sockets, Windows named pipes (`windows` crate), eframe/egui 0.32, existing GStreamer 1.28 runtime, platform tray/autostart/update modules, cargo tests, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-21-daemon-gui-separation-design.md`, `docs/vrc-stream-recorder-requirements.md`, `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`

## Global Constraints

- One executable / one distribution artifact. Daemon and GUI are separate **processes**, not separate packaged binaries.
- The daemon owns tracking, recording, controller, GStreamer, OSC, tray, notifications, `config.toml` writes, diagnostics, autostart, updates, and OS shutdown signals. The GUI process must not initialize GStreamer, call `build_platform`, run `Controller`, write `config.toml`, own the tray/OSC, or keep the daemon alive.
- Closing the settings window (UI button or OS close button) exits only the GUI process; daemon, tray, OSC, and recording continue. Explicit Quit (tray or IPC) stops/finalizes any recording before the daemon exits. The daemon must not wait indefinitely for a GUI to exit, respond, or acknowledge shutdown.
- The daemon is the sole config writer. The GUI shows a config only after receiving it from the daemon, saves through IPC, and does not advance its saved baseline until the daemon returns success.
- `--autostart` starts only the daemon and never opens a settings window. When a user opens settings (`--show-settings`, `--settings`, or tray Settings) and the daemon is not running, the GUI process auto-starts the daemon (detached) and connects. Launching the normal app while a daemon is already running opens/focuses the settings window.
- No log files. Diagnostics stay in the daemon's in-memory ring buffer, retrieved through IPC and displayed by the GUI; `--debug` remains stderr-only.
- OSC ports and behavior, immediate mode semantics, SDR-only behavior, first-run behavior, single settings window focus, multi-language, packaging formats, bundled GStreamer, and update verification/signing rules stay unchanged unless this plan explicitly changes process ownership.
- IPC is local-only: private runtime directory socket with mode 0600 / owner check / symlink rejection on Linux; per-session/per-user named pipe rejecting remote clients on Windows. Enforce protocol version and a maximum frame size.
- Neither process may block recording, the daemon event loop, the tray, or the GUI frame thread on IPC. Use dedicated connection threads, bounded queues, bounded timeouts, coalesced state, and slow-client disconnection.
- Product code/comments/tests in English; user-facing docs in Japanese.
- Do not claim native GUI checks passed on an OS/desktop that was not actually run. Record unverified real-machine items explicitly in `docs/acceptance.md`.

## Review Focus

- **Hung GUI / slow IPC client:** A client that stops reading or never replies must not block the daemon controller, tray, state broadcasts to other GUIs, or Quit/file finalization; the daemon must bound its writer queues and disconnect the slow client without waiting.
- **GUI launch failure or hang:** Tray Settings / launcher must spawn/focus the GUI asynchronously with bounded focus timeout; a failed spawn, failed eframe initialization, missing display, or hung GUI must leave the daemon recording and tray/OSC usable.
- **GUI crash/exit while recording:** Killing or closing the GUI process while it is connected must not stop, corrupt, or delay the daemon recording; the MP4 must finalize normally when Stop/Quit is later requested.
- **Close semantics:** Closing the settings window must not send Stop/Quit or wait on IPC/daemon; closing via tray Quit must still stop/finalize and exit the daemon without waiting for a hung GUI.
- **Config consistency:** Save success/rejection/write-failure must be explicit per request; concurrent OSC config changes must publish a new revision and must not overwrite a user's unsaved draft. Old/incompatible GUI must be rejected without affecting recording.
- **Single instance / lifecycle:** Duplicate daemon or GUI launches must not create duplicate recorders or windows; `--autostart` must never open a window; detached processes must survive launcher/GUI exit and not inherit stdio/handles or become zombies.
- **Update / autostart coupling:** Applying an update must stop/finalize safely, close/terminate old GUI processes with a bounded wait, and restart through the new launcher/autostart semantics without leaving a stale or duplicate daemon.

---

### Task 1: Requirements Delta and Documented Contract

**Files:**
- Modify: `docs/vrc-stream-recorder-requirements.md` (§3 architecture, §8.6 app exit / second instance, §12 settings screen, §15 acceptance criteria)
- Modify: `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md` (§4.1 process/thread note pointing to the new spec; no need to rewrite historical plan docs)
- Reference: `docs/superpowers/specs/2026-12-21-daemon-gui-separation-design.md`

**Interfaces:**
- Consumes: the design spec decisions.
- Produces: the requirements document as the updated single source of truth for process ownership and close/quit behavior.

- [ ] **Step 1: Update requirements sections**

Apply the §7 delta from the design spec to `docs/vrc-stream-recorder-requirements.md`:
- §3: daemon and GUI are separate processes; daemon owns recording/config/tray/OSC/updates; GUI owns only the settings window; GUI freeze/launch failure must not affect recording.
- §8.6: closing the settings window exits only the GUI; recording/tray continue; explicit app Quit stops and finalizes recording then exits daemon (closing GUI best-effort without waiting); second launch opens/focuses existing settings window; daemon crash does not auto-resume recording.
- §12: daemon is sole writer of `config.toml`; GUI saves via IPC and only treats a save as complete on daemon success; rejected/failed saves show errors and keep unsaved state.
- §15: add acceptance rows for GUI kill/freeze/launch-failure isolation, close completing promptly, daemon-only autostart, config consistency, and Linux/Windows recording start/finalize (referencing the fixed start behavior from Plan 01).

- [ ] **Step 2: Add the superseded-design note**

At the top of §4.1 in `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`, add a short Japanese note that the single-process layout described there is superseded for process ownership by `2026-12-21-daemon-gui-separation-design.md`; keep the historical text for context.

- [ ] **Step 3: Check the contract text**

Run:

```bash
rg -n "デーモン|設定 GUI|別プロセス|閉じる|終了" docs/vrc-stream-recorder-requirements.md
```

Expected: the updated §3, §8.6, §12, §15 state all decisions above and do not contradict “設定 GUI を閉じると録画が止まる” or “1 プロセス” statements.

- [ ] **Step 4: Commit**

```bash
git add docs/vrc-stream-recorder-requirements.md docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md
git commit -m "docs: define daemon and settings GUI process contract"
```

---

### Task 2: Versioned Local IPC Transport and Protocol

**Files:**
- Modify: `crates/ipc/Cargo.toml` (add `vrc-core`, `crossbeam-channel`, `serde`, `serde_json`)
- Rewrite: `crates/ipc/src/lib.rs`, `crates/ipc/src/unix.rs`, `crates/ipc/src/windows.rs`
- Create: `crates/ipc/src/protocol.rs`, `crates/ipc/src/framing.rs`, `crates/ipc/src/transport.rs`, `crates/ipc/src/server.rs`
- Test: `crates/ipc/tests/daemon_ipc.rs`, `crates/ipc/tests/focus_ipc.rs`; keep/update module unit tests in `unix.rs` / `windows.rs`

**Interfaces:**
- Consumes: `vrc_core::config::{Config, ConfigFieldError}`, `vrc_core::state::AppSnapshot`.
- Produces:
  ```rust
  pub const PROTOCOL_VERSION: u32 = 1;
  pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

  pub fn daemon_endpoint(runtime_dir: &Path) -> PathBuf;
  pub fn gui_endpoint(runtime_dir: &Path) -> PathBuf;

  pub struct FrameListener;
  pub struct FrameConnection;
  impl FrameListener {
      pub fn bind(endpoint: &Path) -> Result<Self, IpcError>;
      pub fn accept(&self) -> Result<FrameConnection, IpcError>;
  }
  impl FrameConnection {
      pub fn connect(endpoint: &Path, timeout: Duration) -> Result<Self, IpcError>;
      pub fn send(&mut self, frame: &[u8]) -> Result<(), IpcError>;
      pub fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>, IpcError>;
  }

  pub type ClientId = u64;
  #[derive(Serialize, Deserialize, Clone, PartialEq)]
  pub enum ClientRequest {
      Hello { protocol_version: u32, kind: ClientKind, pid: u32 },
      Command { request_id: u64, command: DaemonCommand },
      GetDiagnostics { request_id: u64 },
  }
  #[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
  pub enum ClientKind { SettingsGui } // focus endpoint has its own tiny request/reply below
  #[derive(Serialize, Deserialize, Clone, PartialEq)]
  pub enum DaemonCommand {
      Start, Stop, SaveConfig { config: Config }, OpenFolder, CheckUpdate,
      ApplyUpdate, Quit,
  }
  #[derive(Serialize, Deserialize, Clone, PartialEq)]
  pub enum CommandOutcome { Completed, ConfigSaved { revision: u64 } }
  #[derive(Serialize, Deserialize, Clone, PartialEq)]
  pub enum CommandError { Rejected(String), InvalidConfig(Vec<ConfigFieldError>), SaveFailed(String) }
  #[derive(Serialize, Deserialize, Clone, PartialEq)]
  pub struct StateFrame { pub snapshot: AppSnapshot, pub config: Config, pub config_revision: u64 }
  #[derive(Serialize, Deserialize, Clone, PartialEq)]
  pub enum ServerFrame {
      Hello { protocol_version: u32, daemon_pid: u32 },
      HelloRejected { reason: String },
      State(Box<StateFrame>),
      Response { request_id: u64, result: Result<CommandOutcome, CommandError> },
      DiagnosticsChunk { request_id: u64, seq: u32, final_chunk: bool, text: String },
      Shutdown,
  }
  #[derive(Serialize, Deserialize, Clone, PartialEq)]
  pub enum GuiFocusRequest { ShowSettings }
  #[derive(Serialize, Deserialize, Clone, PartialEq)]
  pub enum GuiFocusReply { Ack }

  pub enum ServerEvent {
      Connected { client: ClientId, pid: u32 },
      Command { client: ClientId, request_id: u64, command: DaemonCommand },
      Diagnostics { client: ClientId, request_id: u64 },
      Disconnected(ClientId),
  }
  pub struct ServerHandle;
  pub fn serve(listener: FrameListener, protocol_version: u32, events: Sender<ServerEvent>) -> Result<ServerHandle, IpcError>;
  impl ServerHandle {
      pub fn send_state(&self, client: ClientId, frame: StateFrame);
      pub fn broadcast_state(&self, frame: StateFrame);
      pub fn respond(&self, client: ClientId, request_id: u64, result: Result<CommandOutcome, CommandError>);
      pub fn send_diagnostics(&self, client: ClientId, request_id: u64, text: &str);
      pub fn broadcast_shutdown(&self);
      pub fn disconnect(&self, client: ClientId);
  }
  ```
- Framing: 4-byte big-endian length + JSON payload; reject zero/oversized lengths; UTF-8/JSON errors close only that connection. Handshake reads `Hello` with bounded timeout, rejects version mismatch with `HelloRejected` and closes, emits `Connected` only after acceptance. Chunk diagnostics responses in UTF-8-safe pieces smaller than `MAX_FRAME_BYTES`.
- Connection server: per-client reader and writer threads; `ServerEvent` channel is bounded and a full channel disconnects the offending client (never blocks the daemon); reader enforces handshake/first-frame/partial-frame timeouts; writer enforces bounded writes and disconnects on timeout; outbound bounded queue with latest-state coalescing (state updates replace unsent older state, responses/diagnostics/shutdown are not silently lost); max connections limit (e.g. 8). `send_*` methods on `ServerHandle` must never block on a client.
- Endpoint safety: Linux private owned runtime directory, socket mode 0600, reject symlink/non-socket/other-owner, remove stale socket only after checking no live listener; Windows per-session/per-user pipe with duplex mode, `PIPE_REJECT_REMOTE_CLIENTS`, and local client access; bind must not send application messages to a live previous listener.

- [ ] **Step 1: Write failing protocol/transport tests**

Add tests covering:
- `frame_roundtrip_handles_multiple_frames_and_payloads_larger_than_64k` (both platforms: Unix temp socket; Windows unique per-session/per-user pipe name) — bidirectional long-lived frames work and payloads larger than the old 64 KiB pipe buffer round-trip.
- `oversized_and_zero_length_frames_are_rejected_without_panicking` — send length 0 and `MAX_FRAME_BYTES + 1`, expect error/connection close, server remains usable.
- `protocol_version_mismatch_is_rejected_and_other_clients_continue`.
- `partial_or_silent_client_does_not_stall_server_events` — connect and send incomplete frame; within 2 seconds the server event channel still delivers another client’s `Connected`/`Command`.
- `stalled_reader_is_disconnected_without_blocking_server_or_other_client` — one client completes `Hello` then stops reading; another client remains responsive and daemon-side `send_state`/`broadcast_state` calls return promptly (bounded queue/coalescing test; no unbounded memory).
- `diagnostics_chunks_reassemble_in_order_and_stay_under_frame_limit` — multi-chunk text with multibyte UTF-8 and a chunk marked final.
- `duplicate_listener_bind_reports_already_running_or_io_error_without_sending_frames` and endpoint security tests (Unix mode/owner/symlink; Windows pipe naming/remote rejection) update existing tests.
- `focus_request_roundtrip_and_existing_gui_ack` — `GuiFocusRequest::ShowSettings` → `GuiFocusReply::Ack`.

- [ ] **Step 2: Run the new tests and verify failure**

```bash
cargo test -p vrc-ipc -- --test-threads=1
```

Expected: FAIL (new APIs/types missing).

- [ ] **Step 3: Implement framing, endpoints, protocol, server/client primitives**

Implement shared framing/protocol first, then Unix socket support, then Windows duplex named-pipe support using the existing per-session/per-user naming helpers and overlapped/timeout I/O patterns. Enforce the non-blocking/coalescing/disconnect rules in `ServerHandle` and per-client threads. Do not reuse the old one-message-then-close pipe behavior.

- [ ] **Step 4: Run tests and clippy for the crate**

```bash
cargo test -p vrc-ipc -- --test-threads=1
cargo clippy -p vrc-ipc --all-targets -- -D warnings
```

Expected: PASS on Linux; Windows-only tests must be run in the Windows CI job/machine and recorded there.

- [ ] **Step 5: Commit**

```bash
git add crates/ipc
git commit -m "feat: add versioned bidirectional local IPC"
```

---

### Task 3: Extract and Harden the Headless Recording Daemon

**Files:**
- Create: `crates/app/src/daemon/mod.rs`, `crates/app/src/daemon/runtime.rs`, `crates/app/src/daemon/ipc_bridge.rs`, `crates/app/src/daemon/settings_launcher.rs`
- Modify: `crates/app/src/lib.rs`, `crates/app/src/main.rs`, `crates/app/src/controller.rs`, `crates/app/src/commands.rs`, `crates/app/src/platform_linux.rs`, `crates/app/src/platform_windows.rs`, `crates/app/src/shell.rs` (remove UI/eframe/IPC-single-instance responsibilities from the old shell; move daemon event loop into `daemon/runtime.rs` and keep/move tests accordingly)
- Test: `crates/app/tests/daemon_runtime.rs` (new), `crates/app/tests/app_shell.rs`, `crates/app/src/daemon/*` unit tests, existing `controller_*` / `immediate` tests updated for new controller input if needed

**Interfaces:**
- Consumes: IPC types/`serve` from Task 2; existing `Controller`, `GstEngine`, `OscService`, platform tray/notifier/autostart/update, diagnostics.
- Produces:
  ```rust
  pub struct DaemonArgs { pub autostart: bool, pub test_source: bool, pub debug: bool }
  pub fn run_daemon(args: DaemonArgs) -> ExitCode; // platform dispatch builds platform parts then calls daemon::runtime

  pub trait SettingsLauncher: Send + Sync {
      fn open_settings(&self) -> Result<(), String>;
  }

  pub enum ControllerInput {
      Command(Command),
      SaveConfig { request_id: u64, config: Config },
  }
  #[derive(Debug, Clone, PartialEq)]
  pub enum SaveConfigOutcome {
      Saved(Config),
      Rejected(Vec<vrc_core::config::ConfigFieldError>),
      WriteFailed(String),
  }
  // Added to SideEffect:
  // ConfigSaveFinished { request_id: u64, outcome: SaveConfigOutcome }
  impl Controller {
      pub fn handle_input(&mut self, input: ControllerInput) -> Vec<SideEffect>;
      pub fn handle(&mut self, command: Command) -> Vec<SideEffect>; // delegates unchanged for existing tests
  }
  ```
- Daemon input/event handling:
  - `spawn_controller_with_remote` (or its daemon replacement) consumes `ControllerInput` and reports snapshots/effects; daemon owns the shared snapshot only for tray rendering and IPC state publication.
  - On startup, bind the daemon endpoint; if already running, exit success without replacing/opening anything. Register the IPC server and process `ServerEvent`s on a dedicated bridge/channel; never read/write sockets from controller/tray/update threads.
  - On `Connected`: send current `State` (snapshot + config + `config_revision`) without waiting for GUI requests. Maintain `config_revision: u64` starting at 0 and increment it whenever an accepted config change is applied/reloaded (client save, OSC immediate/audio toggle save, file reload). Broadcast coalesced `State` on snapshot/config changes.
  - Command mapping and replies:
    - Start/Stop → `Command::Start/Stop { origin: Ui }`; reply `Completed` without waiting for controller outcome (state events drive UI).
    - SaveConfig → `ControllerInput::SaveConfig`; on `ConfigSaveFinished::Saved` update/reload daemon config and OSC/autostart/i18n, publish new revision, then reply `Ok(ConfigSaved { revision })`; rejected → `Err(CommandError::InvalidConfig)`, write failure → `Err(CommandError::SaveFailed)` without changing revision.
    - OpenFolder → `Command::OpenOutputFolder`; CheckUpdate/ApplyUpdate → corresponding `Command` (record requester GUI PID in a shared registry for update waiting); `ApplyUpdate` preserves existing queue-until-idle-while-recording behavior.
    - First settings GUI connection → if `config.toml` is still missing, atomically save defaults as the daemon, mark initialized in memory, increment revision, and publish State before the GUI starts editing; later connections never overwrite an existing config. `--autostart` never connects a GUI, so it does not initialize the config.
    - GetDiagnostics → snapshot `Diagnostics::snapshot()` and send chunked response.
    - Quit → submit `Command::Quit`; once the controller reports quit/stop-finalized effects, broadcast `Shutdown`, drop/close the server best-effort, and exit. Do not wait for any client to acknowledge or disconnect.
  - Config/OSC: when OSC changes config, daemon's reload path refreshes its config copy, applies language/autostart/OSC service behavior, increments revision, and broadcasts State; save acknowledgement must only be sent after the reload and state publication are complete.
  - Tray/notifications/open-folder: daemon owns tray and notifier. Tray `OpenSettings` dispatches `SettingsLauncher::open_settings()` on a background worker; success/failure is reported asynchronously back to the event loop (log and notify on failure) and never blocks the controller/event loop or stops recording. Tray Start/Stop/CheckUpdate map to commands as before. Tray Quit uses the same quit/finalize path.
  - Signals/session end: Linux SIGTERM/SIGINT and Windows quit/session-end handler request `Command::Quit`; remove all `SharedUiContext`/window-close logic from daemon paths.
  - First-run: daemon does not itself open a GUI on any mode. The launcher/GUI decides when to show settings.

- [ ] **Step 1: Write failing daemon tests**

Using an in-process daemon harness with fake engine/platform plus a temp runtime endpoint (and real IPC client), cover:
- `daemon_publishes_initial_state_and_handles_start_stop_over_ipc` — Hello + initial State, Start → recording snapshot broadcast, Stop → idle and finalize requested.
- `client_save_succeeds_only_after_reload_and_revision_publish` — SaveConfig response contains the new revision and the State frame with that revision/config has already been broadcast; subscribed second client receives it.
- `client_save_rejected_or_write_failed_leaves_config_and_revision_unchanged` — validation error returned as `InvalidConfig` (old config retained); simulated atomic write failure returned as `SaveFailed` and old config/revision retained.
- `osc_config_change_increments_revision_and_broadcasts_to_clients` — simulate OSC immediate-mode/audio toggle save, assert State revision bumps and config is updated.
- `first_settings_gui_connection_writes_defaults_once_if_config_missing` — connect GUI client with no config file: daemon atomically writes defaults, bumps revision, and publishes state; after saving a non-default config and reconnecting, defaults do not overwrite it. A save failure logs/notifies without blocking the connection.
- `diagnostics_request_is_chunked_through_ipc_and_reassembles`.
- `tray_settings_launch_failure_or_hang_does_not_block_recording` — fake `SettingsLauncher` returns `Err` and another blocks for a long time; while launch is pending/failed, Start/Stop/OSC/tray commands and recording continuation work, and failure is reported without stopping the recording.
- `quit_while_stalled_client_connected_finalizes_and_exits_within_bound` — a client completes Hello then stops reading; send Quit, assert stop/finalize effect/state occurred, `Shutdown` was attempted, daemon exits within 2 seconds without waiting for client cleanup.
- `protocol_mismatch_and_malformed_client_do_not_affect_recording` — while recording, a wrong-version client is rejected and an incomplete-frame client times out; controller still accepts Stop.
- `tray_quit_requests_controller_quit_once_and_no_window_close_is_needed` — no UI context dependency remains.
- Keep existing controller/immediate/shell tests green, adapting `Shell` tests to daemon runtime where the shell type moved/renamed.

- [ ] **Step 2: Run focused tests and verify failure**

```bash
cargo test -p vrc-app --test daemon_runtime -- --test-threads=1
```

Expected: FAIL (new runtime/IPC mapping missing).

- [ ] **Step 3: Implement controller input/outcome and daemon runtime**

Refactor `Controller::save_config` so both legacy `Command::SaveConfig` tests and new client saves share one outcome path. Add `ControllerInput`/`SaveConfigOutcome`/`ConfigSaveFinished` and update controller worker input type. Move daemon-only shell logic (OSC service/retry, tray watcher/bridge, config reload, autostart, signals, update polling, immediate watcher, diagnostics, remote effects dispatcher) into `daemon/runtime.rs`, deleting UI/eframe/IPC-single-instance-specific code and fields from it. Implement `daemon/ipc_bridge.rs` to map `ServerEvent`s/replies and publish coalesced State frames. Implement `platform_*::run_daemon` setup (paths/config load/first-run state, platform deps, tray, notifier, autostart, GUI launcher using eventual Task 5 spawn helper—use a placeholder launcher trait implementation behind a clearly named function and replace it in Task 5 rather than blocking recording on a synchronous process spawn).

- [ ] **Step 4: Run daemon and adjacent test suites**

```bash
cargo test -p vrc-app --test daemon_runtime -- --test-threads=1
cargo test -p vrc-app --test controller_start_stop -- --test-threads=1
cargo test -p vrc-app --test controller_osc -- --test-threads=1
cargo test -p vrc-app --lib -- --test-threads=1
```

Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app
git commit -m "refactor: extract the headless recording daemon"
```

---

### Task 4: Convert the Settings Window into an IPC-Backed GUI Process

**Files:**
- Create: `crates/app/src/gui/mod.rs`, `crates/app/src/gui/client.rs`, `crates/app/src/gui/state.rs`, `crates/app/src/gui/actions.rs`, `crates/app/src/gui/focus.rs`
- Modify: `crates/app/src/lib.rs`, `crates/app/src/main.rs` (GUI entry wiring; final mode dispatch comes in Task 5)
- Modify: `crates/ui/Cargo.toml` (remove `vrc-diagnostics` if diagnostics text moves to shared state), `crates/ui/src/lib.rs`, `crates/ui/src/app.rs`, `crates/ui/src/model.rs`
- Test: `crates/ui/src/model.rs` unit tests, `crates/ui/src/app.rs` tests, `crates/app/tests/gui_client.rs` (new), `crates/app/src/gui/*` unit tests

**Interfaces:**
- Consumes: IPC protocol/types + `FrameConnection`/client primitives from Task 2; daemon endpoint and daemon behavior from Task 3; existing i18n/theme/fonts/UiAction/settings widgets.
- Produces:
  ```rust
  pub enum ConnectionState {
      Connecting,
      Connected { daemon_pid: u32 },
      Disconnected { reason: String },
  }
  #[derive(Clone, Debug, PartialEq)]
  pub enum SaveStatus {
      Idle,
      Pending { config: Config },
      Succeeded { config: Config, revision: u64 },
      Rejected { errors: Vec<ConfigFieldError> },
      Failed { message: String },
  }
  pub struct GuiState {
      pub snapshot: AppSnapshot,
      pub config: Config,
      pub config_revision: u64,
      pub connection: ConnectionState,
      pub save_status: SaveStatus,
      pub operation_error: Option<String>,
      pub diagnostics_text: String,
      pub closing: bool,
  }
  pub type SharedGuiState = Arc<RwLock<GuiState>>;
  pub struct UiDeps {
      pub state: SharedGuiState,
      pub actions: Sender<UiAction>,
      pub i18n: Arc<RwLock<I18n>>,
      pub focus_requested: Arc<AtomicBool>,
      pub context: SharedUiContext,
  }
  pub fn run_settings_window(deps: UiDeps) -> Result<(), eframe::Error>;
  pub fn spawn_gui_session(
      endpoint: PathBuf,
      daemon_test_source: bool,
      paths: Arc<dyn AppPaths>,
      initial_config_for_connecting_state: Config,
  ) -> GuiSession; // owns worker/reader/writer; no eframe init here

  // UiAction changes:
  // add Reconnect; Close stays local to the window; SaveConfig stays SaveConfig(Config)
  ```
- GUI state / model behavior:
  - Remove `run_settings_with_config` / config-arg construction from the window entry; the window is created from `SharedGuiState` (initial state has default config, `ConnectionState::Connecting`) and reads only local cached state every frame. GUI process never accesses `Controller`, `GstEngine`, `build_platform`, OSC, tray, notifier, or config files.
  - Starting/Stopping and other actions send `UiAction`s to the background action bridge; the bridge allocates request IDs, emits `ClientRequest::Command`, and never waits on the UI frame thread. `UiAction::Close` is handled locally by closing the window; it must not send an IPC command. `Reconnect` triggers the explicit ensure-daemon-and-connect path; no automatic daemon restart on disconnect.
  - `SettingsModel` consumes `GuiState::save_status` and config revision each frame:
    - Save button sends `SaveConfig(draft)` and marks pending; `last_saved` does not advance until `SaveStatus::Succeeded`.
    - `Succeeded`: advance `last_saved` to the acknowledged config/revision if it matches what was sent; clear pending/errors.
    - `Rejected`: copy returned `ConfigFieldError`s into `errors` and keep unsaved state; `Failed`: show an error banner with the message and keep unsaved state.
    - Remote revision update: if the local draft equals the previous saved baseline (no unsaved edits), replace draft + baseline with the daemon config; if there are unsaved edits, keep the draft, update baseline to the daemon config, and continue showing unsaved changes so saving sends the full draft without silently discarding edits.
  - `ConnectionState::Disconnected` shows a localized banner with the disconnect reason and a Reconnect button; Start/Stop/Save/OpenFolder/CheckUpdate/ApplyUpdate are disabled while disconnected; diagnostics text/copy and Close still work. `Shutdown` event from daemon sets `closing` and requests window close without sending anything back; EOF/IO error without Shutdown transitions to Disconnected and keeps the window open for explicit reconnect.
  - Startup: the GUI session worker tries to ensure the daemon exists when needed then connects with a bounded timeout, sends `Hello`, waits for `HelloAck`, and starts reading frames. Meanwhile the settings window can open immediately in `Connecting` state; startup failure/timeout becomes `Disconnected` with reason/retry (never hangs the frame thread).
  - Background session IO: reader thread handles `State`, `Response`, `DiagnosticsChunk`, `Shutdown` and updates `GuiState`; writer/action thread converts UI actions to requests and sets `Pending` for saves; poll `GetDiagnostics` periodically while connected (e.g. 1 s) and store the final reassembled text; responses with invalid/unknown request IDs or mismatched protocol become errors/disconnect without panicking. On daemon disconnect, stop polling/requests, mark Disconnected, and expose Reconnect.
  - `SharedUiContext`/`request_close` remain only GUI-process-internal (for Shutdown/focus handling); daemon never holds them.
  - Focus: GUI focus endpoint listener (wired fully in Task 5) accepts `ShowSettings`, sets `focus_requested`, wakes the egui context, and replies `Ack`; within the GUI process each frame handles `focus_requested` by focusing/raising the window (`ViewportCommand::Focus`, plus restore/unminimize if available).

- [ ] **Step 1: Write failing UI model and GUI client tests**

Unit tests in `crates/ui/src/model.rs` / `app.rs`:
- `save_is_not_marked_saved_until_daemon_ack` — click/save sets pending; `last_saved` and `can_save()` reflect unsaved until `SaveStatus::Succeeded` with matching config/revision.
- `rejected_save_shows_field_errors_and_keeps_unsaved_state` — errors populate `model.errors`, saved baseline unchanged.
- `failed_save_shows_banner_and_keeps_draft` — failure message stored, draft/baseline unchanged, can_save still true.
- `remote_config_revision_updates_clean_draft_and_preserves_unsaved_draft` — clean draft adopts daemon config; dirty draft is preserved while baseline/revision update and still shows unsaved.
- `disconnected_state_disables_recording_and_save_actions_but_allows_close_and_copy` — model flags/actions gating.
- `close_action_is_local_and_does_not_enqueue_ipc_request` — action bridge/window close path sends nothing to daemon.

GUI session tests in `crates/app/tests/gui_client.rs` using an in-process fake daemon over a real temp IPC endpoint:
- `hello_state_and_command_roundtrip_update_cached_state` — initial Connecting → Connected with daemon pid; incoming State updates snapshot/config/revision; Start/Stop commands reach server.
- `save_response_success_rejected_and_failure_update_save_status` — each response maps to Succeeded/Rejected/Failed; pending clears; request IDs correlate.
- `diagnostics_chunks_are_reassembled_into_cached_text`.
- `disconnect_marks_gui_disconnected_and_does_not_stop_daemon_or_auto_restart` — EOF/IPC error transitions to Disconnected, no daemon command sent, no auto spawn; Reconnect attempts again only when requested.
- `shutdown_event_requests_window_close_without_sending_quit` — fake daemon sends Shutdown; GUI sets closing/close request and does not send a response command.
- `invalid_protocol_response_does_not_panic_or_block_ui_state_reads`.
- `startup_daemon_start_timeout_becomes_disconnected_banner_not_hang` — session worker timeout sets Disconnected with reason; UI thread can still read state/close.
- Verify the GUI session worker has no GStreamer/controller construction path (unit/module wiring test or code review check; do not call `vrc_gstpipe::init` anywhere under `gui::`).

- [ ] **Step 2: Run focused tests and verify failure**

```bash
cargo test -p vrc-ui
cargo test -p vrc-app --test gui_client -- --test-threads=1
```

Expected: FAIL (new state/session APIs missing).

- [ ] **Step 3: Implement GUI state, client/session threads, action bridge, and UI model changes**

Move the settings-window dependency surface to `SharedGuiState`; implement GUI session connection/read/write/action/diagnostics threads using bounded channels and timeouts; ensure every state write is short-lived and never holds a lock while doing IO. Implement periodic diagnostics polling and chunk reassembly. Keep eframe/egui behavior and existing fields/layout; add localized strings for connection/save/reconnect banners (ja/en plus locale-key tests). Implement focus request handling within the GUI process.

- [ ] **Step 4: Run UI/GUI tests and existing core tests**

```bash
cargo test -p vrc-ui
cargo test -p vrc-app --test gui_client -- --test-threads=1
cargo test -p vrc-app --lib -- --test-threads=1
cargo test -p vrc-core
```

Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/ui crates/app
git commit -m "feat: back the settings window with an IPC GUI process"
```

---

### Task 5: Launch Modes, Detached Process Lifecycle, Single Instance, and Isolation Tests

**Files:**
- Create: `crates/app/src/args.rs` (move `AppArgs` / `ApplyUpdateArgs` out of the old shell and add role/mode resolution; re-export from `lib.rs` as needed), `crates/app/src/process.rs`, `crates/app/src/gui/launcher.rs` (or finish `gui/focus.rs`), `crates/test-support/src/bin/` or a `required-features = ["test-source"]` `vrc-gui-stub` test helper binary (not packaged)
- Modify: `crates/app/src/main.rs`, `crates/app/src/lib.rs`, `crates/app/src/daemon/settings_launcher.rs`, `crates/app/src/platform_linux.rs`, `crates/app/src/platform_windows.rs`, `crates/app/Cargo.toml` if declaring the test-only helper bin
- Test: `crates/app/src/args.rs` unit tests, `crates/app/tests/process_split.rs` (new, gated on `test-source` where recording via test input is used), `crates/app/tests/app_shell.rs` / existing main tests updated; `.github/workflows/windows.yml` and `scripts/check-linux.sh` if adding the new test command

**Interfaces:**
- Consumes: IPC daemon server/client, GUI session, daemon runtime, platform paths/autostart, `SettingsLauncher`.
- Produces:
  ```rust
  pub enum AppMode {
      Check,
      UpdateHelper(ApplyUpdateArgs),
      Daemon(DaemonArgs),
      SettingsGui(GuiArgs),
      Launcher(LauncherArgs),
  }
  pub struct GuiArgs { pub test_source: bool, pub debug: bool, pub show_settings: bool }
  pub struct LauncherArgs { pub test_source: bool, pub debug: bool, pub autostart: bool }

  pub struct DetachedChild { pub pid: u32 }
  pub fn spawn_detached(exe: &Path, args: &[OsString]) -> io::Result<DetachedChild>;
  pub fn ensure_daemon(exe: &Path, runtime_dir: &Path, test_source: bool, timeout: Duration) -> Result<(), LaunchError>;
  pub enum LaunchError { Spawn(io::Error), Timeout, Unresponsive(String) }
  pub fn launch_or_focus_settings(exe: &Path, runtime_dir: &Path) -> Result<(), LaunchError>;
  ```
- Mode resolution (preserve existing flags; add hidden/internal `--daemon` and `--settings`; reject conflicting role flags with a clear usage/error):
  - `--check` → CLI check, no daemon/window (keep Windows pre-Windows-11-gate behavior).
  - `--apply-update ...` → update helper mode, no GStreamer/GUI/daemon IPC.
  - `--daemon` or `--autostart` → daemon in the current process (`autostart=true` for `--autostart`); second daemon exits success; never opens GUI.
  - `--settings` or `--show-settings` → GUI process; worker ensures the daemon exists if missing (detached self `--daemon`, forwarding `--test-source` when requested, never forwarding `--debug`), waits up to 10 s for the endpoint, opens/focuses the single settings window; if startup fails, window shows Disconnected/Retry or exits with a clear error, while any existing daemon/recording is untouched.
  - No role flags → launcher:
    - If daemon endpoint is reachable: `launch_or_focus_settings` (open/focus settings).
    - Else spawn detached daemon (`--daemon`, forwarding `--test-source` only), wait up to 10 s for readiness; if config file is missing and this is not `--autostart` (autostart already maps to daemon), `launch_or_focus_settings`; otherwise exit success and leave daemon/tray running. Spawn/readiness failure reports an error and exits nonzero.
- `spawn_detached`:
  - Linux: new session / process group (`setsid` or `CommandExt::process_group(0)` as appropriate), stdin/stdout/stderr null, no shell, verify child continues after parent exits.
  - Windows: `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP` (or `CREATE_NO_WINDOW` as appropriate for the daemon), null stdio, no inherited handles, hidden/no console window, no shell.
  - Reap children in a small detached reaper thread so daemon/GUI never block or create zombies; dropping `DetachedChild` must not kill the child.
- `launch_or_focus_settings`:
  - Try connecting to `gui_endpoint` with a short timeout; if present send `GuiFocusRequest::ShowSettings`, wait bounded (e.g. 1 s) for `GuiFocusReply::Ack`. On ack return success without spawning.
  - If endpoint absent/refused, spawn detached `exe --settings`.
  - If endpoint accepts but does not ack within the bound or connection times out, return `LaunchError::Unresponsive` without blocking or spawning duplicates; caller logs/notifies and daemon/recording continue.
- GUI single instance / focus:
  - GUI process binds `gui_endpoint` before/while starting the window; if already bound, send focus request/ack and exit (bounded, no hang if unresponsive — report error and exit nonzero rather than spawning a duplicate window).
  - Focus listener thread accepts requests, sets `focus_requested`, wakes the egui context (`request_repaint`), and replies `Ack`; window frame handles focus/restore. Listener stops on GUI exit; endpoint cleanup is safe.
- Tray/daemon integration:
  - Platform `SettingsLauncher` uses `launch_or_focus_settings` on the daemon's background worker (spawn detached GUI, never wait for GUI lifetime); failures log/notify asynchronously. Tray never waits for focus ack on the daemon event loop.
- Shutdown:
  - Daemon Quit path stops/finalizes, broadcasts `Shutdown`, closes server, exits bounded without waiting for GUI; GUI sees `Shutdown` and closes its window; if GUI is already gone/hung, daemon exits regardless and recording is already finalized.
  - Linux SIGTERM/SIGINT and Windows session-end/quit handler in daemon go through this Quit path; remove old signal/UI-context bridges that only closed the settings window.
  - Closing GUI window sends no IPC command and simply drops the socket/exits; daemon continues.
  - On daemon disconnect without Shutdown, GUI shows Disconnected (already Task 4); Reconnect invokes `ensure_daemon` only on explicit user action (after `Connecting`), never automatically.
- Test-only helper:
  - Add a non-packaged `vrc-gui-stub` binary (required feature `test-source`) with modes to connect as a GUI client and hold/stall reading, exit normally, or wait to be killed; use it to simulate real separate GUI processes in process tests. Ensure stage/package scripts never copy/install it.

- [ ] **Step 1: Write failing mode/lifecycle and process isolation tests**

Unit tests in `args.rs` / launcher / process tests:
- `mode_resolution_covers_all_flags_and_rejects_conflicts` — table-driven tests for `--check`, `--apply-update`, `--daemon`, `--autostart`, `--settings`, `--show-settings`, no args; `--autostart` always daemon; conflicting combinations error; `--test-source`/`--debug` preserved only where specified.
- `autostart_mode_never_opens_settings` — mode + launcher logic test: existing/absent daemon and config paths never call GUI launch in `--autostart`.
- `launcher_starts_daemon_and_only_opens_settings_on_first_run_or_existing_daemon` — fake endpoint/spawner tests for: daemon absent + no config → daemon spawned + settings launched; daemon absent + config exists → daemon spawned only; daemon present → settings focused/launched; spawn failure/timeout → error.
- `launch_or_focus_returns_bounded_when_existing_gui_is_unresponsive` — fake GUI endpoint accepts connection but never acks; call returns `Unresponsive` within ~1–2 s and does not spawn/block.
- `detached_child_survives_parent_and_has_no_inherited_stdio` — Unix/Windows process helper test (spawn a small test process, parent exits, child still running/killable; stdout/stderr not held open by child).
- `gui_focus_request_acks_and_sets_focus_flag_once` — GUI focus listener test with real endpoint.
- Existing packaging/autostart tests updated only where they assert process behavior; generated autostart commands still `--autostart`.

Process isolation tests in `crates/app/tests/process_split.rs` (using the built real binary + `vrc-gui-stub` + real IPC, isolated temp config/runtime/video dirs; Linux sets XDG env vars, Windows sets APPDATA/LOCALAPPDATA/USERPROFILE; unique runtime endpoint; cleanup kills any leftover test processes):
- `daemon_records_and_finalizes_through_ipc_without_any_gui` — spawn `--daemon --test-source --debug` (or test-source feature binary), connect via `vrc-ipc` test client, Hello/State, Start, wait for Recording, Stop, wait for Idle; assert an MP4 exists in the isolated output dir, is non-empty, and finalizes (ffprobe if available on Linux; at least non-empty/valid header + expected size/stop response on both). Kill/cleanup daemon.
- `gui_process_exit_and_kill_do_not_affect_daemon_recording` — while daemon records, spawn `vrc-gui-stub hold`, let it connect, then terminate it; daemon remains Recording (snapshot/command responsiveness), then Stop finalizes a valid file.
- `stalled_gui_process_does_not_block_daemon_recording_or_quit` — spawn `vrc-gui-stub stall` and stop it reading; drive state changes/large diagnostics/commands; assert daemon still accepts Stop and finalizes within a tight bound; test Quit with stalled stub still connected finalizes and daemon exits within bound.
- `gui_launch_failure_does_not_affect_recording` — daemon recording + attempt to launch/focus a nonexistent GUI executable or a stub mode that exits immediately; assert error is observed by caller/launcher without blocking, daemon stays Recording, then Stop finalizes. Also cover real GUI process startup failure where feasible (e.g. invalid display env on Linux); if not automatable on Windows CI, cover via daemon fake launcher test and record acceptance row.
- `closing_gui_connection_does_not_send_quit_or_stop` — connect stub that exits cleanly (normal close), assert daemon remains Recording until explicit Stop/Quit.
- `duplicate_daemon_launch_does_not_replace_recorder_or_lose_recording` — start daemon + recording, spawn second `--daemon`, second exits without disturbing state/file; first still stops/finalizes.
- `gui_single_instance_focus_is_bounded_and_no_duplicate_window_when_unresponsive` — focus endpoint tests (may be in-process if GUI window unavailable headless).
- `config_save_from_ipc_survives_gui_exit` — connected stub/client sends SaveConfig, receives success, disconnects/exits; config file contains saved values and a fresh daemon/GUI reads them; daemon stays alive.

- [ ] **Step 2: Run tests and verify failure**

```bash
cargo test -p vrc-app --lib -- --test-threads=1
cargo test -p vrc-app --features test-source --test process_split -- --test-threads=1
```

Expected: FAIL before implementation (mode/launcher/process APIs and new binary missing).

- [ ] **Step 3: Implement mode resolution, detached spawning, launchers, and shutdown cleanup**

Move arg parsing out of the old shell; implement `process.rs` detached spawn/reaper and readiness polling; implement GUI focus listener + `launch_or_focus_settings`; wire `main.rs` to `vrc-gstpipe::init` only on daemon paths (and CLI check/update helper rules) so GUI path never initializes GStreamer or builds platform recording deps. Implement daemon platform launchers using the shared helper asynchronously. Replace old signal/UI-context bridges with daemon-only command paths; ensure GUI close naturally exits without IPC quit. Add/complete the test-only stub binary and process test env isolation. Update CI and check scripts to run the new `process_split` suite with `--features test-source` on Linux and Windows.

- [ ] **Step 4: Run all lifecycle/process tests**

```bash
cargo test -p vrc-app --lib -- --test-threads=1
cargo test -p vrc-app --features test-source --test process_split -- --test-threads=1
cargo test -p vrc-ipc -- --test-threads=1
```

Expected: PASS on Linux; run the Windows equivalents in `.github/workflows/windows.yml` / on Windows and record results.

- [ ] **Step 5: Commit**

```bash
git add crates/app crates/test-support .github/workflows/windows.yml scripts/check-linux.sh
git commit -m "feat: split daemon and settings GUI into separate processes"
```

---

### Task 6: Update, Autostart, Packaging, Acceptance, and User Documentation

**Files:**
- Modify: `crates/app/src/update.rs`, `crates/app/src/update_helper.rs`, `crates/app/src/args.rs` (multi wait-pid args), `crates/updater/src/apply.rs`, `crates/updater/src/*` tests as needed, `crates/app/tests/update_guard.rs`, `crates/app/tests/update_helper.rs` (or existing helper tests)
- Modify: `crates/app/src/platform_linux.rs`, `crates/app/src/platform_windows.rs` (update backend wiring with GUI PID registry), `crates/ipc`/daemon GUI PID registry as needed
- Modify: `crates/platform-linux/src/autostart.rs` / `crates/platform-windows/src/autostart.rs` tests only if needed (commands stay `--autostart`), `packaging/windows/installer.iss` only if verification shows a needed change (keep `--autostart` / settings shortcut `--show-settings` semantics), `scripts/test-installer.ps1`, `scripts/acceptance-windows.ps1`, `scripts/acceptance-linux.sh`, `.github/workflows/windows.yml` / packaging CI as needed
- Modify: `README.md`, `docs/setup/linux.md`, `docs/setup/windows.md`, `docs/acceptance.md`, relevant docs/osc if process/close/autostart behavior is described

**Interfaces:**
- Consumes: process split from Tasks 2–5; existing updater/manifest/installer/autostart tools.
- Produces: update application coordinated across daemon + GUI, daemon-only autostart semantics verified, packaging/installer/acceptance/docs updated.

- [ ] **Step 1: Write failing update/multi-pid and packaging expectation tests**

- Update helper: `ApplyUpdateArgs` accepts repeated `--wait-pid` (keep at least one required; store `wait_pids: Vec<u32>`). Add `wait_for_pids(pids: &[u32], timeout: Duration)` waiting for all with one overall deadline (not per-PID multiplication); tests with two real long-lived/current test process filters/pids and timeout behavior, plus existing single-pid tests adapted.
- Update applier/runner tests: `spawn_after_exit` / wait list waits for the daemon PID and registered GUI PIDs; assert generated args include all PIDs and that Windows installer args still include `/CLOSEAPPLICATIONS`, Apr/Arch portable spawn args still restart correctly. `GuiRegistry` registers GUI PIDs on accepted Hello and removes them on disconnect; update backend receives a snapshot of them when applying.
- Daemon/updater wiring tests: after update apply succeeds while recording is idle, daemon issues `Shutdown`, finalizes/stops (if recording was pending stop it is already finalized), and exits; GUI receives `Shutdown`/closes; update helper waits listed PIDs; if GUI is stalled, helper/daemon bound still holds (no infinite wait; update failure semantics recorded).
- Autostart/installer expectations: existing autostart tests continue to expect `--autostart`; add/verify test that `--autostart` mode starts daemon only/no window. Update `scripts/test-installer.ps1` and `scripts/acceptance-*.ps1`/`*.sh` as needed for daemon-only autostart and new process discovery (do not have tests wait for a main window that no longer appears on autostart; terminate daemon cleanly instead of only killing GUI). Tests in script test suites / PowerShell script syntax checks as available.
- Docs acceptance rows: add explicit rows for GUI kill/freeze/launch-failure isolation, close window while recording, tray Quit finalizes and closes GUI, daemon-only autostart, second-instance focus, save rejection/ack, update with GUI open/stalled, Linux/Windows real recording start/finalize. Mark automatic vs manual and existing verified/unverified status honestly.

- [ ] **Step 2: Run tests and verify failure**

```bash
cargo test -p vrc-app --test update_guard -- --test-threads=1
cargo test -p vrc-updater -- --test-threads=1
cargo test -p vrc-app --lib -- --test-threads=1
```

Expected: new multi-pid/update coordination tests FAIL first.

- [ ] **Step 3: Implement update coordination and packaging/docs updates**

- Track connected GUI PIDs in a shared daemon registry; pass to update backend/helper spawn paths.
- Extend update helper args parsing and `wait_for_pids`; update `ApplyUpdateArgs` validation/usage and tests. For portable helpers/AppImage/deb/Arch appliers pass all wait PIDs (daemon + registered GUIs); Windows installer relies on `/CLOSEAPPLICATIONS` and receives Shutdown broadcast; handle/restore failure paths as existing code does.
- Daemon apply flow: queued apply while recording preserves no-interruption behavior; on success issue `Shutdown`, exit; ensure GUI closes window on Shutdown and no stale GUI reconnects to new daemon with incompatible version silently (if it receives connection refused/disconnect it stays disconnected until user action; new daemon starts via existing launcher semantics).
- Keep generated autostart/shortcut commands (`--autostart`, `--show-settings`) compatible; update scripts that assume a single process/window on autostart to use daemon lifecycle, process cleanup, and new settings launch activation. Ensure stage/package scripts copy only the main executable (not the test-only stub).
- Update README/setup docs (Japanese) describing: closing settings window does not stop recording; tray Quit stops/finalizes before exit; GUI can be relaunched/auto-starts daemon; autostart starts background daemon only; update may close the settings window; diagnostics/connection state behavior. Update `docs/acceptance.md` with the new matrix and evidence instructions.

- [ ] **Step 4: Run focused tests and script checks**

```bash
cargo test -p vrc-app --test update_guard -- --test-threads=1
cargo test -p vrc-updater -- --test-threads=1
cargo test -p vrc-app --lib -- --test-threads=1
bash -n scripts/acceptance-linux.sh scripts/check-linux.sh
```

On Windows run the installer/acceptance script checks available in CI/local (at minimum PowerShell parse/smoke tests and the installer test where the environment supports Inno Setup). Expected: PASS for executed checks; record unavailable OS/script checks as unverified.

- [ ] **Step 5: Commit**

```bash
git add crates/app crates/updater crates/platform-linux crates/platform-windows packaging scripts .github README.md docs
git commit -m "feat: coordinate updates and autostart across daemon and GUI"
```

---

### Task 7: Final Verification and Real-Machine Acceptance Record

**Files:**
- Modify: `docs/acceptance.md` with final evidence/status.

**Interfaces:**
- Consumes: Tasks 1–6.
- Produces: complete automated verification summary plus explicit real-machine acceptance status for Linux and Windows.

- [ ] **Step 1: Run formatting and lint**

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

Expected: PASS.

- [ ] **Step 2: Run the complete Linux test matrix**

```bash
cargo test --workspace -- --test-threads=1
cargo test -p vrc-app --features test-source --test process_split -- --test-threads=1
cargo test -p vrc-app --test end_to_end_linux -- --test-threads=1
```

Also run `scripts/check-linux.sh` / package check scripts available in the environment. Expected: PASS.

- [ ] **Step 3: Run the Windows CI-equivalent matrix**

Run all jobs/commands from `.github/workflows/windows.yml` on Windows/CI, including `vrc-ipc` tests, `vrc-app` unit/windows/platform tests, `process_split` with `--features test-source`, gstpipe tests, `--check`, staged/installed checks, and installer smoke tests where required tooling exists. Record results; do not mark unavailable hardware rows verified.

- [ ] **Step 4: Execute or record the real-machine acceptance checklist**

On Linux and Windows desktops, verify and record in `docs/acceptance.md`:
- normal launch with no daemon: daemon starts detached, first-run settings opens only when appropriate, tray persists after settings window closes;
- close settings window via UI button and OS close while recording active: window disappears within 5 s, daemon/tray/OSC keep recording, later Stop finalizes valid MP4;
- kill/hang settings GUI process while recording: daemon keeps recording, Stop/Quit finalizes; tray and OSC still work;
- launch failure of GUI (if reproducible on test machine, e.g. missing display / forced bad executable) does not affect running recording;
- explicit Quit stops/finalizes and closes GUI (or exits without waiting for a hung GUI);
- second launch / tray Settings focuses existing GUI; repeated clicks do not create multiple windows;
- `--autostart`/installer Run entry starts daemon only, no window; login autostart works;
- config save success/rejection/write failure and concurrent OSC change revision behavior;
- update flow with GUI open and with recording active/queued; verifies verified manifests/signatures and restart behavior;
- recording start/finalize with test-source and real input from both OSes (including whatever Plan 01 verification was pending).

If any item cannot be executed in the current environment, mark it **未検証** with the exact manual steps and do not claim completion for that item.

- [ ] **Step 5: Commit final acceptance record**

```bash
git add docs/acceptance.md
git commit -m "docs: record daemon and GUI separation acceptance"
```

- [ ] **Step 6: Report final status**

Summarize files/commits, automated test results, real-machine results, and all unverified items. Stop; do not begin unrelated work.

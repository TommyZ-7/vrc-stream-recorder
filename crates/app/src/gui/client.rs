// SPDX-License-Identifier: GPL-3.0-or-later

//! Background IPC client for the settings GUI process.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TryRecvError, unbounded};
use vrc_core::config::{Config, Language};
use vrc_core::i18n::I18n;
use vrc_ipc::{
    ClientKind, ClientRequest, CommandError, CommandOutcome, FrameConnection, IpcError,
    PROTOCOL_VERSION, ServerFrame,
};
use vrc_platform::AppPaths;
use vrc_ui::{
    ConnectionState, GuiState, SaveStatus, SharedGuiState, SharedUiContext, UiAction, UiDeps,
};

use crate::gui::actions::{RequestIds, RequestKind, TranslatedAction, translate_action};
use crate::process::ensure_daemon;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const DIAGNOSTICS_INTERVAL: Duration = Duration::from_secs(1);

/// Running settings GUI session: state cache, action sender, and UI handles.
pub struct GuiSession {
    pub state: SharedGuiState,
    pub actions: Sender<UiAction>,
    pub i18n: Arc<RwLock<I18n>>,
    pub focus_requested: Arc<AtomicBool>,
    pub context: SharedUiContext,
    pub endpoint: PathBuf,
    pub daemon_test_source: bool,
    pub paths: Arc<dyn AppPaths>,
}

impl GuiSession {
    /// Build the window dependency bundle for this session.
    pub fn deps(&self) -> UiDeps {
        UiDeps {
            state: Arc::clone(&self.state),
            actions: self.actions.clone(),
            i18n: Arc::clone(&self.i18n),
            focus_requested: Arc::clone(&self.focus_requested),
            context: Arc::clone(&self.context),
        }
    }
}

/// Spawn the GUI session worker. It never initializes GStreamer or constructs
/// a controller; all recording work stays in the daemon process.
pub fn spawn_gui_session(
    endpoint: PathBuf,
    daemon_test_source: bool,
    paths: Arc<dyn AppPaths>,
    initial_config_for_connecting_state: Config,
) -> GuiSession {
    let state = vrc_ui::shared_gui_state(initial_config_for_connecting_state.clone());
    let i18n = Arc::new(RwLock::new(I18n::new(resolve_language(
        initial_config_for_connecting_state.system.language,
    ))));
    let focus_requested = Arc::new(AtomicBool::new(false));
    let context = vrc_ui::new_context_handle();
    let (actions, actions_rx) = unbounded();

    let thread_state = Arc::clone(&state);
    let thread_i18n = Arc::clone(&i18n);
    let thread_endpoint = endpoint.clone();
    let thread_paths = Arc::clone(&paths);
    let _session_thread = thread::Builder::new()
        .name("gui-ipc-session".to_owned())
        .spawn(move || {
            session_worker(
                thread_state,
                thread_i18n,
                actions_rx,
                thread_endpoint,
                thread_paths,
                daemon_test_source,
            );
        })
        .expect("failed to spawn the GUI IPC session worker");

    GuiSession {
        state,
        actions,
        i18n,
        focus_requested,
        context,
        endpoint,
        daemon_test_source,
        paths,
    }
}

fn resolve_language(setting: Language) -> Language {
    Language::resolve(setting, sys_locale::get_locale().as_deref())
}

fn session_worker(
    state: SharedGuiState,
    i18n: Arc<RwLock<I18n>>,
    actions_rx: Receiver<UiAction>,
    endpoint: PathBuf,
    paths: Arc<dyn AppPaths>,
    daemon_test_source: bool,
) {
    loop {
        let mut connection_result = attempt_connect(&endpoint, &state, &i18n);
        if connection_result.is_err() {
            connection_result = ensure_and_retry_connect(
                &state,
                &i18n,
                &endpoint,
                paths.as_ref(),
                daemon_test_source,
            );
        }
        match connection_result {
            Ok(connection) => match run_connected(connection, &state, &i18n, &actions_rx) {
                ConnectedExit::Shutdown | ConnectedExit::ActionsClosed => return,
                ConnectedExit::Disconnected(reason) => {
                    resolve_lost_saves(&state, &actions_rx, &reason);
                    mark_disconnected(&state, &reason);
                }
            },
            Err(reason) => {
                resolve_lost_saves(&state, &actions_rx, &reason);
                mark_disconnected(&state, &reason);
            }
        }

        if !wait_for_reconnect(&state, &actions_rx) {
            return;
        }
        set_connecting(&state);
    }
}

fn ensure_and_retry_connect(
    state: &SharedGuiState,
    i18n: &Arc<RwLock<I18n>>,
    endpoint: &Path,
    paths: &dyn AppPaths,
    daemon_test_source: bool,
) -> Result<FrameConnection, String> {
    let exe = std::env::current_exe().map_err(|err| format!("cannot locate executable: {err}"))?;
    let runtime_dir = paths.runtime_dir();
    ensure_daemon(
        &exe,
        &runtime_dir,
        daemon_test_source,
        Duration::from_secs(10),
    )
    .map_err(|err| format!("daemon could not be started: {err}"))?;
    attempt_connect(endpoint, state, i18n)
}

fn set_connecting(state: &SharedGuiState) {
    let mut guard = state
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.connection = ConnectionState::Connecting;
    guard.config_received = false;
    guard.operation_error = None;
}

/// Any save that was pending or still queued when the connection broke is
/// explicitly failed so the UI can clear its pending state and allow retry.
fn resolve_lost_saves(state: &SharedGuiState, actions_rx: &Receiver<UiAction>, reason: &str) {
    let mut lost = matches!(
        state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .save_status,
        SaveStatus::Pending { .. }
    );
    for action in actions_rx.try_iter() {
        if matches!(action, UiAction::SaveConfig(_)) {
            lost = true;
        }
    }
    if lost {
        state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .save_status = SaveStatus::Failed {
            message: format!("connection lost before settings were saved: {reason}"),
        };
    }
}

fn mark_disconnected(state: &SharedGuiState, reason: &str) {
    let mut guard = state
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.connection = ConnectionState::Disconnected {
        reason: reason.to_owned(),
    };
    if matches!(guard.save_status, SaveStatus::Pending { .. }) {
        guard.save_status = SaveStatus::Failed {
            message: format!("connection lost: {reason}"),
        };
    }
}

/// Wait while disconnected. Only an explicit Reconnect action starts another
/// connection attempt; closing the session channel stops the worker.
fn wait_for_reconnect(state: &SharedGuiState, actions_rx: &Receiver<UiAction>) -> bool {
    loop {
        match actions_rx.recv_timeout(POLL_INTERVAL) {
            Ok(UiAction::Reconnect) => return true,
            Ok(UiAction::SaveConfig(_)) => {
                state
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .save_status = SaveStatus::Failed {
                    message: "connection lost before settings could be saved".to_owned(),
                };
            }
            Ok(_) => {}
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                let closing = state.read().map(|guard| guard.closing).unwrap_or(false);
                if closing {
                    return false;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return false,
        }
    }
}

fn attempt_connect(
    endpoint: &Path,
    state: &SharedGuiState,
    i18n: &Arc<RwLock<I18n>>,
) -> Result<FrameConnection, String> {
    let mut connection = FrameConnection::connect(endpoint, CONNECT_TIMEOUT)
        .map_err(|err| format!("connect failed: {err}"))?;

    let hello = ClientRequest::Hello {
        protocol_version: PROTOCOL_VERSION,
        kind: ClientKind::SettingsGui,
        pid: std::process::id(),
    };
    let payload =
        serde_json::to_vec(&hello).map_err(|err| format!("hello encode failed: {err}"))?;
    connection
        .send(&payload)
        .map_err(|err| format!("hello send failed: {err}"))?;

    let reply = connection
        .recv(HANDSHAKE_TIMEOUT)
        .map_err(|err| format!("handshake failed: {err}"))?;
    let frame: ServerFrame =
        serde_json::from_slice(&reply).map_err(|err| format!("invalid handshake frame: {err}"))?;
    match frame {
        ServerFrame::Hello {
            protocol_version,
            daemon_pid,
        } if protocol_version == PROTOCOL_VERSION => {
            {
                let mut guard = state
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.connection = ConnectionState::Connected { daemon_pid };
                guard.config_received = false;
                guard.operation_error = None;
                guard.closing = false;
            }
            let config = state
                .read()
                .map(|guard| guard.config.clone())
                .unwrap_or_default();
            i18n.write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .set_language(resolve_language(config.system.language));
            Ok(connection)
        }
        ServerFrame::Hello {
            protocol_version, ..
        } => Err(format!(
            "protocol version mismatch: daemon={protocol_version}, gui={PROTOCOL_VERSION}"
        )),
        ServerFrame::HelloRejected { reason } => Err(format!("connection rejected: {reason}")),
        other => Err(format!("unexpected handshake frame: {other:?}")),
    }
}

enum ConnectedExit {
    Shutdown,
    ActionsClosed,
    Disconnected(String),
}

#[allow(clippy::large_enum_variant)]
enum PendingRequest {
    Simple,
    Save { config: Config },
}

struct DiagnosticsAssembly {
    request_id: u64,
    next_seq: u32,
    text: String,
}

fn run_connected(
    mut connection: FrameConnection,
    state: &SharedGuiState,
    i18n: &Arc<RwLock<I18n>>,
    actions_rx: &Receiver<UiAction>,
) -> ConnectedExit {
    let ids = RequestIds::new();
    let mut pending: HashMap<u64, PendingRequest> = HashMap::new();
    let mut diagnostics: Option<DiagnosticsAssembly> = None;
    let mut next_diagnostics_at = Instant::now();
    let mut first_state = true;

    loop {
        loop {
            match actions_rx.try_recv() {
                Ok(action) => match translate_action(action, &ids) {
                    TranslatedAction::LocalClose | TranslatedAction::Ignored => {}
                    TranslatedAction::Reconnect => {
                        // Reconnect is only exposed while disconnected; if it
                        // arrives while connected, keep the current session.
                    }
                    TranslatedAction::Request {
                        request_id,
                        request,
                        kind,
                    } => {
                        if let RequestKind::Save { ref config } = kind {
                            let mut guard = state
                                .write()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.save_status = SaveStatus::Pending {
                                config: config.clone(),
                            };
                            guard.operation_error = None;
                        }
                        let payload = match serde_json::to_vec(&request) {
                            Ok(payload) => payload,
                            Err(err) => {
                                return ConnectedExit::Disconnected(format!(
                                    "request encode failed: {err}"
                                ));
                            }
                        };
                        if let Err(err) = connection.send(&payload) {
                            return ConnectedExit::Disconnected(format!("IPC send failed: {err}"));
                        }
                        pending.insert(
                            request_id,
                            match kind {
                                RequestKind::Simple => PendingRequest::Simple,
                                RequestKind::Save { config } => PendingRequest::Save { config },
                            },
                        );
                    }
                },
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return ConnectedExit::ActionsClosed,
            }
        }

        if diagnostics.is_none() && Instant::now() >= next_diagnostics_at {
            let request_id = ids.next();
            let request = ClientRequest::GetDiagnostics { request_id };
            let payload = match serde_json::to_vec(&request) {
                Ok(payload) => payload,
                Err(err) => {
                    return ConnectedExit::Disconnected(format!(
                        "diagnostics request encode failed: {err}"
                    ));
                }
            };
            if let Err(err) = connection.send(&payload) {
                return ConnectedExit::Disconnected(format!("IPC send failed: {err}"));
            }
            diagnostics = Some(DiagnosticsAssembly {
                request_id,
                next_seq: 0,
                text: String::new(),
            });
            next_diagnostics_at = Instant::now() + DIAGNOSTICS_INTERVAL;
        }

        match connection.recv(POLL_INTERVAL) {
            Ok(payload) => {
                let frame: ServerFrame = match serde_json::from_slice(&payload) {
                    Ok(frame) => frame,
                    Err(err) => {
                        return ConnectedExit::Disconnected(format!("invalid IPC frame: {err}"));
                    }
                };
                match handle_server_frame(
                    frame,
                    state,
                    i18n,
                    &mut pending,
                    &mut diagnostics,
                    &mut first_state,
                ) {
                    FrameOutcome::Continue => {}
                    FrameOutcome::Shutdown => return ConnectedExit::Shutdown,
                    FrameOutcome::Disconnect(reason) => {
                        return ConnectedExit::Disconnected(reason);
                    }
                }
            }
            Err(IpcError::Timeout) => {}
            Err(err) => return ConnectedExit::Disconnected(format!("IPC read failed: {err}")),
        }
    }
}

enum FrameOutcome {
    Continue,
    Shutdown,
    Disconnect(String),
}

fn handle_server_frame(
    frame: ServerFrame,
    state: &SharedGuiState,
    i18n: &Arc<RwLock<I18n>>,
    pending: &mut HashMap<u64, PendingRequest>,
    diagnostics: &mut Option<DiagnosticsAssembly>,
    first_state: &mut bool,
) -> FrameOutcome {
    match frame {
        ServerFrame::State(frame) => {
            let language_changed = {
                let mut guard = state
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let first_state_for_connection = *first_state || !guard.config_received;
                let changed = first_state_for_connection
                    || guard.config.system.language != frame.config.system.language;
                if first_state_for_connection {
                    guard.config_epoch = guard.config_epoch.wrapping_add(1);
                    guard.config_received = true;
                }
                guard.snapshot = frame.snapshot;
                guard.config = frame.config.clone();
                guard.config_revision = frame.config_revision;
                changed
            };
            *first_state = false;
            if language_changed {
                i18n.write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .set_language(resolve_language(frame.config.system.language));
            }
            FrameOutcome::Continue
        }
        ServerFrame::Response { request_id, result } => {
            let Some(request) = pending.remove(&request_id) else {
                return FrameOutcome::Disconnect(format!(
                    "unexpected response for request id {request_id}"
                ));
            };
            let mut guard = state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match request {
                PendingRequest::Save { config } => {
                    guard.save_status = match result {
                        Ok(CommandOutcome::ConfigSaved { revision }) => {
                            SaveStatus::Succeeded { config, revision }
                        }
                        Ok(CommandOutcome::Completed) => SaveStatus::Failed {
                            message: "unexpected save acknowledgement".to_owned(),
                        },
                        Err(CommandError::InvalidConfig(errors)) => SaveStatus::Rejected { errors },
                        Err(CommandError::SaveFailed(message)) => SaveStatus::Failed { message },
                        Err(CommandError::Rejected(message)) => SaveStatus::Failed { message },
                    };
                }
                PendingRequest::Simple => match result {
                    Ok(_) => guard.operation_error = None,
                    Err(err) => guard.operation_error = Some(format_command_error(err)),
                },
            }
            FrameOutcome::Continue
        }
        ServerFrame::DiagnosticsChunk {
            request_id,
            seq,
            final_chunk,
            text,
        } => {
            let Some(assembly) = diagnostics.as_mut() else {
                return FrameOutcome::Disconnect(
                    "diagnostics chunk without an active request".to_owned(),
                );
            };
            if assembly.request_id != request_id || assembly.next_seq != seq {
                return FrameOutcome::Disconnect("out-of-order diagnostics chunk".to_owned());
            }
            assembly.text.push_str(&text);
            assembly.next_seq = assembly.next_seq.wrapping_add(1);
            if final_chunk {
                let text = std::mem::take(&mut assembly.text);
                *diagnostics = None;
                state
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .diagnostics_text = text;
            }
            FrameOutcome::Continue
        }
        ServerFrame::Shutdown => {
            state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .closing = true;
            FrameOutcome::Shutdown
        }
        ServerFrame::Hello { .. } | ServerFrame::HelloRejected { .. } => {
            FrameOutcome::Disconnect("unexpected handshake frame after connect".to_owned())
        }
    }
}

fn format_command_error(error: CommandError) -> String {
    match error {
        CommandError::Rejected(message) => message,
        CommandError::InvalidConfig(errors) => errors
            .into_iter()
            .map(|error| format!("{}: {}", error.field, error.message))
            .collect::<Vec<_>>()
            .join("; "),
        CommandError::SaveFailed(message) => message,
    }
}

#[allow(dead_code)]
fn _keep_state_fields_used(_: &GuiState) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_language_handles_explicit_languages() {
        assert_eq!(resolve_language(Language::Ja), Language::Ja);
        assert_eq!(resolve_language(Language::En), Language::En);
    }
}

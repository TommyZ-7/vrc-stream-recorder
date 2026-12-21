// SPDX-License-Identifier: GPL-3.0-or-later

//! Thin mapping layer between the daemon event loop and the IPC server.

use std::collections::HashMap;

use crossbeam_channel::{Receiver, Sender, bounded};
use vrc_ipc::{
    ClientId, CommandError, CommandOutcome, FrameListener, ServerEvent, ServerHandle, StateFrame,
    serve,
};

const SERVER_EVENT_CAPACITY: usize = 128;

/// Tracks connected GUI process metadata and pending save requests.
pub(crate) struct IpcBridge {
    server: Option<ServerHandle>,
    events_rx: Receiver<ServerEvent>,
    events_tx: Sender<ServerEvent>,
    client_pids: HashMap<ClientId, u32>,
    pending_saves: HashMap<u64, PendingSave>,
    next_internal_save_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingSave {
    client: ClientId,
    request_id: u64,
}

impl IpcBridge {
    /// Start the IPC server on an already-bound listener, if present.
    ///
    /// A failure to install the server is logged and leaves the daemon
    /// headless but able to record; it never prevents daemon startup.
    pub fn new(listener: Option<FrameListener>, protocol_version: u32) -> Self {
        let (events_tx, events_rx) = bounded(SERVER_EVENT_CAPACITY);
        let server = listener.and_then(
            |listener| match serve(listener, protocol_version, events_tx.clone()) {
                Ok(server) => Some(server),
                Err(err) => {
                    log::warn!("daemon IPC server unavailable: {err}");
                    None
                }
            },
        );
        Self {
            server,
            events_rx,
            events_tx,
            client_pids: HashMap::new(),
            pending_saves: HashMap::new(),
            next_internal_save_id: 1,
        }
    }

    pub fn events(&self) -> &Receiver<ServerEvent> {
        &self.events_rx
    }

    pub fn on_connected(&mut self, client: ClientId, pid: u32) {
        self.client_pids.insert(client, pid);
    }

    pub fn on_disconnected(&mut self, client: ClientId) -> Option<u32> {
        let pid = self.client_pids.remove(&client);
        self.pending_saves
            .retain(|_, pending| pending.client != client);
        pid
    }

    #[allow(dead_code)]
    pub fn client_pid(&self, client: ClientId) -> Option<u32> {
        self.client_pids.get(&client).copied()
    }

    /// Register one GUI save and return a daemon-internal request ID.
    pub fn remember_save(&mut self, client: ClientId, request_id: u64) -> u64 {
        let internal_id = self.next_internal_save_id;
        self.next_internal_save_id = self.next_internal_save_id.wrapping_add(1);
        self.pending_saves.insert(
            internal_id,
            PendingSave {
                client,
                request_id,
            },
        );
        internal_id
    }

    /// Resolve and forget a completed internal save request.
    pub fn complete_save(&mut self, internal_id: u64) -> Option<(ClientId, u64)> {
        self.pending_saves
            .remove(&internal_id)
            .map(|pending| (pending.client, pending.request_id))
    }

    pub fn send_state(&self, client: ClientId, frame: StateFrame) {
        if let Some(server) = &self.server {
            server.send_state(client, frame);
        }
    }

    pub fn broadcast_state(&self, frame: StateFrame) {
        if let Some(server) = &self.server {
            server.broadcast_state(frame);
        }
    }

    pub fn respond(
        &self,
        client: ClientId,
        request_id: u64,
        result: Result<CommandOutcome, CommandError>,
    ) {
        if let Some(server) = &self.server {
            server.respond(client, request_id, result);
        }
    }

    pub fn send_diagnostics(&self, client: ClientId, request_id: u64, text: &str) {
        if let Some(server) = &self.server {
            server.send_diagnostics(client, request_id, text);
        }
    }

    pub fn broadcast_shutdown(&self) {
        if let Some(server) = &self.server {
            server.broadcast_shutdown();
        }
    }

    #[allow(dead_code)]
    pub fn disconnect(&self, client: ClientId) {
        if let Some(server) = &self.server {
            server.disconnect(client);
        }
    }

    /// Keep the receiver alive when no listener was supplied.
    #[allow(dead_code)]
    pub fn sender_keepalive(&self) -> Sender<ServerEvent> {
        self.events_tx.clone()
    }
}


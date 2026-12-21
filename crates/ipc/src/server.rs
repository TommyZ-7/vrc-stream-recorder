// SPDX-License-Identifier: GPL-3.0-or-later

//! Non-blocking connection server for the daemon side of the IPC protocol.
//!
//! Each accepted connection has its own reader and writer thread. The daemon
//! interacts only with bounded lock-protected outboxes and a bounded event
//! channel, so a silent, slow, or stalled GUI can never stall the controller,
//! tray, or another client.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Sender, TrySendError};

use crate::transport::{FRAME_READ_TIMEOUT, HANDSHAKE_TIMEOUT, diagnostics_chunks};
use crate::{
    ClientId, ClientRequest, CommandError, CommandOutcome, FrameConnection, FrameListener,
    IpcError, ServerEvent, ServerFrame, StateFrame, decode_value, encode_value,
};

/// Maximum simultaneous connections including connections still in handshake.
const MAX_CONNECTIONS: usize = 8;

/// Bounded number of queued frames per client. State frames coalesce and do
/// not accumulate.
const OUTBOX_CAPACITY: usize = 256;

struct ConnectionControl {
    stop: AtomicBool,
    closer: FrameConnection,
}

impl ConnectionControl {
    fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.closer.shutdown();
    }
}

#[allow(clippy::large_enum_variant)]
enum Outbound {
    State(StateFrame),
    Frame(ServerFrame),
}

struct OutboxInner {
    queue: VecDeque<Outbound>,
    closed: bool,
}

struct ClientOutbox {
    inner: Mutex<OutboxInner>,
    ready: Condvar,
    control: Arc<ConnectionControl>,
}

impl ClientOutbox {
    fn new(control: Arc<ConnectionControl>) -> Self {
        Self {
            inner: Mutex::new(OutboxInner {
                queue: VecDeque::new(),
                closed: false,
            }),
            ready: Condvar::new(),
            control,
        }
    }

    fn close(&self) {
        let mut inner = lock_unpoisoned(&self.inner);
        inner.closed = true;
        inner.queue.clear();
        self.ready.notify_all();
    }

    fn push_state(&self, frame: StateFrame) -> bool {
        let mut inner = lock_unpoisoned(&self.inner);
        if inner.closed {
            return true;
        }
        if let Some(Outbound::State(existing)) = inner
            .queue
            .iter_mut()
            .find(|item| matches!(item, Outbound::State(_)))
        {
            *existing = frame;
            return true;
        }
        if inner.queue.len() >= OUTBOX_CAPACITY {
            return false;
        }
        inner.queue.push_back(Outbound::State(frame));
        self.ready.notify_one();
        true
    }

    fn push_frame(&self, frame: ServerFrame) -> bool {
        let mut inner = lock_unpoisoned(&self.inner);
        if inner.closed {
            return true;
        }
        if inner.queue.len() >= OUTBOX_CAPACITY {
            return false;
        }
        inner.queue.push_back(Outbound::Frame(frame));
        self.ready.notify_one();
        true
    }

    fn pop(&self) -> Option<Outbound> {
        let mut inner = lock_unpoisoned(&self.inner);
        loop {
            if let Some(item) = inner.queue.pop_front() {
                return Some(item);
            }
            if inner.closed {
                return None;
            }
            inner = self
                .ready
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct ClientEntry {
    outbox: Arc<ClientOutbox>,
}

struct ServerShared {
    protocol_version: u32,
    clients: Mutex<HashMap<ClientId, ClientEntry>>,
    next_client: AtomicU64,
    active: AtomicUsize,
    events: Sender<ServerEvent>,
}

struct SlotGuard {
    shared: Arc<ServerShared>,
    armed: bool,
}

impl SlotGuard {
    fn new(shared: Arc<ServerShared>) -> Option<Self> {
        loop {
            let current = shared.active.load(Ordering::SeqCst);
            if current >= MAX_CONNECTIONS {
                return None;
            }
            if shared
                .active
                .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Some(Self {
                    shared,
                    armed: true,
                });
            }
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if self.armed {
            self.shared.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Server handle used by the daemon. All methods are short, non-blocking
/// operations against bounded in-memory queues.
pub struct ServerHandle {
    shared: Arc<ServerShared>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    pub fn send_state(&self, client: ClientId, frame: StateFrame) {
        let outbox = self.lookup(client);
        if let Some(outbox) = outbox {
            if !outbox.push_state(frame) {
                cleanup_client(&self.shared, client, true);
            }
        }
    }

    pub fn broadcast_state(&self, frame: StateFrame) {
        for (client, outbox) in self.snapshot_clients() {
            if !outbox.push_state(frame.clone()) {
                cleanup_client(&self.shared, client, true);
            }
        }
    }

    pub fn respond(
        &self,
        client: ClientId,
        request_id: u64,
        result: Result<CommandOutcome, CommandError>,
    ) {
        let outbox = self.lookup(client);
        if let Some(outbox) = outbox
            && !outbox.push_frame(ServerFrame::Response { request_id, result })
        {
            cleanup_client(&self.shared, client, true);
        }
    }

    pub fn send_diagnostics(&self, client: ClientId, request_id: u64, text: &str) {
        let Some(outbox) = self.lookup(client) else {
            return;
        };
        let chunks = diagnostics_chunks(text);
        let last = chunks.len().saturating_sub(1);
        for (seq, chunk) in chunks.into_iter().enumerate() {
            let final_chunk = seq == last;
            if !outbox.push_frame(ServerFrame::DiagnosticsChunk {
                request_id,
                seq: seq as u32,
                final_chunk,
                text: chunk,
            }) {
                cleanup_client(&self.shared, client, true);
                return;
            }
        }
    }

    pub fn broadcast_shutdown(&self) {
        for (client, outbox) in self.snapshot_clients() {
            if !outbox.push_frame(ServerFrame::Shutdown) {
                cleanup_client(&self.shared, client, true);
            }
        }
    }

    pub fn disconnect(&self, client: ClientId) {
        cleanup_client(&self.shared, client, true);
    }

    fn lookup(&self, client: ClientId) -> Option<Arc<ClientOutbox>> {
        lock_unpoisoned(&self.shared.clients)
            .get(&client)
            .map(|entry| Arc::clone(&entry.outbox))
    }

    fn snapshot_clients(&self) -> Vec<(ClientId, Arc<ClientOutbox>)> {
        lock_unpoisoned(&self.shared.clients)
            .iter()
            .map(|(client, entry)| (*client, Arc::clone(&entry.outbox)))
            .collect()
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let clients: Vec<ClientId> = lock_unpoisoned(&self.shared.clients)
            .keys()
            .copied()
            .collect();
        for client in clients {
            cleanup_client(&self.shared, client, false);
        }
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn cleanup_client(shared: &ServerShared, client: ClientId, emit_event: bool) {
    let entry = lock_unpoisoned(&shared.clients).remove(&client);
    let Some(entry) = entry else {
        return;
    };
    entry.outbox.close();
    entry.outbox.control.shutdown();
    shared.active.fetch_sub(1, Ordering::SeqCst);
    if emit_event {
        let _ = shared.events.try_send(ServerEvent::Disconnected(client));
    }
}

/// Start the non-blocking IPC server on an already bound listener.
pub fn serve(
    listener: FrameListener,
    protocol_version: u32,
    events: Sender<ServerEvent>,
) -> Result<ServerHandle, IpcError> {
    let stop = listener.stop_handle();
    let shared = Arc::new(ServerShared {
        protocol_version,
        clients: Mutex::new(HashMap::new()),
        next_client: AtomicU64::new(1),
        active: AtomicUsize::new(0),
        events,
    });

    let accept_shared = Arc::clone(&shared);
    let accept_stop = Arc::clone(&stop);
    let accept_thread = thread::Builder::new()
        .name("ipc-accept".to_owned())
        .spawn(move || {
            while !accept_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok(connection) => {
                        let Some(guard) = SlotGuard::new(Arc::clone(&accept_shared)) else {
                            connection.shutdown();
                            continue;
                        };
                        let shared = Arc::clone(&accept_shared);
                        let stop = Arc::clone(&accept_stop);
                        let spawned =
                            thread::Builder::new()
                                .name("ipc-client".to_owned())
                                .spawn(move || {
                                    let mut guard = guard;
                                    if setup_client(connection, shared, stop, &mut guard) {
                                        // The connected client now owns the active
                                        // slot and cleanup_client releases it.
                                        guard.disarm();
                                    }
                                });
                        if spawned.is_err() {
                            // Dropping `guard` releases the slot. The
                            // connection was moved into the closure only when
                            // spawn succeeded; Rust returns it through the
                            // failed builder? No: spawn consumes the closure.
                            // The closure is dropped, closing the connection.
                        }
                    }
                    Err(IpcError::Closed) => break,
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        })
        .map_err(IpcError::Io)?;

    Ok(ServerHandle {
        shared,
        stop,
        accept_thread: Some(accept_thread),
    })
}

fn setup_client(
    mut connection: FrameConnection,
    shared: Arc<ServerShared>,
    stop: Arc<AtomicBool>,
    slot: &mut SlotGuard,
) -> bool {
    let Ok(payload) = connection.recv(HANDSHAKE_TIMEOUT) else {
        return false;
    };
    let Ok(ClientRequest::Hello {
        protocol_version,
        kind: _,
        pid,
    }) = decode_value::<ClientRequest>(&payload)
    else {
        return false;
    };

    if protocol_version != shared.protocol_version {
        let reject = ServerFrame::HelloRejected {
            reason: format!(
                "unsupported protocol version {protocol_version}; expected {}",
                shared.protocol_version
            ),
        };
        if let Ok(bytes) = encode_value(&reject) {
            let _ = connection.send(&bytes);
        }
        return false;
    }

    let hello = ServerFrame::Hello {
        protocol_version: shared.protocol_version,
        daemon_pid: std::process::id(),
    };
    let Ok(bytes) = encode_value(&hello) else {
        return false;
    };
    if connection.send(&bytes).is_err() {
        return false;
    }

    let Ok(closer) = connection.try_clone() else {
        return false;
    };
    let control = Arc::new(ConnectionControl {
        stop: AtomicBool::new(false),
        closer,
    });
    let outbox = Arc::new(ClientOutbox::new(Arc::clone(&control)));
    let client = shared.next_client.fetch_add(1, Ordering::SeqCst);
    lock_unpoisoned(&shared.clients).insert(
        client,
        ClientEntry {
            outbox: Arc::clone(&outbox),
        },
    );
    // From this point `cleanup_client` owns the active-slot decrement.
    slot.disarm();

    if shared
        .events
        .try_send(ServerEvent::Connected { client, pid })
        .is_err()
    {
        cleanup_client(&shared, client, false);
        return true;
    }

    let Ok(writer_connection) = connection.try_clone() else {
        cleanup_client(&shared, client, true);
        return true;
    };
    let writer_outbox = Arc::clone(&outbox);
    let writer_shared = Arc::clone(&shared);
    let writer = thread::Builder::new()
        .name("ipc-writer".to_owned())
        .spawn(move || {
            writer_loop(writer_connection, writer_outbox, writer_shared, client);
        });
    if writer.is_err() {
        cleanup_client(&shared, client, true);
        return true;
    }

    let reader_shared = Arc::clone(&shared);
    let reader = thread::Builder::new()
        .name("ipc-reader".to_owned())
        .spawn(move || {
            reader_loop(&mut connection, reader_shared, client, stop);
        });
    if reader.is_err() {
        cleanup_client(&shared, client, true);
    }
    true
}

fn writer_loop(
    mut connection: FrameConnection,
    outbox: Arc<ClientOutbox>,
    shared: Arc<ServerShared>,
    client: ClientId,
) {
    while let Some(outbound) = outbox.pop() {
        let frame = match outbound {
            Outbound::State(state) => ServerFrame::State(Box::new(state)),
            Outbound::Frame(frame) => frame,
        };
        let Ok(payload) = encode_value(&frame) else {
            break;
        };
        if connection.send(&payload).is_err() {
            break;
        }
    }
    cleanup_client(&shared, client, true);
}

fn reader_loop(
    connection: &mut FrameConnection,
    shared: Arc<ServerShared>,
    client: ClientId,
    stop: Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(payload) = connection.recv(FRAME_READ_TIMEOUT) else {
            break;
        };
        let event = match decode_value::<ClientRequest>(&payload) {
            Ok(ClientRequest::Command {
                request_id,
                command,
            }) => ServerEvent::Command {
                client,
                request_id,
                command,
            },
            Ok(ClientRequest::GetDiagnostics { request_id }) => {
                ServerEvent::Diagnostics { client, request_id }
            }
            // A second Hello, malformed JSON, or an unexpected client request
            // closes only this connection.
            Ok(ClientRequest::Hello { .. }) | Err(_) => break,
        };
        match shared.events.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => break,
            Err(TrySendError::Disconnected(_)) => {
                stop.store(true, Ordering::SeqCst);
                break;
            }
        }
    }
    cleanup_client(&shared, client, true);
}

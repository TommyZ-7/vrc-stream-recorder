// SPDX-License-Identifier: GPL-3.0-or-later

//! OSC control surface for VRChat.
//!
//! The service receives parameter updates on the configured listen port,
//! applies an initial grace period and edge detection, and forwards changes to
//! the application as [`OscEvent`]s. The same service writes the recording
//! toggle back to VRChat's OSC input port.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use rosc::{OscMessage, OscPacket, OscType};
use vrc_core::config::OscConfig;

/// An actionable change received from VRChat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OscEvent {
    /// The recording parameter changed.
    Record(bool),
    /// The microphone parameter changed.
    Mic(bool),
    /// The VRChat audio parameter changed.
    VrchatAudio(bool),
    /// The VRChat audio capture source changed: `true` means system-wide.
    VrchatAudioSource(bool),
    /// Immediate Spout recording changed.
    ImmediateMode(bool),
}

/// Initial VRChat parameter state used by the edge tracker.
///
/// A normal startup uses VRChat's documented defaults and a two-second grace
/// period. Restarting the service while a recording is active uses the actual
/// application state and no grace, so the next stop or source toggle is never
/// swallowed by a fresh grace window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OscInitialState {
    /// Recording is currently active.
    pub record: bool,
    /// The microphone is enabled for the next recording.
    pub mic: bool,
    /// VRChat audio is enabled for the next recording.
    pub vrchat_audio: bool,
    /// VRChat audio is captured system-wide.
    pub vrchat_system_audio: bool,
    /// Immediate Spout recording is enabled.
    pub immediate_mode: bool,
}

impl OscInitialState {
    /// VRChat's documented startup values with app-only audio.
    #[must_use]
    pub const fn app_default() -> Self {
        Self {
            record: false,
            mic: true,
            vrchat_audio: true,
            vrchat_system_audio: false,
            immediate_mode: false,
        }
    }

    /// Values matching the current controller state.
    #[must_use]
    pub const fn current(
        record: bool,
        mic: bool,
        vrchat_audio: bool,
        vrchat_system_audio: bool,
        immediate_mode: bool,
    ) -> Self {
        Self {
            record,
            mic,
            vrchat_audio,
            vrchat_system_audio,
            immediate_mode,
        }
    }
}

/// OSC service failure.
#[derive(Debug, thiserror::Error)]
pub enum OscError {
    /// The listener port is already in use or cannot be bound.
    #[error("failed to bind the OSC listener on 127.0.0.1:{port}: {source}")]
    Bind {
        /// The configured listen port.
        port: u16,
        /// The underlying bind failure.
        #[source]
        source: std::io::Error,
    },
    /// A socket operation failed.
    #[error("OSC I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// A packet could not be encoded.
    #[error("OSC encode error: {0}")]
    Encode(#[from] rosc::OscError),
}

/// Prefix used by VRChat avatar parameters.
const PARAMETER_PREFIX: &str = "/avatar/parameters/";
/// Time to wait for a packet before checking the stop flag.
const READ_TIMEOUT: Duration = Duration::from_millis(50);
/// Backoff after an unexpected receive error so a persistent failure does not
/// spin the listener thread.
const ERROR_BACKOFF: Duration = Duration::from_millis(200);
/// Default initial grace period before parameter changes are acted on.
const DEFAULT_GRACE: Duration = Duration::from_secs(2);

/// The five VRChat parameters the controller consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackedParameter {
    Record,
    Mic,
    VrchatAudio,
    VrchatAudioSource,
    ImmediateMode,
}

impl TrackedParameter {
    /// Map a tracker key to the tracked parameter.
    fn from_key(name: &str) -> Option<Self> {
        match name {
            "record" => Some(Self::Record),
            "mic" => Some(Self::Mic),
            "vrchat_audio" => Some(Self::VrchatAudio),
            "vrchat_audio_source" => Some(Self::VrchatAudioSource),
            "immediate_mode" => Some(Self::ImmediateMode),
            _ => None,
        }
    }

    /// Map an OSC address using the configured parameter names.
    fn from_address(config: &OscConfig, address: &str) -> Option<Self> {
        let name = address.strip_prefix(PARAMETER_PREFIX)?;
        if name == config.record_param {
            Some(Self::Record)
        } else if name == config.mic_param {
            Some(Self::Mic)
        } else if name == config.vrchat_audio_param {
            Some(Self::VrchatAudio)
        } else if name == config.vrchat_audio_source_param {
            Some(Self::VrchatAudioSource)
        } else if name == config.immediate_mode_param {
            Some(Self::ImmediateMode)
        } else {
            None
        }
    }

    /// Tracker key for this parameter.
    fn key(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::Mic => "mic",
            Self::VrchatAudio => "vrchat_audio",
            Self::VrchatAudioSource => "vrchat_audio_source",
            Self::ImmediateMode => "immediate_mode",
        }
    }

    /// Index in [`EdgeTracker::last`].
    fn index(self) -> usize {
        match self {
            Self::Record => 0,
            Self::Mic => 1,
            Self::VrchatAudio => 2,
            Self::VrchatAudioSource => 3,
            Self::ImmediateMode => 4,
        }
    }

    /// Build the application event for a changed value.
    fn event(self, value: bool) -> OscEvent {
        match self {
            Self::Record => OscEvent::Record(value),
            Self::Mic => OscEvent::Mic(value),
            Self::VrchatAudio => OscEvent::VrchatAudio(value),
            Self::VrchatAudioSource => OscEvent::VrchatAudioSource(value),
            Self::ImmediateMode => OscEvent::ImmediateMode(value),
        }
    }
}

/// Edge detector with an initial grace period.
///
/// VRChat sends its current avatar parameters after the application starts.
/// Those initial values must update the tracked state without pretending the
/// user just toggled something. After the grace period, only changes produce a
/// value.
#[derive(Debug)]
pub struct EdgeTracker {
    grace: Duration,
    started_at: Option<Instant>,
    last: [bool; 5],
}

impl EdgeTracker {
    /// Create a tracker with defaults record/immediate mode=false, mic/VRChat
    /// audio=true, and app-only VRChat audio.
    pub fn new(grace: Duration) -> EdgeTracker {
        Self::with_state(grace, OscInitialState::app_default())
    }

    /// Create a tracker whose initial VRChat audio source matches the running
    /// configuration. `vrchat_system_audio` is `true` for system-wide audio.
    pub fn with_initial(grace: Duration, vrchat_system_audio: bool) -> EdgeTracker {
        let mut state = OscInitialState::app_default();
        state.vrchat_system_audio = vrchat_system_audio;
        Self::with_state(grace, state)
    }

    /// Create a tracker from the actual application state.
    pub fn with_state(grace: Duration, state: OscInitialState) -> EdgeTracker {
        let mut last = [false; 5];
        last[TrackedParameter::Record.index()] = state.record;
        last[TrackedParameter::Mic.index()] = state.mic;
        last[TrackedParameter::VrchatAudio.index()] = state.vrchat_audio;
        last[TrackedParameter::VrchatAudioSource.index()] = state.vrchat_system_audio;
        last[TrackedParameter::ImmediateMode.index()] = state.immediate_mode;
        EdgeTracker {
            grace,
            started_at: None,
            last,
        }
    }

    /// Observe `name` with `value`, returning the value only when it changed
    /// after the initial grace window.
    ///
    /// Unknown names return `None`. The grace window starts with the first
    /// observation.
    pub fn observe(&mut self, name: &str, value: bool, now: Instant) -> Option<bool> {
        let parameter = TrackedParameter::from_key(name)?;
        let started_at = *self.started_at.get_or_insert(now);
        let index = parameter.index();
        let previous = std::mem::replace(&mut self.last[index], value);

        if now.saturating_duration_since(started_at) < self.grace {
            return None;
        }

        (previous != value).then_some(value)
    }
}

/// A running OSC listener plus the socket used for write-back.
#[derive(Debug)]
pub struct OscService {
    config: OscConfig,
    sender: Mutex<UdpSocket>,
    target: SocketAddr,
    stop: Arc<AtomicBool>,
    listener: Mutex<Option<JoinHandle<()>>>,
    local_addr: SocketAddr,
}

impl OscService {
    /// Bind the listener and sender, then start the listener thread.
    ///
    /// This is the compatibility path with VRChat's documented defaults and
    /// immediate mode off. Production uses [`OscService::start_with_state`] so
    /// the tracker starts from the loaded configuration.
    ///
    /// A bind failure, including a port conflict, is returned as
    /// [`OscError::Bind`]. The listener socket is bound before the thread is
    /// spawned, so a successful return means the port is owned.
    pub fn start(config: OscConfig, tx: Sender<OscEvent>) -> Result<OscService, OscError> {
        Self::start_with_state(config, tx, OscInitialState::app_default())
    }

    /// Start and initialize the VRChat audio source edge tracker from the
    /// current configuration (`true` = system-wide).
    ///
    /// Immediate mode starts off for this compatibility wrapper.
    pub fn start_with_source(
        config: OscConfig,
        tx: Sender<OscEvent>,
        vrchat_system_audio: bool,
    ) -> Result<OscService, OscError> {
        let mut state = OscInitialState::app_default();
        state.vrchat_system_audio = vrchat_system_audio;
        Self::start_with_state(config, tx, state)
    }

    /// Start with the normal two-second grace and the supplied initial state.
    pub fn start_with_state(
        config: OscConfig,
        tx: Sender<OscEvent>,
        state: OscInitialState,
    ) -> Result<OscService, OscError> {
        Self::start_with_grace_and_state(config, tx, DEFAULT_GRACE, state)
    }

    /// Restart the service from the actual application state without a grace
    /// window.
    ///
    /// The listener is rebuilt while a recording may already be running, so
    /// the tracker starts with that recording's values. Any subsequent stop or
    /// source toggle is therefore an immediate edge instead of being ignored
    /// for two seconds.
    pub fn start_for_restart(
        config: OscConfig,
        tx: Sender<OscEvent>,
        state: OscInitialState,
    ) -> Result<OscService, OscError> {
        Self::start_with_grace_and_state(config, tx, Duration::ZERO, state)
    }

    /// Start with a custom grace period and initial VRChat audio source.
    /// Production always uses two seconds; tests use this to avoid sleeping.
    #[cfg(test)]
    fn start_with_grace_and_source(
        config: OscConfig,
        tx: Sender<OscEvent>,
        grace: Duration,
        vrchat_system_audio: bool,
    ) -> Result<OscService, OscError> {
        let mut state = OscInitialState::app_default();
        state.vrchat_system_audio = vrchat_system_audio;
        Self::start_with_grace_and_state(config, tx, grace, state)
    }

    /// Start with an explicit grace period and full tracked state.
    fn start_with_grace_and_state(
        config: OscConfig,
        tx: Sender<OscEvent>,
        grace: Duration,
        state: OscInitialState,
    ) -> Result<OscService, OscError> {
        let listen_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, config.listen_port));
        let listener_socket = UdpSocket::bind(listen_addr).map_err(|source| OscError::Bind {
            port: config.listen_port,
            source,
        })?;
        listener_socket.set_read_timeout(Some(READ_TIMEOUT))?;
        let local_addr = listener_socket.local_addr()?;

        let sender_socket = UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let target = SocketAddr::from((Ipv4Addr::LOCALHOST, config.vrchat_input_port));

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_config = config.clone();
        let listener = thread::Builder::new()
            .name("vrc-osc-listener".into())
            .spawn(move || {
                listen_loop(
                    listener_socket,
                    thread_config,
                    tx,
                    thread_stop,
                    grace,
                    state,
                )
            })?;

        Ok(OscService {
            config,
            sender: Mutex::new(sender_socket),
            target,
            stop,
            listener: Mutex::new(Some(listener)),
            local_addr,
        })
    }

    /// Address and port the listener actually bound.
    ///
    /// This is useful when the configured listen port is zero (ephemeral).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Write the configured recording parameter back to VRChat.
    pub fn set_record(&self, on: bool) {
        if !self.config.enabled {
            return;
        }

        let packet = OscPacket::Message(OscMessage {
            addr: format!("{PARAMETER_PREFIX}{}", self.config.record_param),
            args: vec![OscType::Bool(on)],
        });
        let _ = self.send_packet(&packet);
    }

    /// Encode and send one packet on the shared sender socket.
    fn send_packet(&self, packet: &OscPacket) -> Result<(), OscError> {
        let bytes = rosc::encoder::encode(packet)?;
        let socket = self
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        socket.send_to(&bytes, self.target)?;
        Ok(())
    }

    /// Stop and join the listener thread. Safe to call more than once.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = listener {
            let _ = handle.join();
        }
    }
}

impl Drop for OscService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Listener thread body.
fn listen_loop(
    socket: UdpSocket,
    config: OscConfig,
    tx: Sender<OscEvent>,
    stop: Arc<AtomicBool>,
    grace: Duration,
    state: OscInitialState,
) {
    let mut tracker = EdgeTracker::with_state(grace, state);
    let mut buffer = vec![0_u8; 65_535];

    while !stop.load(Ordering::SeqCst) {
        match socket.recv_from(&mut buffer) {
            Ok((len, _source)) => {
                if let Ok((_rest, packet)) = rosc::decoder::decode_udp(&buffer[..len]) {
                    handle_packet(&packet, &config, &mut tracker, &tx);
                }
            }
            Err(err) => match listener_error_action(err.kind(), stop.load(Ordering::SeqCst)) {
                ListenerErrorAction::Ignore => {}
                ListenerErrorAction::Retry => {
                    log::warn!("OSC listener receive error: {err}; retrying");
                    thread::sleep(ERROR_BACKOFF);
                }
                ListenerErrorAction::Stop => break,
            },
        }
    }
}

/// What the listener thread should do after a `recv_from` error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListenerErrorAction {
    /// Expected timeout while checking the stop flag.
    Ignore,
    /// Transient failure: log, back off, and keep the service alive.
    Retry,
    /// Shutdown was requested while handling the error.
    Stop,
}

/// Classify a receive error without touching the socket or sleeping.
fn listener_error_action(kind: std::io::ErrorKind, stopping: bool) -> ListenerErrorAction {
    if stopping {
        ListenerErrorAction::Stop
    } else if matches!(
        kind,
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
    ) {
        ListenerErrorAction::Ignore
    } else {
        ListenerErrorAction::Retry
    }
}

/// Process a message or every message in a bundle.
fn handle_packet(
    packet: &OscPacket,
    config: &OscConfig,
    tracker: &mut EdgeTracker,
    tx: &Sender<OscEvent>,
) {
    match packet {
        OscPacket::Message(message) => {
            let Some(parameter) = TrackedParameter::from_address(config, &message.addr) else {
                return;
            };
            let Some(value) = message_value(&message.args) else {
                return;
            };
            let Some(changed) = tracker.observe(parameter.key(), value, Instant::now()) else {
                return;
            };
            let _ = tx.send(parameter.event(changed));
        }
        OscPacket::Bundle(bundle) => {
            for packet in &bundle.content {
                handle_packet(packet, config, tracker, tx);
            }
        }
    }
}

/// Read a boolean from the first OSC argument, accepting int 0/1.
fn message_value(args: &[OscType]) -> Option<bool> {
    match args.first() {
        Some(OscType::Bool(value)) => Some(*value),
        Some(OscType::Int(0)) => Some(false),
        Some(OscType::Int(1)) => Some(true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;
    use std::thread;
    use std::time::{Duration, Instant};

    use crossbeam_channel::unbounded;
    use rosc::{OscBundle, OscMessage, OscPacket, OscTime, OscType};
    use vrc_core::config::OscConfig;

    use super::*;

    fn test_config() -> OscConfig {
        OscConfig {
            enabled: true,
            listen_port: 0,
            ..OscConfig::default()
        }
    }

    fn receive_event(
        rx: &crossbeam_channel::Receiver<OscEvent>,
        timeout: Duration,
    ) -> Option<OscEvent> {
        rx.recv_timeout(timeout).ok()
    }

    fn send_packet(port: u16, packet: &OscPacket) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let bytes = rosc::encoder::encode(packet).unwrap();
        socket.send_to(&bytes, ("127.0.0.1", port)).unwrap();
    }

    fn send_raw(port: u16, bytes: &[u8]) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.send_to(bytes, ("127.0.0.1", port)).unwrap();
    }

    fn parameter_message(name: &str, value: OscType) -> OscPacket {
        OscPacket::Message(OscMessage {
            addr: format!("/avatar/parameters/{name}"),
            args: vec![value],
        })
    }

    fn receive_packet(socket: &UdpSocket) -> OscPacket {
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut buffer = [0_u8; 2048];
        let (len, _) = socket.recv_from(&mut buffer).unwrap();
        let (_, packet) = rosc::decoder::decode_udp(&buffer[..len]).unwrap();
        packet
    }

    fn message_addr_and_args(packet: OscPacket) -> (String, Vec<OscType>) {
        match packet {
            OscPacket::Message(message) => (message.addr, message.args),
            other => panic!("expected a message, got {other:?}"),
        }
    }

    #[test]
    fn initial_true_during_grace_does_not_trigger() {
        let mut tracker = EdgeTracker::new(Duration::from_secs(2));
        let start = Instant::now();
        assert_eq!(tracker.observe("record", true, start), None);
        assert_eq!(
            tracker.observe("record", true, start + Duration::from_millis(500)),
            None
        );
    }

    #[test]
    fn edge_after_grace_triggers_once() {
        let mut tracker = EdgeTracker::new(Duration::from_secs(2));
        let start = Instant::now();
        tracker.observe("record", false, start);
        assert_eq!(
            tracker.observe("record", true, start + Duration::from_secs(3)),
            Some(true)
        );
        assert_eq!(
            tracker.observe("record", true, start + Duration::from_secs(4)),
            None
        );
        assert_eq!(
            tracker.observe("record", false, start + Duration::from_secs(5)),
            Some(false)
        );
    }

    #[test]
    fn tracker_defaults_and_unknown_names() {
        let mut tracker = EdgeTracker::new(Duration::ZERO);
        let now = Instant::now();

        // VRChat starts with mic and VRChat audio enabled and recording off.
        assert_eq!(tracker.observe("mic", true, now), None);
        assert_eq!(tracker.observe("vrchat_audio", true, now), None);
        assert_eq!(tracker.observe("record", false, now), None);
        assert_eq!(tracker.observe("vrchat_audio_source", false, now), None);
        assert_eq!(tracker.observe("immediate_mode", false, now), None);
        assert_eq!(tracker.observe("unknown", true, now), None);
        assert_eq!(tracker.observe("record", true, now), Some(true));
        assert_eq!(tracker.observe("immediate_mode", true, now), Some(true));
    }

    #[test]
    fn tracked_parameter_indices_and_keys_cover_all_five_parameters() {
        let expected = [
            (TrackedParameter::Record, "record", 0),
            (TrackedParameter::Mic, "mic", 1),
            (TrackedParameter::VrchatAudio, "vrchat_audio", 2),
            (
                TrackedParameter::VrchatAudioSource,
                "vrchat_audio_source",
                3,
            ),
            (TrackedParameter::ImmediateMode, "immediate_mode", 4),
        ];
        for (parameter, key, index) in expected {
            assert_eq!(parameter.key(), key);
            assert_eq!(parameter.index(), index);
            assert_eq!(TrackedParameter::from_key(key), Some(parameter));
        }
        assert_eq!(
            EdgeTracker::new(Duration::ZERO).last.len(),
            5,
            "all five tracked parameters need a slot"
        );
    }

    #[test]
    fn immediate_mode_address_uses_the_configured_parameter() {
        let mut config = test_config();
        config.immediate_mode_param = "CustomImmediate".into();

        assert_eq!(
            TrackedParameter::from_address(&config, "/avatar/parameters/CustomImmediate"),
            Some(TrackedParameter::ImmediateMode)
        );
        assert_eq!(
            TrackedParameter::from_address(
                &config,
                "/avatar/parameters/VRCStreamCam_ImmediateMode"
            ),
            None,
            "the default name must not match a customized parameter"
        );
    }

    #[test]
    fn immediate_mode_tracker_defaults_off_and_emits_one_edge() {
        let mut tracker = EdgeTracker::new(Duration::from_secs(2));
        let start = Instant::now();

        assert_eq!(tracker.observe("immediate_mode", false, start), None);
        assert_eq!(
            tracker.observe("immediate_mode", true, start + Duration::from_secs(3)),
            Some(true)
        );
        assert_eq!(
            tracker.observe("immediate_mode", true, start + Duration::from_secs(4)),
            None,
            "a repeated value must not produce another event"
        );
        assert_eq!(
            tracker.observe("immediate_mode", false, start + Duration::from_secs(5)),
            Some(false)
        );
    }

    #[test]
    fn initial_immediate_mode_true_is_not_an_edge() {
        let state = OscInitialState::current(false, true, true, false, true);
        let mut tracker = EdgeTracker::with_state(Duration::ZERO, state);
        let now = Instant::now();

        assert_eq!(tracker.observe("immediate_mode", true, now), None);
        assert_eq!(tracker.observe("immediate_mode", false, now), Some(false));
    }

    #[test]
    fn start_with_state_keeps_an_initial_immediate_mode_value_from_triggering() {
        let (tx, rx) = unbounded();
        let config = test_config();
        let state = OscInitialState::current(false, true, true, false, true);
        let service = OscService::start_with_state(config, tx, state).unwrap();
        let port = service.local_addr().port();

        // The first packet starts the grace window and updates the tracked
        // value without producing an event.
        send_packet(
            port,
            &parameter_message("VRCStreamCam_ImmediateMode", OscType::Bool(true)),
        );
        thread::sleep(DEFAULT_GRACE + Duration::from_millis(150));
        send_packet(
            port,
            &parameter_message("VRCStreamCam_ImmediateMode", OscType::Bool(true)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_millis(150)),
            None,
            "the initial immediate mode must not look like a false to true edge"
        );

        send_packet(
            port,
            &parameter_message("VRCStreamCam_ImmediateMode", OscType::Bool(false)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::ImmediateMode(false))
        );

        service.shutdown();
    }

    #[test]
    fn audio_source_tracker_starts_from_the_configured_mode() {
        let now = Instant::now();

        let mut app_only = EdgeTracker::with_initial(Duration::ZERO, false);
        assert_eq!(app_only.observe("vrchat_audio_source", false, now), None);
        assert_eq!(
            app_only.observe("vrchat_audio_source", true, now),
            Some(true)
        );
        assert_eq!(
            app_only.observe("vrchat_audio_source", false, now),
            Some(false)
        );

        let mut system = EdgeTracker::with_initial(Duration::ZERO, true);
        assert_eq!(system.observe("vrchat_audio_source", true, now), None);
        assert_eq!(
            system.observe("vrchat_audio_source", false, now),
            Some(false)
        );
        assert_eq!(system.observe("vrchat_audio_source", true, now), Some(true));
    }

    #[test]
    fn restart_tracker_uses_the_actual_state_without_grace() {
        let now = Instant::now();
        let state = OscInitialState::current(true, false, true, true, false);
        let mut tracker = EdgeTracker::with_state(Duration::ZERO, state);

        // VRChat's current values match the running recording: not edges.
        assert_eq!(tracker.observe("record", true, now), None);
        assert_eq!(tracker.observe("mic", false, now), None);
        assert_eq!(tracker.observe("vrchat_audio", true, now), None);
        assert_eq!(tracker.observe("vrchat_audio_source", true, now), None);

        // A stop and a source toggle immediately after the restart must not be
        // swallowed by a fresh grace window.
        assert_eq!(tracker.observe("record", false, now), Some(false));
        assert_eq!(
            tracker.observe("vrchat_audio_source", false, now),
            Some(false)
        );
        assert_eq!(tracker.observe("mic", true, now), Some(true));
    }

    #[test]
    fn restart_service_reports_a_stop_without_waiting_for_grace() {
        let (tx, rx) = unbounded();
        let config = test_config();
        let service = OscService::start_for_restart(
            config,
            tx,
            OscInitialState::current(true, true, true, false, false),
        )
        .unwrap();
        let port = service.local_addr().port();

        send_packet(
            port,
            &parameter_message("VRCStreamCam_Record", OscType::Bool(false)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::Record(false)),
            "a stop during a restart must not be treated as an initial value"
        );

        service.shutdown();
    }

    #[test]
    fn audio_source_change_during_grace_is_not_an_edge() {
        let mut tracker = EdgeTracker::with_initial(Duration::from_secs(2), true);
        let start = Instant::now();

        assert_eq!(
            tracker.observe("vrchat_audio_source", false, start),
            None,
            "the initial value must only update the tracked state"
        );
        assert_eq!(
            tracker.observe("vrchat_audio_source", false, start + Duration::from_secs(3)),
            None
        );
        assert_eq!(
            tracker.observe("vrchat_audio_source", true, start + Duration::from_secs(4)),
            Some(true)
        );
    }

    #[test]
    fn changes_during_grace_update_the_last_value() {
        let mut tracker = EdgeTracker::new(Duration::from_secs(2));
        let start = Instant::now();
        assert_eq!(tracker.observe("record", true, start), None);
        assert_eq!(
            tracker.observe("record", false, start + Duration::from_secs(1)),
            None
        );
        // The value did not change since the in-grace update.
        assert_eq!(
            tracker.observe("record", false, start + Duration::from_secs(3)),
            None
        );
        assert_eq!(
            tracker.observe("record", true, start + Duration::from_secs(4)),
            Some(true)
        );
    }

    #[test]
    fn udp_round_trip_maps_parameters_and_suppresses_repeats() {
        let (tx, rx) = unbounded();
        let config = test_config();
        let service =
            OscService::start_with_grace_and_source(config, tx, Duration::ZERO, false).unwrap();
        let port = service.local_addr().port();

        send_packet(
            port,
            &parameter_message("VRCStreamCam_Record", OscType::Bool(true)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::Record(true))
        );

        send_packet(
            port,
            &parameter_message("VRCStreamCam_Record", OscType::Bool(true)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_millis(150)),
            None,
            "a repeated value must not produce another event"
        );

        send_packet(
            port,
            &parameter_message("VRCStreamCam_Mic", OscType::Bool(false)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::Mic(false))
        );

        send_packet(
            port,
            &parameter_message("VRCStreamCam_VRChatAudio", OscType::Bool(false)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::VrchatAudio(false))
        );

        send_packet(
            port,
            &parameter_message("VRCStreamCam_SystemAudio", OscType::Bool(true)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::VrchatAudioSource(true))
        );

        // Integer 0/1 is accepted for compatibility with VRChat avatars that
        // drive parameter toggles as ints.
        send_packet(
            port,
            &parameter_message("VRCStreamCam_Record", OscType::Int(0)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::Record(false))
        );

        service.shutdown();
        service.shutdown();
    }

    #[test]
    fn service_uses_the_configured_audio_source_parameter_and_initial_mode() {
        let (tx, rx) = unbounded();
        let mut config = test_config();
        config.vrchat_audio_source_param = "CustomAudioSource".into();
        let service =
            OscService::start_with_grace_and_source(config, tx, Duration::ZERO, true).unwrap();
        let port = service.local_addr().port();

        // The service starts in system mode, so the matching initial value is
        // not an edge.
        send_packet(
            port,
            &parameter_message("CustomAudioSource", OscType::Bool(true)),
        );
        assert_eq!(receive_event(&rx, Duration::from_millis(150)), None);

        send_packet(
            port,
            &parameter_message("CustomAudioSource", OscType::Bool(false)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::VrchatAudioSource(false))
        );

        service.shutdown();
    }

    #[test]
    fn bundles_are_processed_and_bad_packets_are_ignored() {
        let (tx, rx) = unbounded();
        let config = test_config();
        let service =
            OscService::start_with_grace_and_source(config, tx, Duration::ZERO, false).unwrap();
        let port = service.local_addr().port();

        send_raw(port, b"this is not an OSC packet");
        send_packet(
            port,
            &OscPacket::Message(OscMessage {
                addr: "/some/unknown/address".into(),
                args: vec![OscType::Bool(true)],
            }),
        );
        send_packet(
            port,
            &parameter_message("VRCStreamCam_Record", OscType::Float(1.0)),
        );

        let bundle = OscPacket::Bundle(OscBundle {
            timetag: OscTime::from((0, 0)),
            content: vec![
                parameter_message("VRCStreamCam_Record", OscType::Bool(true)),
                parameter_message("VRCStreamCam_Mic", OscType::Bool(false)),
            ],
        });
        send_packet(port, &bundle);

        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::Record(true))
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::Mic(false))
        );

        // The listener is still alive after malformed input.
        send_packet(
            port,
            &parameter_message("VRCStreamCam_Record", OscType::Bool(false)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::Record(false))
        );

        service.shutdown();
    }

    #[test]
    fn service_applies_initial_grace() {
        let (tx, rx) = unbounded();
        let config = test_config();
        let grace = Duration::from_millis(200);
        let service = OscService::start_with_grace_and_source(config, tx, grace, false).unwrap();
        let port = service.local_addr().port();

        send_packet(
            port,
            &parameter_message("VRCStreamCam_Record", OscType::Bool(true)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_millis(50)),
            None,
            "initial true during the grace window must not trigger"
        );

        thread::sleep(grace + Duration::from_millis(50));
        send_packet(
            port,
            &parameter_message("VRCStreamCam_Record", OscType::Bool(false)),
        );
        assert_eq!(
            receive_event(&rx, Duration::from_secs(1)),
            Some(OscEvent::Record(false))
        );

        service.shutdown();
    }

    #[test]
    fn write_back_sends_record_parameter() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (tx, _rx) = unbounded();
        let mut config = test_config();
        config.vrchat_input_port = receiver.local_addr().unwrap().port();
        let service =
            OscService::start_with_grace_and_source(config, tx, Duration::ZERO, false).unwrap();

        service.set_record(true);
        let (addr, args) = message_addr_and_args(receive_packet(&receiver));
        assert_eq!(addr, "/avatar/parameters/VRCStreamCam_Record");
        assert_eq!(args, vec![OscType::Bool(true)]);

        service.set_record(false);
        let (addr, args) = message_addr_and_args(receive_packet(&receiver));
        assert_eq!(addr, "/avatar/parameters/VRCStreamCam_Record");
        assert_eq!(args, vec![OscType::Bool(false)]);

        service.shutdown();
    }

    #[test]
    fn disabled_service_does_not_send() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        let (tx, _rx) = unbounded();
        let mut config = test_config();
        config.enabled = false;
        config.vrchat_input_port = receiver.local_addr().unwrap().port();
        let service =
            OscService::start_with_grace_and_source(config, tx, Duration::ZERO, false).unwrap();

        service.set_record(true);
        let mut buffer = [0_u8; 512];
        assert!(receiver.recv_from(&mut buffer).is_err());

        service.shutdown();
    }

    #[test]
    fn public_types_satisfy_the_api_contract() {
        fn assert_send_sync<T: Send + Sync>() {}
        fn assert_event<T: std::fmt::Debug + Clone + Copy + PartialEq + Eq>() {}

        assert_send_sync::<OscService>();
        assert_event::<OscEvent>();
    }

    #[test]
    fn listener_errors_back_off_instead_of_killing_the_service() {
        use std::io::ErrorKind;

        assert_eq!(
            listener_error_action(ErrorKind::WouldBlock, false),
            ListenerErrorAction::Ignore
        );
        assert_eq!(
            listener_error_action(ErrorKind::TimedOut, false),
            ListenerErrorAction::Ignore
        );
        assert_eq!(
            listener_error_action(ErrorKind::Interrupted, false),
            ListenerErrorAction::Ignore
        );
        assert_eq!(
            listener_error_action(ErrorKind::Other, false),
            ListenerErrorAction::Retry,
            "an unexpected error such as ENOBUFS must not stop the listener"
        );
        assert_eq!(
            listener_error_action(ErrorKind::Other, true),
            ListenerErrorAction::Stop
        );
        assert_eq!(
            listener_error_action(ErrorKind::WouldBlock, true),
            ListenerErrorAction::Stop
        );
    }

    #[test]
    fn port_conflict_returns_bind_error() {
        let blocker = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = blocker.local_addr().unwrap().port();
        let (tx, _rx) = unbounded();
        let mut config = test_config();
        config.listen_port = port;

        match OscService::start(config, tx) {
            Err(OscError::Bind { .. }) => {}
            Err(other) => panic!("expected a bind error, got {other:?}"),
            Ok(service) => {
                service.shutdown();
                panic!("expected a bind error, but the service started");
            }
        }
    }
}

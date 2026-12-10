// SPDX-License-Identifier: GPL-3.0-or-later

//! Immediate-mode Spout signal watcher.
//!
//! The watcher polls the platform presence probe independently of the
//! controller worker and the settings window. It publishes only stable presence
//! transitions, so a short flicker neither starts nor stops a recording.
//!
//! Probe errors are unknown, not absence: they keep the last stable presence,
//! discard any uncommitted transition, and never publish a stop edge. Repeated
//! errors are logged at most once per [`ERROR_LOG_INTERVAL`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use vrc_core::error::StartError;
use vrc_platform::VideoInput;

use crate::commands::Command;

/// How often the watcher samples the platform presence probe.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// How long a presence value must persist before it is published.
const STABILITY_THRESHOLD: Duration = Duration::from_secs(1);

/// Granularity of the stoppable wait between samples.
const SLEEP_SLICE: Duration = Duration::from_millis(50);

/// Maximum time shutdown waits for the watcher thread to observe `stop`.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// Minimum spacing between repeated probe-error log lines.
const ERROR_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Timing knobs for the watcher loop.
///
/// Production uses [`WatcherTiming::default`]. Tests supply shorter intervals
/// so they can exercise the thread without a one-second sleep.
#[derive(Debug, Clone, Copy)]
struct WatcherTiming {
    poll: Duration,
    stability: Duration,
    sleep_slice: Duration,
}

impl Default for WatcherTiming {
    fn default() -> Self {
        Self {
            poll: POLL_INTERVAL,
            stability: STABILITY_THRESHOLD,
            sleep_slice: SLEEP_SLICE,
        }
    }
}

/// Publishes a presence value once it has been stable for long enough.
///
/// The filter starts from the controller's initial "absent" state, so an
/// absent signal at startup is not published as an edge. A value that differs
/// from the last published value must be observed continuously for `threshold`
/// before `observe` returns `Some(value)`.
#[derive(Debug)]
struct StabilityFilter {
    threshold: Duration,
    pending: Option<(bool, Instant)>,
    stable: bool,
}

impl StabilityFilter {
    fn new(threshold: Duration) -> StabilityFilter {
        StabilityFilter {
            threshold,
            pending: None,
            stable: false,
        }
    }

    /// Feed one sample and return a stable presence edge, if any.
    fn observe(&mut self, now: Instant, present: bool) -> Option<bool> {
        if present == self.stable {
            self.pending = None;
            return None;
        }

        match self.pending {
            Some((candidate, since)) if candidate == present => {
                if now.saturating_duration_since(since) >= self.threshold {
                    self.stable = present;
                    self.pending = None;
                    Some(present)
                } else {
                    None
                }
            }
            _ => {
                self.pending = Some((present, now));
                None
            }
        }
    }

    /// Discard an uncommitted transition without changing the last stable value.
    ///
    /// A probe error is unknown, not absence. A transition that was being timed
    /// must start over after recovery, because the unknown interval is not
    /// evidence that the candidate value persisted.
    fn observe_unknown(&mut self) {
        self.pending = None;
    }
}

/// Rate limiter for probe-error logs.
///
/// The first error in a streak is logged immediately, then at most once per
/// interval. A successful sample resets the limiter so a later new failure is
/// logged promptly.
#[derive(Debug)]
struct ProbeErrorLog {
    interval: Duration,
    last_logged: Option<Instant>,
}

impl ProbeErrorLog {
    fn new(interval: Duration) -> ProbeErrorLog {
        ProbeErrorLog {
            interval,
            last_logged: None,
        }
    }

    fn should_log(&mut self, now: Instant) -> bool {
        if self
            .last_logged
            .is_none_or(|last| now.saturating_duration_since(last) >= self.interval)
        {
            self.last_logged = Some(now);
            true
        } else {
            false
        }
    }

    fn recovered(&mut self) {
        self.last_logged = None;
    }
}

/// Sample the platform probe and feed presence transitions into the filter.
#[derive(Debug)]
struct SignalSampler {
    filter: StabilityFilter,
    errors: ProbeErrorLog,
}

impl SignalSampler {
    fn new(stability: Duration, error_log_interval: Duration) -> SignalSampler {
        SignalSampler {
            filter: StabilityFilter::new(stability),
            errors: ProbeErrorLog::new(error_log_interval),
        }
    }

    /// Feed one probe result and return a stable presence edge, if any.
    fn observe(&mut self, now: Instant, result: Result<bool, StartError>) -> Option<bool> {
        match result {
            Ok(present) => {
                self.errors.recovered();
                self.filter.observe(now, present)
            }
            Err(err) => {
                self.filter.observe_unknown();
                if self.errors.should_log(now) {
                    log::warn!(
                        "immediate signal probe failed; keeping the last known presence: {err}"
                    );
                }
                None
            }
        }
    }
}

/// A running immediate-signal watcher.
///
/// Dropping the handle sets the stop flag and joins the thread with a bound, so
/// a stuck platform probe cannot hang application shutdown.
pub struct SignalWatcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SignalWatcher {
    /// Ask the watcher to stop and join it for at most [`SHUTDOWN_TIMEOUT`].
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);

        let Some(thread) = self.thread.take() else {
            return;
        };

        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        while !thread.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }

        if thread.is_finished() {
            if thread.join().is_err() {
                log::warn!("immediate signal watcher panicked during shutdown");
            }
        } else {
            log::warn!(
                "immediate signal watcher did not stop within {:?}; detaching it",
                SHUTDOWN_TIMEOUT
            );
        }
    }
}

impl Drop for SignalWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Spawn the immediate-mode signal watcher.
///
/// The watcher runs for the lifetime of the returned handle, even while
/// immediate mode is off, so enabling the mode can act on an already-present
/// signal without waiting for a new edge.
pub fn spawn_signal_watcher(
    video: Arc<dyn VideoInput>,
    commands: Sender<Command>,
) -> SignalWatcher {
    spawn_signal_watcher_with(
        move || video.signal_present(),
        commands,
        WatcherTiming::default(),
    )
}

/// Spawn a watcher around an arbitrary probe, used by tests.
fn spawn_signal_watcher_with<F>(
    probe: F,
    commands: Sender<Command>,
    timing: WatcherTiming,
) -> SignalWatcher
where
    F: Fn() -> Result<bool, StartError> + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();

    let thread = thread::Builder::new()
        .name("vrc-signal-watcher".to_owned())
        .spawn(move || {
            let mut sampler = SignalSampler::new(timing.stability, ERROR_LOG_INTERVAL);

            while !thread_stop.load(Ordering::SeqCst) {
                let now = Instant::now();
                let result = probe();
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }

                if let Some(present) = sampler.observe(now, result) {
                    if commands.send(Command::ImmediateSignal { present }).is_err() {
                        break;
                    }
                }

                if !wait_while_running(&thread_stop, timing.poll, timing.sleep_slice) {
                    break;
                }
            }
        })
        .expect("failed to spawn the immediate signal watcher");

    SignalWatcher {
        stop,
        thread: Some(thread),
    }
}

/// Wait for `total`, waking every `slice` to check the stop flag.
///
/// Returns `false` when the watcher was asked to stop.
fn wait_while_running(stop: &AtomicBool, total: Duration, slice: Duration) -> bool {
    let deadline = Instant::now() + total;
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        thread::sleep(slice.min(remaining));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{RecvTimeoutError, bounded, unbounded};
    use std::sync::OnceLock;
    use vrc_diagnostics::Diagnostics;
    use vrc_test_support::fake::FakeVideoInput;

    const HALF: Duration = Duration::from_millis(500);

    fn sampler() -> SignalSampler {
        SignalSampler::new(STABILITY_THRESHOLD, ERROR_LOG_INTERVAL)
    }

    fn probe_error() -> StartError {
        StartError::Other("fake probe failure".to_owned())
    }

    fn captured_logs() -> Arc<Diagnostics> {
        static LOGS: OnceLock<Arc<Diagnostics>> = OnceLock::new();
        LOGS.get_or_init(|| {
            let diagnostics = Arc::new(Diagnostics::new(256));
            let _ = vrc_diagnostics::init_logging(diagnostics.clone(), false);
            diagnostics
        })
        .clone()
    }

    #[test]
    fn two_present_samples_half_a_second_apart_do_not_emit() {
        let t0 = Instant::now();
        let mut filter = StabilityFilter::new(STABILITY_THRESHOLD);

        assert_eq!(filter.observe(t0, true), None);
        assert_eq!(filter.observe(t0 + HALF, true), None);
    }

    #[test]
    fn a_flicker_before_one_second_does_not_emit() {
        let t0 = Instant::now();
        let mut filter = StabilityFilter::new(STABILITY_THRESHOLD);

        assert_eq!(filter.observe(t0, true), None);
        assert_eq!(filter.observe(t0 + HALF, false), None);
        assert_eq!(filter.observe(t0 + STABILITY_THRESHOLD, true), None);
        assert_eq!(filter.observe(t0 + STABILITY_THRESHOLD + HALF, true), None);
        assert_eq!(
            filter.observe(t0 + STABILITY_THRESHOLD + STABILITY_THRESHOLD, true),
            Some(true)
        );
    }

    #[test]
    fn one_stable_present_second_emits_once() {
        let t0 = Instant::now();
        let mut filter = StabilityFilter::new(STABILITY_THRESHOLD);

        assert_eq!(filter.observe(t0, true), None);
        assert_eq!(filter.observe(t0 + HALF, true), None);
        assert_eq!(filter.observe(t0 + STABILITY_THRESHOLD, true), Some(true));
        assert_eq!(filter.observe(t0 + STABILITY_THRESHOLD + HALF, true), None);
        assert_eq!(
            filter.observe(t0 + STABILITY_THRESHOLD + STABILITY_THRESHOLD, true),
            None
        );
    }

    #[test]
    fn one_stable_absent_second_after_present_emits_false() {
        let t0 = Instant::now();
        let mut filter = StabilityFilter::new(STABILITY_THRESHOLD);

        assert_eq!(filter.observe(t0, true), None);
        assert_eq!(filter.observe(t0 + STABILITY_THRESHOLD, true), Some(true));

        let absent_at = t0 + STABILITY_THRESHOLD + HALF;
        assert_eq!(filter.observe(absent_at, false), None);
        assert_eq!(filter.observe(absent_at + HALF, false), None);
        assert_eq!(
            filter.observe(absent_at + STABILITY_THRESHOLD, false),
            Some(false)
        );
        assert_eq!(
            filter.observe(absent_at + STABILITY_THRESHOLD + HALF, false),
            None
        );
    }

    #[test]
    fn initial_absence_is_not_an_edge() {
        let t0 = Instant::now();
        let mut filter = StabilityFilter::new(STABILITY_THRESHOLD);

        assert_eq!(filter.observe(t0, false), None);
        assert_eq!(filter.observe(t0 + STABILITY_THRESHOLD, false), None);
    }

    #[test]
    fn fake_video_samples_follow_a_controlled_clock() {
        let video = FakeVideoInput::new();
        let t0 = Instant::now();
        let mut sampler = sampler();

        assert_eq!(sampler.observe(t0, video.signal_present()), None);
        assert_eq!(sampler.observe(t0 + HALF, video.signal_present()), None);
        assert_eq!(
            sampler.observe(t0 + STABILITY_THRESHOLD, video.signal_present()),
            Some(true)
        );

        video.set_missing(true);
        let absent_at = t0 + STABILITY_THRESHOLD + HALF;
        assert_eq!(sampler.observe(absent_at, video.signal_present()), None);
        assert_eq!(
            sampler.observe(absent_at + STABILITY_THRESHOLD, video.signal_present()),
            Some(false)
        );
    }

    #[test]
    fn probe_error_while_present_keeps_presence_and_does_not_emit_absent() {
        let t0 = Instant::now();
        let mut sampler = sampler();

        assert_eq!(sampler.observe(t0, Ok(true)), None);
        assert_eq!(sampler.observe(t0 + HALF, Ok(true)), None);
        assert_eq!(
            sampler.observe(t0 + STABILITY_THRESHOLD, Ok(true)),
            Some(true)
        );

        // A whole error window must not publish an absent edge. The controller
        // latch is cleared only by `ImmediateSignal { present: false }`, so no
        // message here means the latch survives the unknown interval.
        let error_at = t0 + STABILITY_THRESHOLD + HALF;
        assert_eq!(sampler.observe(error_at, Err(probe_error())), None);
        assert_eq!(
            sampler.observe(error_at + STABILITY_THRESHOLD, Err(probe_error())),
            None
        );
        assert_eq!(
            sampler.observe(error_at + STABILITY_THRESHOLD + HALF, Err(probe_error())),
            None
        );

        // Recovery still sees an already-stable present signal, so it must not
        // publish a duplicate present edge either.
        assert_eq!(
            sampler.observe(
                error_at + STABILITY_THRESHOLD + STABILITY_THRESHOLD,
                Ok(true)
            ),
            None
        );
    }

    #[test]
    fn recovery_restarts_stability_after_an_unknown_sample() {
        let t0 = Instant::now();
        let mut sampler = sampler();

        assert_eq!(sampler.observe(t0, Ok(true)), None);
        assert_eq!(sampler.observe(t0 + HALF, Err(probe_error())), None);

        // The unknown sample discarded the partial window; recovery starts a
        // fresh one-second window instead of finishing the old one.
        assert_eq!(sampler.observe(t0 + Duration::from_secs(2), Ok(true)), None);
        assert_eq!(
            sampler.observe(t0 + Duration::from_secs(2) + HALF, Ok(true)),
            None
        );
        assert_eq!(
            sampler.observe(t0 + Duration::from_secs(2) + STABILITY_THRESHOLD, Ok(true)),
            Some(true)
        );
    }

    #[test]
    fn stable_absence_is_detected_after_a_probe_error() {
        let t0 = Instant::now();
        let mut sampler = sampler();

        assert_eq!(sampler.observe(t0, Ok(true)), None);
        assert_eq!(
            sampler.observe(t0 + STABILITY_THRESHOLD, Ok(true)),
            Some(true)
        );

        let error_at = t0 + STABILITY_THRESHOLD + HALF;
        assert_eq!(sampler.observe(error_at, Err(probe_error())), None);

        let absent_at = error_at + HALF;
        assert_eq!(sampler.observe(absent_at, Ok(false)), None);
        assert_eq!(
            sampler.observe(absent_at + STABILITY_THRESHOLD, Ok(false)),
            Some(false)
        );
    }

    #[test]
    fn probe_error_log_is_rate_limited_and_resets_after_recovery() {
        let t0 = Instant::now();
        let mut log = ProbeErrorLog::new(Duration::from_secs(10));

        assert!(log.should_log(t0), "the first error must be logged");
        assert!(
            !log.should_log(t0 + Duration::from_secs(5)),
            "repeated errors inside the interval must be suppressed"
        );
        assert!(
            log.should_log(t0 + Duration::from_secs(10)),
            "a continuing error streak must be logged again after the interval"
        );

        log.recovered();
        assert!(
            log.should_log(t0 + Duration::from_secs(10)),
            "a new error after recovery must be logged immediately"
        );
    }

    #[test]
    fn watcher_sends_only_stable_presence_edges() {
        let video = Arc::new(FakeVideoInput::new());
        let probe_video = video.clone();
        let (commands, command_rx) = unbounded();
        let watcher = spawn_signal_watcher_with(
            move || probe_video.signal_present(),
            commands,
            WatcherTiming {
                poll: Duration::from_millis(5),
                stability: Duration::from_millis(20),
                sleep_slice: Duration::from_millis(1),
            },
        );

        assert_eq!(
            command_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("the watcher must publish a stable present edge"),
            Command::ImmediateSignal { present: true }
        );
        assert_eq!(
            command_rx
                .recv_timeout(Duration::from_millis(50))
                .expect_err("a stable present value must not be published twice"),
            RecvTimeoutError::Timeout
        );

        video.set_missing(true);
        assert_eq!(
            command_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("the watcher must publish a stable absent edge"),
            Command::ImmediateSignal { present: false }
        );

        drop(watcher);
    }

    #[test]
    fn probe_errors_do_not_publish_absence_or_duplicate_presence() {
        let erroring = Arc::new(AtomicBool::new(false));
        let probe_erroring = erroring.clone();
        let (commands, command_rx) = unbounded();
        let watcher = spawn_signal_watcher_with(
            move || {
                if probe_erroring.load(Ordering::SeqCst) {
                    Err(probe_error())
                } else {
                    Ok(true)
                }
            },
            commands,
            WatcherTiming {
                poll: Duration::from_millis(5),
                stability: Duration::from_millis(20),
                sleep_slice: Duration::from_millis(1),
            },
        );

        assert_eq!(
            command_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("the watcher must publish a stable present edge"),
            Command::ImmediateSignal { present: true }
        );

        erroring.store(true, Ordering::SeqCst);
        assert_eq!(
            command_rx
                .recv_timeout(Duration::from_millis(100))
                .expect_err("probe errors must not publish an absent edge"),
            RecvTimeoutError::Timeout
        );

        erroring.store(false, Ordering::SeqCst);
        assert_eq!(
            command_rx
                .recv_timeout(Duration::from_millis(50))
                .expect_err("recovery must not republish an unchanged present value"),
            RecvTimeoutError::Timeout
        );

        drop(watcher);
    }

    #[test]
    fn dropping_the_watcher_stops_the_thread_within_a_bound() {
        let stop_video = Arc::new(FakeVideoInput::new());
        let (commands, _command_rx) = unbounded();
        let watcher = spawn_signal_watcher_with(
            move || stop_video.signal_present(),
            commands,
            WatcherTiming {
                poll: Duration::from_secs(60),
                stability: STABILITY_THRESHOLD,
                sleep_slice: Duration::from_millis(1),
            },
        );

        let started = Instant::now();
        drop(watcher);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "dropping the watcher must not block indefinitely"
        );
    }

    #[test]
    fn dropping_the_watcher_returns_and_logs_when_the_probe_is_blocked() {
        let logs = captured_logs();
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let (commands, _command_rx) = unbounded();
        let watcher = spawn_signal_watcher_with(
            move || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                Ok(true)
            },
            commands,
            WatcherTiming {
                poll: Duration::from_secs(60),
                stability: STABILITY_THRESHOLD,
                sleep_slice: Duration::from_millis(1),
            },
        );

        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the watcher never entered the probe");

        let started = Instant::now();
        drop(watcher);
        let elapsed = started.elapsed();
        assert!(
            elapsed >= SHUTDOWN_TIMEOUT.saturating_sub(Duration::from_millis(50)),
            "drop returned before the bounded join could expire: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "drop must stay bounded while the probe is blocked: {elapsed:?}"
        );

        let snapshot = logs.snapshot();
        assert!(
            snapshot.contains("immediate signal watcher did not stop within"),
            "the blocked watcher must log its detach: {snapshot}"
        );

        release_tx.send(()).expect("release the blocked probe");
    }
}

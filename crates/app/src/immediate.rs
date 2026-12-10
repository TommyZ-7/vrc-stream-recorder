// SPDX-License-Identifier: GPL-3.0-or-later

//! Immediate-mode Spout signal watcher.
//!
//! The watcher polls the platform presence probe independently of the
//! controller worker and the settings window. It publishes only stable presence
//! transitions, so a short flicker neither starts nor stops a recording.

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
}

/// Feed one probe result into the stability filter.
///
/// Probe errors are logged and treated as absence, as required for immediate
/// mode: a missing sender must never leave a stale "present" latch behind.
fn record_sample(
    filter: &mut StabilityFilter,
    now: Instant,
    result: Result<bool, StartError>,
) -> Option<bool> {
    let present = match result {
        Ok(present) => present,
        Err(err) => {
            log::warn!("immediate signal probe failed; treating the signal as absent: {err}");
            false
        }
    };
    filter.observe(now, present)
}

/// Sample the video input and return a stable presence edge, if any.
fn sample_signal(
    video: &dyn VideoInput,
    filter: &mut StabilityFilter,
    now: Instant,
) -> Option<bool> {
    record_sample(filter, now, video.signal_present())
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
    spawn_signal_watcher_with(video, commands, WatcherTiming::default())
}

/// Spawn a watcher with explicit timing, used by tests.
fn spawn_signal_watcher_with(
    video: Arc<dyn VideoInput>,
    commands: Sender<Command>,
    timing: WatcherTiming,
) -> SignalWatcher {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();

    let thread = thread::Builder::new()
        .name("vrc-signal-watcher".to_owned())
        .spawn(move || {
            let mut filter = StabilityFilter::new(timing.stability);

            while !thread_stop.load(Ordering::SeqCst) {
                let now = Instant::now();
                if let Some(present) = sample_signal(video.as_ref(), &mut filter, now) {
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
    use crossbeam_channel::{RecvTimeoutError, unbounded};
    use vrc_test_support::fake::FakeVideoInput;

    const HALF: Duration = Duration::from_millis(500);

    fn filter() -> StabilityFilter {
        StabilityFilter::new(STABILITY_THRESHOLD)
    }

    fn probe_error() -> StartError {
        StartError::Other("fake probe failure".to_owned())
    }

    #[test]
    fn two_present_samples_half_a_second_apart_do_not_emit() {
        let t0 = Instant::now();
        let mut filter = filter();

        assert_eq!(filter.observe(t0, true), None);
        assert_eq!(filter.observe(t0 + HALF, true), None);
    }

    #[test]
    fn a_flicker_before_one_second_does_not_emit() {
        let t0 = Instant::now();
        let mut filter = filter();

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
        let mut filter = filter();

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
        let mut filter = filter();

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
        let mut filter = filter();

        assert_eq!(filter.observe(t0, false), None);
        assert_eq!(filter.observe(t0 + STABILITY_THRESHOLD, false), None);
    }

    #[test]
    fn fake_video_samples_follow_a_controlled_clock() {
        let video = FakeVideoInput::new();
        let t0 = Instant::now();
        let mut filter = filter();

        assert_eq!(sample_signal(&video, &mut filter, t0), None);
        assert_eq!(sample_signal(&video, &mut filter, t0 + HALF), None);
        assert_eq!(
            sample_signal(&video, &mut filter, t0 + STABILITY_THRESHOLD),
            Some(true)
        );

        video.set_missing(true);
        let absent_at = t0 + STABILITY_THRESHOLD + HALF;
        assert_eq!(sample_signal(&video, &mut filter, absent_at), None);
        assert_eq!(
            sample_signal(&video, &mut filter, absent_at + STABILITY_THRESHOLD),
            Some(false)
        );
    }

    #[test]
    fn probe_errors_are_treated_as_absent_without_panicking() {
        let t0 = Instant::now();
        let mut filter = filter();

        assert_eq!(record_sample(&mut filter, t0, Ok(true)), None);
        assert_eq!(record_sample(&mut filter, t0 + HALF, Ok(true)), None);
        assert_eq!(
            record_sample(&mut filter, t0 + STABILITY_THRESHOLD, Ok(true)),
            Some(true)
        );

        let error_at = t0 + STABILITY_THRESHOLD + HALF;
        assert_eq!(
            record_sample(&mut filter, error_at, Err(probe_error())),
            None
        );
        assert_eq!(
            record_sample(&mut filter, error_at + HALF, Err(probe_error())),
            None
        );
        assert_eq!(
            record_sample(
                &mut filter,
                error_at + STABILITY_THRESHOLD,
                Err(probe_error())
            ),
            Some(false)
        );
    }

    #[test]
    fn watcher_sends_only_stable_presence_edges() {
        let video = Arc::new(FakeVideoInput::new());
        let (commands, command_rx) = unbounded();
        let watcher = spawn_signal_watcher_with(
            video.clone(),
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
    fn dropping_the_watcher_stops_the_thread_within_a_bound() {
        let video = Arc::new(FakeVideoInput::new());
        let (commands, _command_rx) = unbounded();
        let watcher = spawn_signal_watcher_with(
            video,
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
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop notifications for recording events.
//!
//! Notifications are fire-and-forget: when no notification daemon is
//! reachable, the error is ignored and the tray remains the fallback. A slow
//! D-Bus daemon must never block the controller or the shell, so `notify`
//! enqueues onto a small bounded worker queue and drops excess entries.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, Sender, bounded};
use vrc_core::i18n::I18n;
use vrc_platform::audio::{Notification, Notifier};

use crate::APP_NAME;

/// Maximum notifications queued before excess entries are dropped.
const NOTIFY_QUEUE_CAPACITY: usize = 32;

/// How long `Drop` waits for the notification worker before detaching it.
const NOTIFY_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// Function that displays one already-localized notification.
type Delivery = Box<dyn Fn(&I18n, &Notification) + Send + 'static>;

/// Shows recording events as desktop notifications.
pub struct LinuxNotifier {
    tx: Sender<Notification>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl LinuxNotifier {
    /// Build a notifier that localizes text with `i18n`.
    pub fn new(i18n: Arc<RwLock<I18n>>) -> LinuxNotifier {
        Self::with_delivery(i18n, Box::new(show_notification))
    }

    /// Build a notifier with a custom delivery function (used by tests).
    fn with_delivery(i18n: Arc<RwLock<I18n>>, delivery: Delivery) -> LinuxNotifier {
        let (tx, rx) = bounded::<Notification>(NOTIFY_QUEUE_CAPACITY);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_i18n = i18n.clone();
        let worker = thread::Builder::new()
            .name("vrc-notifications".to_owned())
            .spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(notification) => {
                            // A notifier panic must not kill the worker; later
                            // notifications are still useful.
                            let i18n = thread_i18n
                                .read()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    delivery(&i18n, &notification);
                                }));
                            if result.is_err() {
                                log::error!("desktop notification delivery panicked; continuing");
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .expect("failed to spawn the notification worker");

        LinuxNotifier {
            tx,
            stop,
            worker: Some(worker),
        }
    }
}

impl Notifier for LinuxNotifier {
    fn notify(&self, n: &Notification) {
        // Never wait for the notification daemon; a full queue means the user
        // already has enough recent notifications to look at.
        if self.tx.try_send(n.clone()).is_err() {
            log::debug!("notification queue is full or closed; dropping {n:?}");
        }
    }
}

impl Drop for LinuxNotifier {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let Some(worker) = self.worker.take() else {
            return;
        };
        let deadline = Instant::now() + NOTIFY_SHUTDOWN_TIMEOUT;
        while !worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if worker.is_finished() {
            let _ = worker.join();
        } else {
            log::warn!("notification worker did not stop; detaching it");
        }
    }
}

/// Display `notification` through the desktop notification daemon.
fn show_notification(i18n: &I18n, n: &Notification) {
    let (summary, body) = notification_text(i18n, n);

    // Missing notification daemons and D-Bus failures are expected on
    // minimal desktops; the tray is the fallback.
    let _ = notify_rust::Notification::new()
        .appname(APP_NAME)
        .summary(&summary)
        .body(&body)
        .show();
}

/// Localized summary and body for `notification`.
fn notification_text(i18n: &I18n, notification: &Notification) -> (String, String) {
    let summary = match notification {
        Notification::DiskLow { available_gb } => {
            // This locale string contains `{gb}`, so it needs interpolation.
            let gb = format!("{available_gb:.1}");
            i18n.tf("notify.disk_low", &[("gb", gb.as_str())])
        }
        other => i18n.t(other.summary_key()).to_owned(),
    };

    let body = match notification {
        Notification::StartFailed(detail)
        | Notification::FinalizeFailed(detail)
        | Notification::Other(detail) => detail.clone(),
        Notification::InputLost | Notification::DiskLow { .. } => String::new(),
    };

    (summary, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrc_core::config::Language;
    use vrc_platform::audio::Notification;

    fn i18n(language: Language) -> I18n {
        I18n::new(language)
    }

    #[test]
    fn english_summary_and_detail_are_localized() {
        let i18n = i18n(Language::En);
        let (summary, body) =
            notification_text(&i18n, &Notification::StartFailed("gst boom".to_owned()));
        assert_eq!(summary, "Recording could not start");
        assert_eq!(body, "gst boom");
    }

    #[test]
    fn japanese_summary_and_detail_are_localized() {
        let i18n = i18n(Language::Ja);
        let (summary, body) = notification_text(
            &i18n,
            &Notification::FinalizeFailed("書き込み失敗".to_owned()),
        );
        assert_eq!(summary, "録画の終了処理に失敗しました");
        assert_eq!(body, "書き込み失敗");
    }

    #[test]
    fn input_lost_has_no_body() {
        for language in [Language::Ja, Language::En] {
            let i18n = i18n(language);
            let (summary, body) = notification_text(&i18n, &Notification::InputLost);
            assert!(body.is_empty());
            assert!(!summary.is_empty());
            assert!(
                !summary.starts_with("notify."),
                "missing translation: {summary}"
            );
        }
    }

    #[test]
    fn disk_low_interpolates_available_space_without_placeholders() {
        for language in [Language::Ja, Language::En] {
            let i18n = i18n(language);
            let (summary, body) =
                notification_text(&i18n, &Notification::DiskLow { available_gb: 1.5 });

            assert!(
                !summary.contains("{gb}"),
                "unreplaced placeholder: {summary}"
            );
            assert!(
                summary.contains("1.5"),
                "missing available space: {summary}"
            );
            assert!(body.is_empty());
        }
    }

    #[test]
    fn other_errors_carry_the_detail_as_body() {
        let i18n = i18n(Language::En);
        let (summary, body) =
            notification_text(&i18n, &Notification::Other("something odd".to_owned()));
        assert_eq!(summary, "An error occurred");
        assert_eq!(body, "something odd");
    }

    #[test]
    fn notify_returns_immediately_when_delivery_is_blocked() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let (release_tx, release_rx) = mpsc::channel::<()>();
        let delivered = Arc::new(AtomicUsize::new(0));
        let delivered_by_worker = delivered.clone();
        let notifier = LinuxNotifier::with_delivery(
            Arc::new(RwLock::new(i18n(Language::En))),
            Box::new(move |_i18n, _notification| {
                let _ = release_rx.recv();
                delivered_by_worker.fetch_add(1, Ordering::SeqCst);
            }),
        );

        let started = Instant::now();
        for _ in 0..100 {
            notifier.notify(&Notification::InputLost);
        }
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "notify must queue instead of waiting for the notification daemon"
        );

        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while delivered.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "the notification worker never delivered an entry"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(notifier);
    }
}

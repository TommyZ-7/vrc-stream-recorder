// SPDX-License-Identifier: GPL-3.0-or-later

//! Tray balloons for recording events.
//!
//! Windows has no separate notification service in this application: the tray
//! icon owns the balloon channel, so [`WindowsNotifier`] forwards localized
//! text to the tray thread. If the tray is unavailable, notifications are
//! silently dropped; the tray itself is the primary status display.

use std::sync::{Arc, RwLock};

use vrc_core::i18n::I18n;
use vrc_platform::audio::{Notification, Notifier};

use crate::tray::{Balloon, BalloonKind, BalloonSender};

/// Shows recording events as notification-area balloons.
pub struct WindowsNotifier {
    i18n: Arc<RwLock<I18n>>,
    balloons: Option<BalloonSender>,
}

impl WindowsNotifier {
    /// Build a notifier localized with `i18n`.
    ///
    /// `balloons` comes from [`WindowsTray::balloon_sender`](crate::WindowsTray::balloon_sender).
    /// Passing `None` keeps the trait implementation usable when the tray
    /// failed to start; [`Notifier::notify`] then does nothing.
    pub fn new(i18n: Arc<RwLock<I18n>>, balloons: Option<BalloonSender>) -> WindowsNotifier {
        WindowsNotifier { i18n, balloons }
    }
}

impl Notifier for WindowsNotifier {
    fn notify(&self, n: &Notification) {
        let Some(balloons) = &self.balloons else {
            return;
        };

        // Copy the localized strings out before handing the balloon to the
        // tray thread; a poisoned locale lock is recoverable.
        let (title, text, kind) = {
            let i18n = self
                .i18n
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            notification_text(&i18n, n)
        };

        balloons.show(Balloon::new(title, text, kind));
    }
}

/// Localized title/body and balloon severity for `notification`.
fn notification_text(i18n: &I18n, notification: &Notification) -> (String, String, BalloonKind) {
    let title = match notification {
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

    let kind = match notification {
        Notification::StartFailed(_) | Notification::FinalizeFailed(_) | Notification::Other(_) => {
            BalloonKind::Error
        }
        Notification::InputLost | Notification::DiskLow { .. } => BalloonKind::Warning,
    };

    (title, body, kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrc_core::config::Language;

    fn i18n(language: Language) -> I18n {
        I18n::new(language)
    }

    #[test]
    fn english_summary_and_detail_are_localized() {
        let i18n = i18n(Language::En);
        let (title, body, kind) =
            notification_text(&i18n, &Notification::StartFailed("gst boom".to_owned()));
        assert_eq!(title, "Recording could not start");
        assert_eq!(body, "gst boom");
        assert_eq!(kind, BalloonKind::Error);
    }

    #[test]
    fn japanese_summary_and_detail_are_localized() {
        let i18n = i18n(Language::Ja);
        let (title, body, kind) = notification_text(
            &i18n,
            &Notification::FinalizeFailed("書き込み失敗".to_owned()),
        );
        assert_eq!(title, "録画の終了処理に失敗しました");
        assert_eq!(body, "書き込み失敗");
        assert_eq!(kind, BalloonKind::Error);
    }

    #[test]
    fn warnings_have_no_body_and_use_the_warning_icon() {
        for language in [Language::Ja, Language::En] {
            let i18n = i18n(language);
            for notification in [
                Notification::InputLost,
                Notification::DiskLow { available_gb: 1.5 },
            ] {
                let (title, body, kind) = notification_text(&i18n, &notification);
                assert!(body.is_empty());
                assert!(!title.is_empty());
                assert!(
                    !title.starts_with("notify."),
                    "missing translation: {title}"
                );
                assert_eq!(kind, BalloonKind::Warning);
            }
        }
    }

    #[test]
    fn disk_low_interpolates_available_space_without_placeholders() {
        for language in [Language::Ja, Language::En] {
            let i18n = i18n(language);
            let (title, _, _) =
                notification_text(&i18n, &Notification::DiskLow { available_gb: 1.5 });
            assert!(!title.contains("{gb}"), "unreplaced placeholder: {title}");
            assert!(title.contains("1.5"), "missing available space: {title}");
        }
    }

    #[test]
    fn other_errors_carry_the_detail_and_an_error_icon() {
        let i18n = i18n(Language::En);
        let (title, body, kind) =
            notification_text(&i18n, &Notification::Other("something odd".to_owned()));
        assert_eq!(title, "An error occurred");
        assert_eq!(body, "something odd");
        assert_eq!(kind, BalloonKind::Error);
    }

    #[test]
    fn notifier_without_a_tray_does_not_panic() {
        let notifier = WindowsNotifier::new(Arc::new(RwLock::new(i18n(Language::En))), None);
        notifier.notify(&Notification::InputLost);
    }
}

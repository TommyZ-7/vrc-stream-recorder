// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop notifications for recording events.
//!
//! Notifications are fire-and-forget: when no notification daemon is
//! reachable, the error is ignored and the tray remains the fallback.

use std::sync::{Arc, RwLock};

use vrc_core::i18n::I18n;
use vrc_platform::audio::{Notification, Notifier};

use crate::APP_NAME;

/// Shows recording events as desktop notifications.
pub struct LinuxNotifier {
    i18n: Arc<RwLock<I18n>>,
}

impl LinuxNotifier {
    /// Build a notifier that localizes text with `i18n`.
    pub fn new(i18n: Arc<RwLock<I18n>>) -> LinuxNotifier {
        LinuxNotifier { i18n }
    }
}

impl Notifier for LinuxNotifier {
    fn notify(&self, n: &Notification) {
        // A poisoned lock means a previous reader panicked; the locale data is
        // still intact, so keep using it instead of panicking the caller.
        let (summary, body) = {
            let i18n = self
                .i18n
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            notification_text(&i18n, n)
        };

        // Missing notification daemons and D-Bus failures are expected on
        // minimal desktops; the tray is the fallback.
        let _ = notify_rust::Notification::new()
            .appname(APP_NAME)
            .summary(&summary)
            .body(&body)
            .show();
    }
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
}

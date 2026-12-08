// SPDX-License-Identifier: GPL-3.0-or-later

//! StatusNotifierItem tray implementation using `ksni`.
//!
//! The tray owns a shared [`TrayModel`] and forwards user actions as
//! [`TrayCommand`] values over a channel, so the UI thread never blocks inside
//! a D-Bus callback.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use crossbeam_channel::Sender;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Icon, ToolTip};
use vrc_core::i18n::I18n;
use vrc_platform::PlatformError;
use vrc_platform::tray::{TrayBackend, TrayCommand, TrayLabels, TrayModel, TrayState, icon_argb};

use crate::APP_NAME;

/// StatusNotifierItem identifier and icon-theme name.
const APP_ID: &str = "vrc-stream-recorder";

/// Icon sizes exposed to the StatusNotifierHost.
const ICON_SIZES: [i32; 2] = [16, 32];

/// Linux system tray backed by a `ksni` service thread.
pub struct LinuxTray {
    model: Arc<Mutex<TrayModel>>,
    handle: Handle<LinuxTrayHandle>,
}

impl LinuxTray {
    /// Spawn the tray service and render `model`.
    pub fn new(
        model: Arc<Mutex<TrayModel>>,
        tx: Sender<TrayCommand>,
    ) -> Result<LinuxTray, PlatformError> {
        let handle = LinuxTrayHandle {
            model: Arc::clone(&model),
            tx,
        }
        .spawn()
        .map_err(|error| {
            PlatformError::Io(io::Error::other(format!(
                "failed to start the system tray: {error}"
            )))
        })?;

        Ok(LinuxTray { model, handle })
    }
}

impl TrayBackend for LinuxTray {
    fn set_model(&self, model: TrayModel) {
        {
            let mut shared = lock(&self.model);
            *shared = model;
        }
        let _ = self.handle.update(|_| {});
    }
}

impl Drop for LinuxTray {
    fn drop(&mut self) {
        // Stop the service thread with the tray object instead of leaking it.
        self.handle.shutdown().wait();
    }
}

/// Localized menu labels for the active UI language.
pub fn tray_labels(i18n: &I18n) -> TrayLabels {
    TrayLabels {
        start: i18n.t("tray.start").to_owned(),
        stop: i18n.t("tray.stop").to_owned(),
        settings: i18n.t("tray.settings").to_owned(),
        open_folder: i18n.t("tray.open_folder").to_owned(),
        check_update: i18n.t("tray.check_update").to_owned(),
        quit: i18n.t("tray.quit").to_owned(),
    }
}

/// The `ksni` item. It reads the shared model on every D-Bus property query.
struct LinuxTrayHandle {
    model: Arc<Mutex<TrayModel>>,
    tx: Sender<TrayCommand>,
}

impl LinuxTrayHandle {
    fn model(&self) -> MutexGuard<'_, TrayModel> {
        lock(&self.model)
    }
}

impl ksni::Tray for LinuxTrayHandle {
    fn id(&self) -> String {
        APP_ID.to_owned()
    }

    fn title(&self) -> String {
        APP_NAME.to_owned()
    }

    fn icon_name(&self) -> String {
        APP_ID.to_owned()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        tray_icons(self.model().state)
    }

    fn tool_tip(&self) -> ToolTip {
        let model = self.model();
        ToolTip {
            icon_name: APP_ID.to_owned(),
            icon_pixmap: tray_icons(model.state),
            title: model.state_label.clone(),
            description: model.recording_time.clone().unwrap_or_default(),
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let model = self.model();
        let labels = &model.labels;
        let update_label = model
            .update_label
            .clone()
            .unwrap_or_else(|| labels.check_update.clone());

        vec![
            command_item(
                labels.start.clone(),
                model.can_start,
                &self.tx,
                TrayCommand::Start,
            ),
            command_item(
                labels.stop.clone(),
                model.can_stop,
                &self.tx,
                TrayCommand::Stop,
            ),
            MenuItem::Separator,
            command_item(
                labels.settings.clone(),
                true,
                &self.tx,
                TrayCommand::OpenSettings,
            ),
            command_item(
                labels.open_folder.clone(),
                true,
                &self.tx,
                TrayCommand::OpenFolder,
            ),
            command_item(update_label, true, &self.tx, TrayCommand::CheckUpdate),
            MenuItem::Separator,
            command_item(labels.quit.clone(), true, &self.tx, TrayCommand::Quit),
        ]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCommand::OpenSettings);
    }
}

fn lock(model: &Mutex<TrayModel>) -> MutexGuard<'_, TrayModel> {
    model
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn tray_icons(state: TrayState) -> Vec<Icon> {
    ICON_SIZES
        .into_iter()
        .map(|size| Icon {
            width: size,
            height: size,
            data: icon_argb(state, size as u32),
        })
        .collect()
}

fn command_item<T: 'static>(
    label: String,
    enabled: bool,
    tx: &Sender<TrayCommand>,
    command: TrayCommand,
) -> MenuItem<T> {
    let tx = tx.clone();
    MenuItem::Standard(StandardItem {
        label,
        enabled,
        activate: Box::new(move |_| {
            // Unbounded send: the callback must never block the D-Bus thread.
            let _ = tx.send(command);
        }),
        ..StandardItem::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrc_core::config::Language;

    #[test]
    fn tray_labels_follow_the_locale() {
        let ja = tray_labels(&I18n::new(Language::Ja));
        assert_eq!(ja.start, "録画を開始");
        assert_eq!(ja.stop, "録画を停止");
        assert_eq!(ja.check_update, "アップデートを確認...");
        assert_eq!(ja.quit, "終了");

        let en = tray_labels(&I18n::new(Language::En));
        assert_eq!(en.start, "Start Recording");
        assert_eq!(en.check_update, "Check for Updates...");
        assert_eq!(en.quit, "Quit");
    }

    #[test]
    fn icons_cover_both_required_sizes() {
        for state in [TrayState::Idle, TrayState::Recording, TrayState::Error] {
            let icons = tray_icons(state);
            assert_eq!(
                icons.iter().map(|icon| icon.width).collect::<Vec<_>>(),
                [16, 32]
            );
            for icon in icons {
                assert_eq!(icon.height, icon.width);
                assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
            }
        }
    }

    #[test]
    fn linux_tray_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LinuxTray>();
    }
}

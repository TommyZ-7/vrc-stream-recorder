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
    ///
    /// Actions are best-effort: if `tx` is a full bounded channel or its
    /// receiver has gone away, the tray drops the action instead of blocking
    /// the `ksni` D-Bus thread. Callers should still drain commands promptly.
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
        menu_spec(&self.model())
            .into_iter()
            .map(|entry| match entry {
                MenuEntry::Action {
                    label,
                    enabled,
                    command,
                } => command_item(label, enabled, &self.tx, command),
                MenuEntry::Separator => MenuItem::Separator,
            })
            .collect()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        send_command(&self.tx, TrayCommand::OpenSettings);
    }
}

fn lock(model: &Mutex<TrayModel>) -> MutexGuard<'_, TrayModel> {
    model
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One entry in the pure menu description.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuEntry {
    Action {
        label: String,
        enabled: bool,
        command: TrayCommand,
    },
    Separator,
}

/// Pure menu description shared by rendering and tests.
fn menu_spec(model: &TrayModel) -> Vec<MenuEntry> {
    let labels = &model.labels;
    let update_label = model
        .update_label
        .clone()
        .unwrap_or_else(|| labels.check_update.clone());

    vec![
        MenuEntry::Action {
            label: labels.start.clone(),
            enabled: model.can_start,
            command: TrayCommand::Start,
        },
        MenuEntry::Action {
            label: labels.stop.clone(),
            enabled: model.can_stop,
            command: TrayCommand::Stop,
        },
        MenuEntry::Separator,
        MenuEntry::Action {
            label: labels.settings.clone(),
            enabled: true,
            command: TrayCommand::OpenSettings,
        },
        MenuEntry::Action {
            label: labels.open_folder.clone(),
            enabled: true,
            command: TrayCommand::OpenFolder,
        },
        MenuEntry::Action {
            label: update_label,
            enabled: true,
            command: TrayCommand::CheckUpdate,
        },
        MenuEntry::Separator,
        MenuEntry::Action {
            label: labels.quit.clone(),
            enabled: true,
            command: TrayCommand::Quit,
        },
    ]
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
        activate: Box::new(move |_| send_command(&tx, command)),
        ..StandardItem::default()
    })
}

/// Deliver `command` without blocking the D-Bus thread.
///
/// `try_send` enforces the non-blocking contract for both bounded and
/// unbounded channels: a full queue or a gone receiver drops the action.
/// `ksni` runs callbacks under its service lock and `set_model` needs the same
/// lock, so a blocking send could deadlock the tray and the shell.
fn send_command(tx: &Sender<TrayCommand>, command: TrayCommand) {
    let _ = tx.try_send(command);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;
    use vrc_core::config::Language;

    fn handle_with(tx: Sender<TrayCommand>) -> LinuxTrayHandle {
        LinuxTrayHandle {
            model: Arc::new(Mutex::new(TrayModel::idle("Idle"))),
            tx,
        }
    }

    fn action(label: &str, enabled: bool, command: TrayCommand) -> MenuEntry {
        MenuEntry::Action {
            label: label.to_owned(),
            enabled,
            command,
        }
    }

    fn find(spec: &[MenuEntry], command: TrayCommand) -> &MenuEntry {
        spec.iter()
            .find(|entry| matches!(entry, MenuEntry::Action { command: c, .. } if *c == command))
            .unwrap_or_else(|| panic!("missing {command:?} entry"))
    }

    fn label_and_enabled(entry: &MenuEntry) -> (&str, bool) {
        match entry {
            MenuEntry::Action { label, enabled, .. } => (label.as_str(), *enabled),
            MenuEntry::Separator => panic!("expected an action entry"),
        }
    }

    #[test]
    fn tray_labels_follow_the_locale() {
        assert_eq!(
            tray_labels(&I18n::new(Language::Ja)),
            TrayLabels {
                start: "録画を開始".to_owned(),
                stop: "録画を停止".to_owned(),
                settings: "設定...".to_owned(),
                open_folder: "録画フォルダーを開く".to_owned(),
                check_update: "アップデートを確認...".to_owned(),
                quit: "終了".to_owned(),
            }
        );

        assert_eq!(
            tray_labels(&I18n::new(Language::En)),
            TrayLabels {
                start: "Start Recording".to_owned(),
                stop: "Stop Recording".to_owned(),
                settings: "Settings...".to_owned(),
                open_folder: "Open Recordings Folder".to_owned(),
                check_update: "Check for Updates...".to_owned(),
                quit: "Quit".to_owned(),
            }
        );
    }

    #[test]
    fn menu_spec_orders_actions_and_maps_commands() {
        let spec = menu_spec(&TrayModel::idle("Idle"));

        assert_eq!(
            spec,
            vec![
                action("Start Recording", true, TrayCommand::Start),
                action("Stop Recording", false, TrayCommand::Stop),
                MenuEntry::Separator,
                action("Settings...", true, TrayCommand::OpenSettings),
                action("Open Recordings Folder", true, TrayCommand::OpenFolder),
                action("Check for Updates...", true, TrayCommand::CheckUpdate),
                MenuEntry::Separator,
                action("Quit", true, TrayCommand::Quit),
            ]
        );
    }

    #[test]
    fn menu_spec_enables_stop_only_while_recording() {
        let recording = menu_spec(&TrayModel::recording("Recording", "00:00:42"));

        assert_eq!(
            label_and_enabled(find(&recording, TrayCommand::Start)),
            ("Start Recording", false)
        );
        assert_eq!(
            label_and_enabled(find(&recording, TrayCommand::Stop)),
            ("Stop Recording", true)
        );

        let error = menu_spec(&TrayModel::error("Error"));
        assert_eq!(
            label_and_enabled(find(&error, TrayCommand::Start)),
            ("Start Recording", true)
        );
        assert_eq!(
            label_and_enabled(find(&error, TrayCommand::Stop)),
            ("Stop Recording", false)
        );
    }

    #[test]
    fn menu_spec_prefers_update_label_and_falls_back_to_check_update() {
        let idle = menu_spec(&TrayModel::idle("Idle"));
        assert_eq!(
            label_and_enabled(find(&idle, TrayCommand::CheckUpdate)),
            ("Check for Updates...", true)
        );

        let updated = TrayModel::idle("Idle").with_update_label("Update Available");
        let spec = menu_spec(&updated);
        assert_eq!(
            label_and_enabled(find(&spec, TrayCommand::CheckUpdate)),
            ("Update Available", true)
        );
    }

    #[test]
    fn menu_callbacks_send_their_commands_in_order() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut handle = handle_with(tx);

        let menu = handle.menu();
        let actions = menu
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Standard(item) => Some(item),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(actions.len(), 6);

        for item in actions {
            (item.activate)(&mut handle);
        }

        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [
                TrayCommand::Start,
                TrayCommand::Stop,
                TrayCommand::OpenSettings,
                TrayCommand::OpenFolder,
                TrayCommand::CheckUpdate,
                TrayCommand::Quit,
            ]
        );
    }

    #[test]
    fn activate_sends_open_settings() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut handle = handle_with(tx);

        handle.activate(10, 20);

        assert_eq!(rx.try_recv(), Ok(TrayCommand::OpenSettings));
    }

    #[test]
    fn zero_capacity_channel_does_not_block_callbacks() {
        use std::time::Duration;

        // A zero-capacity channel makes every `try_send` return `Full` unless
        // a receiver is parked. The callback thread must still finish.
        let (tx, rx) = crossbeam_channel::bounded::<TrayCommand>(0);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut handle = handle_with(tx);
            handle.activate(0, 0);
            let menu = handle.menu();
            for item in menu {
                if let MenuItem::Standard(item) = item {
                    (item.activate)(&mut handle);
                }
            }
            done_tx.send(()).expect("test receiver dropped");
        });

        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("tray callback blocked on a full channel");
        worker.join().expect("tray callback thread panicked");
        assert!(rx.try_recv().is_err(), "dropped command was queued");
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

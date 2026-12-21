// SPDX-License-Identifier: GPL-3.0-or-later

//! Translation of local UI actions into asynchronous daemon IPC requests.

use std::sync::atomic::{AtomicU64, Ordering};

use vrc_core::config::Config;
use vrc_ipc::{ClientRequest, DaemonCommand};
use vrc_ui::UiAction;

/// Monotonic request-ID allocator for one GUI session.
#[derive(Debug)]
pub struct RequestIds {
    next: AtomicU64,
}

impl RequestIds {
    pub fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
        }
    }

    pub fn next(&self) -> u64 {
        self.next.fetch_add(1, Ordering::SeqCst)
    }
}

impl Default for RequestIds {
    fn default() -> Self {
        Self::new()
    }
}

/// What kind of response a request expects.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum RequestKind {
    Simple,
    Save { config: Config },
}

/// Result of interpreting one UI action.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum TranslatedAction {
    Request {
        request_id: u64,
        request: ClientRequest,
        kind: RequestKind,
    },
    Reconnect,
    LocalClose,
    Ignored,
}

/// Convert one UI action. Closing is local to the window and never produces an
/// IPC request; Start/Stop/etc. allocate a request ID and command frame.
pub fn translate_action(action: UiAction, ids: &RequestIds) -> TranslatedAction {
    let (command, kind) = match action {
        UiAction::Close => return TranslatedAction::LocalClose,
        UiAction::Reconnect => return TranslatedAction::Reconnect,
        UiAction::Start => (DaemonCommand::Start, RequestKind::Simple),
        UiAction::Stop => (DaemonCommand::Stop, RequestKind::Simple),
        UiAction::SaveConfig(config) => (
            DaemonCommand::SaveConfig {
                config: config.clone(),
            },
            RequestKind::Save { config },
        ),
        UiAction::CheckUpdate => (DaemonCommand::CheckUpdate, RequestKind::Simple),
        UiAction::ApplyUpdate => (DaemonCommand::ApplyUpdate, RequestKind::Simple),
        UiAction::OpenFolder => (DaemonCommand::OpenFolder, RequestKind::Simple),
    };
    let request_id = ids.next();
    TranslatedAction::Request {
        request_id,
        request: ClientRequest::Command {
            request_id,
            command,
        },
        kind,
    }
}

impl PartialEq for RequestIds {
    fn eq(&self, other: &Self) -> bool {
        self.next.load(Ordering::SeqCst) == other.next.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_is_local_and_does_not_allocate_a_request_id() {
        let ids = RequestIds::new();
        assert_eq!(
            translate_action(UiAction::Close, &ids),
            TranslatedAction::LocalClose
        );
        assert_eq!(ids.next(), 1);
    }

    #[test]
    fn reconnect_is_a_local_control_action() {
        let ids = RequestIds::new();
        assert_eq!(
            translate_action(UiAction::Reconnect, &ids),
            TranslatedAction::Reconnect
        );
        assert_eq!(ids.next(), 1);
    }
}

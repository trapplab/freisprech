//! Global shortcuts via the XDG GlobalShortcuts portal (Wayland).
//!
//! The portal owns the actual key bindings: the user confirms them once, and can change
//! them later in the desktop's shortcut settings.

use std::pin::Pin;

use anyhow::{Context as _, Result};
use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
use ashpd::desktop::{CreateSessionOptions, Session};
use tokio_stream::{Stream, StreamExt};

use super::HotkeyEvent;

const DICTATION: &str = "toggle-dictation";
const READ_ALOUD: &str = "read-aloud";

pub struct Shortcut {
    _portal: GlobalShortcuts,
    _session: Session<GlobalShortcuts>,
    events: Pin<Box<dyn Stream<Item = HotkeyEvent> + Send>>,
    read_aloud: bool,
}

impl Shortcut {
    /// Registers the shortcuts. The first time, the desktop asks the user to confirm.
    pub async fn bind() -> Result<Self> {
        let portal = GlobalShortcuts::new()
            .await
            .context("GlobalShortcuts portal not available")?;
        let session = portal.create_session(CreateSessionOptions::default()).await?;

        // Subscribe before binding so no activation is missed.
        let pressed = portal.receive_activated().await?;
        let released = portal.receive_deactivated().await?;

        // A session can bind only once, so both together.
        let shortcuts = [
            NewShortcut::new(DICTATION, "Start/stop dictation").preferred_trigger("CTRL+ALT+d"),
            NewShortcut::new(READ_ALOUD, "Read selected text aloud/stop reading")
                .preferred_trigger("CTRL+ALT+f"),
        ];
        let bound = portal
            .bind_shortcuts(&session, &shortcuts, None, BindShortcutsOptions::default())
            .await?
            .response()
            .context("Shortcut was not confirmed")?;
        for s in bound.shortcuts() {
            tracing::info!(id = s.id(), trigger = s.trigger_description(), "Shortcut active");
        }
        let read_aloud = bound.shortcuts().iter().any(|s| s.id() == READ_ALOUD);

        let pressed = pressed.filter_map(|a| match a.shortcut_id() {
            DICTATION => Some(HotkeyEvent::Pressed),
            READ_ALOUD => Some(HotkeyEvent::ReadAloud),
            _ => None,
        });
        let released = released
            .filter(|d| d.shortcut_id() == DICTATION)
            .map(|_| HotkeyEvent::Released);

        Ok(Self {
            _portal: portal,
            _session: session,
            events: Box::pin(pressed.merge(released)),
            read_aloud,
        })
    }

    pub fn has_read_aloud(&self) -> bool {
        self.read_aloud
    }

    pub async fn next(&mut self) -> Option<HotkeyEvent> {
        self.events.next().await
    }
}

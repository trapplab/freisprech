//! Global shortcuts on X11: passive grabs of Ctrl+Alt+D and Ctrl+Alt+F on the root window.
//! They are fixed, and fail if another application already grabbed the same keys.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use tokio::sync::mpsc;
use x11rb::connection::Connection as _;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, KeyButMask, Keycode, ModMask, Window};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::HotkeyEvent;
use crate::x11::{self, KeyboardMapping};

const KEYSYM_D: u32 = 0x64;
const KEYSYM_F: u32 = 0x66;
/// How long to wait for Ctrl and Alt to be let go after D before reporting the release anyway.
const MODIFIER_TIMEOUT: Duration = Duration::from_secs(10);
const MODIFIER_POLL: Duration = Duration::from_millis(20);

pub struct Shortcut {
    events: mpsc::UnboundedReceiver<HotkeyEvent>,
    read_aloud: bool,
}

impl Shortcut {
    pub fn bind() -> Result<Self> {
        let (conn, root) = x11::connect()?;

        // Otherwise a held key repeats as release + press pairs.
        conn.xkb_use_extension(1, 0)?.reply()?;
        let repeat = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
        conn.xkb_per_client_flags(
            xkb::ID::USE_CORE_KBD.into(),
            repeat,
            repeat,
            0u32.into(),
            0u32.into(),
            0u32.into(),
        )?
        .reply()?;

        let mapping = KeyboardMapping::get(&conn)?;
        let dictation = mapping
            .keycode_of(KEYSYM_D)
            .context("The keyboard layout has no D key")?;
        grab(&conn, root, dictation).context("Ctrl+Alt+D is already taken by another application")?;
        // Dictation works without this one.
        let read_aloud = mapping.keycode_of(KEYSYM_F).filter(|&key| {
            grab(&conn, root, key)
                .inspect_err(|err| tracing::warn!("No Ctrl+Alt+F for reading aloud: {err:#}"))
                .is_ok()
        });
        tracing::info!(read_aloud = read_aloud.is_some(), "Shortcuts active (X11 key grab)");

        let (tx, rx) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("x11-shortcut".into())
            .spawn(move || {
                if let Err(err) = listen(&conn, root, dictation, read_aloud, &tx) {
                    tracing::error!("X11 shortcut stopped: {err:#}");
                }
            })?;
        Ok(Self { events: rx, read_aloud: read_aloud.is_some() })
    }

    pub fn has_read_aloud(&self) -> bool {
        self.read_aloud
    }

    pub async fn next(&mut self) -> Option<HotkeyEvent> {
        self.events.recv().await
    }
}

fn grab(conn: &RustConnection, root: Window, key: Keycode) -> Result<()> {
    // A grab only matches its exact modifiers, so also grab with Caps Lock and Num Lock on.
    let modifiers = ModMask::CONTROL | ModMask::M1;
    for locks in [ModMask::from(0u16), ModMask::LOCK, ModMask::M2, ModMask::LOCK | ModMask::M2] {
        conn.grab_key(true, root, modifiers | locks, key, GrabMode::ASYNC, GrabMode::ASYNC)?
            .check()?;
    }
    Ok(())
}

/// Forwards presses (and for `dictation` releases) of the grabbed keys until the receiver
/// is gone.
fn listen(
    conn: &RustConnection,
    root: Window,
    dictation: Keycode,
    read_aloud: Option<Keycode>,
    tx: &mpsc::UnboundedSender<HotkeyEvent>,
) -> Result<()> {
    // The key that is held: its repeated presses don't count.
    let mut down = None;
    loop {
        let event = match conn.wait_for_event()? {
            Event::KeyPress(e) if down != Some(e.detail) => {
                down = Some(e.detail);
                if e.detail == dictation {
                    HotkeyEvent::Pressed
                } else if Some(e.detail) == read_aloud {
                    HotkeyEvent::ReadAloud
                } else {
                    continue;
                }
            }
            Event::KeyRelease(e) => {
                if down == Some(e.detail) {
                    down = None;
                }
                if e.detail != dictation {
                    continue;
                }
                wait_for_modifiers_up(conn, root)?;
                HotkeyEvent::Released
            }
            _ => continue,
        };
        if tx.send(event).is_err() {
            return Ok(());
        }
    }
}

/// D usually comes up before Ctrl and Alt; typing while they are held makes shortcuts.
fn wait_for_modifiers_up(conn: &RustConnection, root: Window) -> Result<()> {
    let held = u16::from(KeyButMask::CONTROL | KeyButMask::MOD1);
    let deadline = Instant::now() + MODIFIER_TIMEOUT;
    while Instant::now() < deadline {
        let mask = u16::from(conn.query_pointer(root)?.reply()?.mask);
        if mask & held == 0 {
            break;
        }
        std::thread::sleep(MODIFIER_POLL);
    }
    Ok(())
}

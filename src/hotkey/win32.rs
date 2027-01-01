//! Global shortcuts via `RegisterHotKey` on a dedicated message-loop thread.

use std::time::Duration;

use anyhow::{anyhow, Result};
use tokio::sync::{mpsc, oneshot};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_CONTROL, VK_MENU,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

use super::HotkeyEvent;

const DICTATION: i32 = 1;
const READ_ALOUD: i32 = 2;

pub struct Shortcut {
    events: mpsc::UnboundedReceiver<HotkeyEvent>,
    read_aloud: bool,
}

impl Shortcut {
    pub async fn bind() -> Result<Self> {
        let (tx, events) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = oneshot::channel();
        std::thread::Builder::new()
            .name("hotkey".into())
            .spawn(move || message_loop(tx, ready_tx))?;
        let read_aloud = ready_rx
            .await?
            .map_err(|_| anyhow!("Ctrl+Alt+D is already taken by another program"))?;
        tracing::info!(trigger = "Ctrl+Alt+D", "Shortcut active");
        if read_aloud {
            tracing::info!(trigger = "Ctrl+Alt+F", "Shortcut active");
        } else {
            tracing::warn!("Ctrl+Alt+F is already taken by another program");
        }
        Ok(Self { events, read_aloud })
    }

    pub fn has_read_aloud(&self) -> bool {
        self.read_aloud
    }

    pub async fn next(&mut self) -> Option<HotkeyEvent> {
        self.events.recv().await
    }
}

/// WM_HOTKEY goes to the queue of the registering thread, so that thread must pump messages.
/// `ready` receives whether the shortcut for reading aloud works, or an error if not even
/// the one for dictation does.
fn message_loop(tx: mpsc::UnboundedSender<HotkeyEvent>, ready: oneshot::Sender<Result<bool, ()>>) {
    // SAFETY: plain Win32 calls; `msg` is a valid out-pointer for GetMessageW.
    unsafe {
        let modifiers = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let register = |id, key| {
            RegisterHotKey(std::ptr::null_mut(), id, modifiers, u32::from(key)) != 0
        };
        if !register(DICTATION, b'D') {
            let _ = ready.send(Err(()));
            return;
        }
        let _ = ready.send(Ok(register(READ_ALOUD, b'F')));

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.message != WM_HOTKEY {
                continue;
            }
            if msg.wParam == READ_ALOUD as usize {
                if tx.send(HotkeyEvent::ReadAloud).is_err() {
                    return;
                }
                continue;
            }
            if tx.send(HotkeyEvent::Pressed).is_err() {
                return;
            }
            // Hotkeys have no key-up message: poll until Ctrl and Alt are released.
            while key_down(VK_CONTROL) || key_down(VK_MENU) {
                std::thread::sleep(Duration::from_millis(10));
            }
            if tx.send(HotkeyEvent::Released).is_err() {
                return;
            }
        }
    }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: GetAsyncKeyState has no preconditions.
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

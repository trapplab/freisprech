//! Typing via `SendInput` with `KEYEVENTF_UNICODE`: no keyboard layout involved,
//! so umlauts, symbols and emoji arrive as they are.

use anyhow::{bail, Result};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LASTINPUTINFO, VK_BACK,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// Input this long after our own last keystroke counts as the user's: ours may reach
/// the input queue a little after `SendInput` returns.
const OWN_INPUT_SLACK_MS: u32 = 200;
/// Input this recent when our shortcut is reported is taken to be the shortcut itself.
const SHORTCUT_SLACK_MS: u32 = 300;

#[derive(Default)]
pub struct Typer {
    /// Foreground window (as an address) and tick count when we last typed.
    last: Option<(usize, u32)>,
    /// The user typed, clicked or switched windows during this dictation.
    touched: bool,
}

impl Typer {
    pub async fn connect() -> Result<Self> {
        Ok(Self::default())
    }

    /// Most characters one revision may delete.
    pub fn max_delete(&self) -> usize {
        crate::revise::MAX_DELETE
    }

    /// Starts a dictation: earlier input no longer matters.
    pub async fn begin(&mut self) -> Result<()> {
        self.last = None;
        self.touched = false;
        Ok(())
    }

    /// Always `true`: `KEYEVENTF_UNICODE` reaches every character.
    pub async fn type_text(&mut self, text: &str) -> Result<bool> {
        let inputs: Vec<INPUT> = text
            .encode_utf16()
            .flat_map(|unit| [key(0, unit, KEYEVENTF_UNICODE), key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)])
            .collect();
        self.send(&inputs)?;
        Ok(true)
    }

    /// Presses Backspace `count` times.
    pub async fn backspace(&mut self, count: usize) -> Result<()> {
        let inputs: Vec<INPUT> = (0..count)
            .flat_map(|_| [key(VK_BACK, 0, 0), key(VK_BACK, 0, KEYEVENTF_KEYUP)])
            .collect();
        self.send(&inputs)
    }

    /// Whether the foreground window is still the one we typed into, and the user has
    /// pressed no key and moved no mouse since.
    pub fn untouched(&self) -> bool {
        !self.touched && self.quiet()
    }

    /// Same foreground window, and no input since our own.
    fn quiet(&self) -> bool {
        let Some((window, typed_at)) = self.last else {
            return false;
        };
        let Some(input) = last_input() else {
            return false;
        };
        foreground() == window && after(input, typed_at) <= OWN_INPUT_SLACK_MS as i32
    }

    /// Notes user input between keystrokes. Very recent input is left alone: it may be
    /// our shortcut, which [`accept_input`](Self::accept_input) handles.
    pub fn observe(&mut self) {
        let Some((window, _)) = self.last else { return };
        if foreground() != window {
            self.touched = true;
        } else if !self.quiet() {
            // SAFETY: no preconditions.
            let now = unsafe { GetTickCount() };
            if last_input().is_some_and(|input| after(now, input) > SHORTCUT_SLACK_MS as i32) {
                self.touched = true;
            }
        }
    }

    /// Called on our shortcut's key events: input from just now is the shortcut, not a
    /// change to the text. Older input still counts.
    pub fn accept_input(&mut self) {
        self.observe();
        let Some((window, _)) = self.last else { return };
        if self.touched || self.quiet() {
            return;
        }
        // SAFETY: no preconditions.
        let now = unsafe { GetTickCount() };
        if last_input().is_some_and(|input| after(now, input) <= SHORTCUT_SLACK_MS as i32) {
            self.last = Some((window, now));
        } else {
            self.touched = true;
        }
    }

    fn send(&mut self, inputs: &[INPUT]) -> Result<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        // SAFETY: `inputs` is a valid array of INPUT structs of the given length.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent as usize != inputs.len() {
            // UIPI: windows of elevated (admin) processes reject input from normal ones.
            bail!("SendInput was blocked (target window running with admin rights?)");
        }
        // SAFETY: no preconditions.
        self.last = Some((foreground(), unsafe { GetTickCount() }));
        Ok(())
    }
}

/// Milliseconds from `earlier` to `later`, negative if `later` is before it.
fn after(later: u32, earlier: u32) -> i32 {
    later.wrapping_sub(earlier) as i32
}

/// Tick count of the last key or mouse input in this session.
fn last_input() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a valid LASTINPUTINFO with `cbSize` set.
    (unsafe { GetLastInputInfo(&mut info) } != 0).then_some(info.dwTime)
}

fn foreground() -> usize {
    // SAFETY: no preconditions.
    unsafe { GetForegroundWindow() as usize }
}

fn key(vk: u16, unit: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

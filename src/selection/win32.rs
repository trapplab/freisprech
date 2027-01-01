//! Windows has no selection that others can read, so the application is asked to copy it
//! (Ctrl+Insert), and the clipboard gets its previous content back.
//!
//! Ctrl+Insert and not Ctrl+C: without a selection, Ctrl+C would interrupt the program
//! running in a terminal.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VK_CONTROL, VK_INSERT, VK_MENU,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE,
};

use super::TIMEOUT;

const CF_UNICODETEXT: u32 = 13;
const KEY_F: u16 = b'F' as u16;
const POLL: Duration = Duration::from_millis(10);

pub fn text() -> Result<String> {
    // Held shortcut keys would turn Ctrl+Insert into another shortcut.
    if !wait_for(|| ![VK_CONTROL, VK_MENU, KEY_F].into_iter().any(key_down)) {
        bail!("The shortcut keys are still held down");
    }
    let window = Window::new()?;
    let saved = Clipboard::open(&window)?.save();
    // SAFETY: no preconditions.
    let before = unsafe { GetClipboardSequenceNumber() };
    send_copy()?;
    // Unchanged: nothing is selected, or the application doesn't copy on Ctrl+Insert.
    if !wait_for(|| unsafe { GetClipboardSequenceNumber() } != before) {
        return Ok(String::new());
    }
    let clipboard = Clipboard::open(&window)?;
    let text = clipboard.text();
    clipboard.restore(&saved);
    Ok(text)
}

/// `false` if it took too long.
fn wait_for(done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(POLL);
    }
    true
}

fn key_down(vk: u16) -> bool {
    // SAFETY: GetAsyncKeyState has no preconditions.
    unsafe { GetAsyncKeyState(i32::from(vk)) as u16 & 0x8000 != 0 }
}

fn send_copy() -> Result<()> {
    let inputs = [
        key(VK_CONTROL, 0),
        key(VK_INSERT, KEYEVENTF_EXTENDEDKEY),
        key(VK_INSERT, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    // SAFETY: `inputs` is a valid array of INPUT structs of the given length.
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent as usize != inputs.len() {
        bail!("SendInput was blocked (window running with admin rights?)");
    }
    Ok(())
}

fn key(vk: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// An invisible window: only the clipboard's owner may put data on it.
struct Window(HWND);

impl Window {
    fn new() -> Result<Self> {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: `class` is a null-terminated name of a system class; the rest is optional.
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if window.is_null() {
            bail!("Cannot create a window for the clipboard");
        }
        Ok(Self(window))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the window was created on this thread and is destroyed once.
        unsafe { DestroyWindow(self.0) };
    }
}

/// The open clipboard; closed on drop.
struct Clipboard;

impl Clipboard {
    /// Waits while another application has it open.
    fn open(window: &Window) -> Result<Self> {
        // SAFETY: the window is valid while borrowed.
        if !wait_for(|| unsafe { OpenClipboard(window.0) } != 0) {
            bail!("The clipboard is in use by another application");
        }
        Ok(Self)
    }

    fn text(&self) -> String {
        let bytes = self.data(CF_UNICODETEXT).unwrap_or_default();
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .take_while(|&unit| unit != 0)
            .collect();
        String::from_utf16_lossy(&units)
    }

    /// Everything on the clipboard that is plain memory. Windows derives the rest, e.g.
    /// bitmaps from CF_DIB.
    fn save(&self) -> Vec<(u32, Vec<u8>)> {
        let mut saved = Vec::new();
        let mut format = 0;
        loop {
            // SAFETY: the clipboard is open.
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                return saved;
            }
            if is_memory(format) {
                saved.extend(self.data(format).map(|data| (format, data)));
            }
        }
    }

    fn restore(&self, saved: &[(u32, Vec<u8>)]) {
        // SAFETY: the clipboard is open, and each block is written within its size. After
        // SetClipboardData succeeded, the block belongs to the system.
        unsafe {
            EmptyClipboard();
            for (format, data) in saved {
                let block = GlobalAlloc(GMEM_MOVEABLE, data.len());
                if block.is_null() {
                    continue;
                }
                let target = GlobalLock(block).cast::<u8>();
                if !target.is_null() {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
                    GlobalUnlock(block);
                }
                if target.is_null() || SetClipboardData(*format, block as HANDLE).is_null() {
                    GlobalFree(block);
                }
            }
        }
    }

    fn data(&self, format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open, and only formats backed by global memory are asked
        // for; the block is read within its size while locked.
        unsafe {
            let block = GetClipboardData(format);
            if block.is_null() {
                return None;
            }
            let source = GlobalLock(block).cast::<u8>();
            if source.is_null() {
                return None;
            }
            let data = std::slice::from_raw_parts(source, GlobalSize(block)).to_vec();
            GlobalUnlock(block);
            Some(data)
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: opened in `open`.
        unsafe { CloseClipboard() };
    }
}

/// Whether the format's data is a block of global memory, and not a GDI handle or
/// something only its owner understands.
fn is_memory(format: u32) -> bool {
    // CF_BITMAP, CF_METAFILEPICT, CF_PALETTE, CF_ENHMETAFILE, CF_OWNERDISPLAY … CF_DSPENHMETAFILE,
    // CF_PRIVATEFIRST … CF_GDIOBJLAST
    !matches!(format, 2 | 3 | 9 | 14 | 0x80..=0x8e | 0x200..=0x3ff)
}

//! Reads the text that is selected in whatever application the user works in.

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(windows)]
mod win32;

use std::time::Duration;

use anyhow::{Context, Result};

/// Longest wait for the other application to hand out its text.
const TIMEOUT: Duration = Duration::from_secs(2);
/// More than hours of speech; protects against an endless or binary selection.
#[cfg(target_os = "linux")]
const MAX_BYTES: usize = 1 << 20;

/// The selected text; empty if there is none.
pub async fn text() -> Result<String> {
    tokio::task::spawn_blocking(read).await?.context("Cannot read the selected text")
}

/// The primary selection: on Linux, selecting text is enough to offer it to others.
#[cfg(target_os = "linux")]
fn read() -> Result<String> {
    if !crate::x11::is_session() {
        if let Some(text) = wayland::text()? {
            return Ok(text);
        }
        // GNOME shares the selection with X11 applications instead.
        tracing::debug!("No data-control protocol, asking XWayland for the selection");
    }
    x11::text()
}

#[cfg(windows)]
fn read() -> Result<String> {
    win32::text()
}

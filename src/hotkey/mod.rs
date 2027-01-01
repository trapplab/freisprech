//! Global shortcuts: Ctrl+Alt+D starts and stops a dictation, Ctrl+Alt+F reads the selected
//! text aloud.

#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(windows)]
mod win32;
#[cfg(windows)]
use win32::Shortcut;

use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    /// The dictation shortcut.
    Pressed,
    /// All keys of the dictation shortcut are up again; typing is safe from here on.
    Released,
    /// The shortcut for reading aloud was pressed; its release is not reported.
    ReadAloud,
}

/// Wayland: via the GlobalShortcuts portal. X11: a key grab.
#[cfg(target_os = "linux")]
enum Shortcut {
    Portal(portal::Shortcut),
    X11(x11::Shortcut),
}

#[cfg(target_os = "linux")]
impl Shortcut {
    async fn bind() -> anyhow::Result<Self> {
        if crate::x11::is_session() {
            return Ok(Self::X11(x11::Shortcut::bind()?));
        }
        Ok(Self::Portal(portal::Shortcut::bind().await?))
    }

    fn has_read_aloud(&self) -> bool {
        match self {
            Self::Portal(shortcut) => shortcut.has_read_aloud(),
            Self::X11(shortcut) => shortcut.has_read_aloud(),
        }
    }

    async fn next(&mut self) -> Option<HotkeyEvent> {
        match self {
            Self::Portal(shortcut) => shortcut.next().await,
            Self::X11(shortcut) => shortcut.next().await,
        }
    }
}

/// What starts and stops dictations and reading aloud: the global shortcuts if the desktop
/// offers them, plus `--toggle` and `--speak` commands from other instances.
pub struct Hotkey {
    shortcut: Option<Shortcut>,
    commands: mpsc::UnboundedReceiver<HotkeyEvent>,
}

impl Hotkey {
    /// Binds the global shortcuts. Without them (e.g. GNOME before 48), dictations can
    /// still be toggled by a desktop shortcut running `freisprech --toggle`.
    pub async fn bind(commands: mpsc::UnboundedReceiver<HotkeyEvent>) -> Self {
        let shortcut = Shortcut::bind()
            .await
            .inspect_err(|err| tracing::warn!("No global shortcut: {err:#}"))
            .ok();
        Self { shortcut, commands }
    }

    pub fn has_shortcut(&self) -> bool {
        self.shortcut.is_some()
    }

    /// Whether the shortcut for reading aloud is bound too.
    pub fn has_read_aloud(&self) -> bool {
        self.shortcut.as_ref().is_some_and(Shortcut::has_read_aloud)
    }

    /// `None` once the global shortcut is lost. A toggle has no key release to report:
    /// the typed text then waits for the hold timeout.
    pub async fn next(&mut self) -> Option<HotkeyEvent> {
        let shortcut = async {
            match &mut self.shortcut {
                Some(shortcut) => shortcut.next().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            event = shortcut => event,
            Some(event) = self.commands.recv() => Some(event),
        }
    }
}

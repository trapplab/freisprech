//! Types text into whatever window currently has keyboard focus.

#[cfg(target_os = "linux")]
mod libei;
#[cfg(target_os = "linux")]
mod xtest;

#[cfg(windows)]
mod win32;
#[cfg(windows)]
pub use win32::Typer;

/// Wayland: via the RemoteDesktop portal and libei. X11: via XTEST.
#[cfg(target_os = "linux")]
pub enum Typer {
    Libei(libei::Typer),
    Xtest(xtest::Typer),
}

#[cfg(target_os = "linux")]
impl Typer {
    pub async fn connect() -> anyhow::Result<Self> {
        if crate::x11::is_session() {
            return Ok(Self::Xtest(xtest::Typer::connect()?));
        }
        Ok(Self::Libei(libei::Typer::connect().await?))
    }

    /// Returns `false` if a character could not be typed and was skipped.
    pub async fn type_text(&mut self, text: &str) -> anyhow::Result<bool> {
        match self {
            Self::Libei(typer) => typer.type_text(text).await,
            Self::Xtest(typer) => typer.type_text(text).await,
        }
    }

    /// Presses Backspace `count` times.
    pub async fn backspace(&mut self, count: usize) -> anyhow::Result<()> {
        match self {
            Self::Libei(typer) => typer.backspace(count).await,
            Self::Xtest(typer) => typer.backspace(count).await,
        }
    }

    /// Starts a dictation.
    pub async fn begin(&mut self) -> anyhow::Result<()> {
        match self {
            Self::Libei(typer) => typer.begin().await,
            Self::Xtest(typer) => {
                typer.begin();
                Ok(())
            }
        }
    }

    /// Whether nothing shows that the focus moved in this dictation (X11). Wayland
    /// doesn't tell clients about focus, so there it is always `true`.
    pub fn untouched(&self) -> bool {
        match self {
            Self::Libei(_) => true,
            Self::Xtest(typer) => typer.untouched(),
        }
    }

    /// Looks for focus changes between keystrokes (X11).
    pub fn observe(&mut self) {
        if let Self::Xtest(typer) = self {
            typer.observe();
        }
    }

    /// Input up to now was our own shortcut; only Windows tracks input.
    pub fn accept_input(&mut self) {}

    /// Most characters one revision may delete: less where the focus can't be watched.
    pub fn max_delete(&self) -> usize {
        match self {
            Self::Libei(_) => crate::revise::MAX_DELETE_UNOBSERVED,
            Self::Xtest(_) => crate::revise::MAX_DELETE,
        }
    }
}

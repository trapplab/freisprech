//! Reading the selected text aloud.

mod playback;
mod pokka;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use tokio::sync::mpsc;

use crate::language;
use crate::selection;

pub use pokka::{Voice, LICENSE, VOICES, VOICES_URL};

/// Limits the threads for speech synthesis. By default pokka keeps all cores busy, and then
/// gets less done as soon as other programs need some: speech comes with gaps. It can only
/// be told through the environment, so call this before other threads start.
pub fn limit_threads() {
    const THREADS: &str = "RAYON_NUM_THREADS";
    if std::env::var_os(THREADS).is_none() {
        std::env::set_var(THREADS, crate::asr::num_threads().to_string());
    }
}

/// Languages the voices speak, with their names for the settings.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("de", "German"),
    ("en", "English"),
    ("fr", "French"),
    ("es", "Spanish"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("cs", "Czech"),
    ("uk", "Ukrainian"),
    ("ru", "Russian"),
    ("ar", "Arabic"),
    ("fa", "Persian"),
    ("hi", "Hindi"),
    ("zh", "Chinese (Mandarin)"),
    ("ko", "Korean"),
];

#[derive(Debug)]
pub enum Event {
    /// The model is downloaded on first use; percent.
    Downloading(f64),
    Speaking,
    /// Everything was read, or the reading was stopped or failed.
    Finished(Result<()>),
}

/// A running reading; dropping it stops the speech. A download it started goes on.
pub struct Reading {
    pub id: u64,
    stop: Arc<AtomicBool>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Reading {
    /// Starts reading the selected text. `language`: a code or [`language::DETECT`].
    /// `voice`: the preferred voice, used for texts in its language. Events are sent with
    /// `id`, also after the reading was dropped.
    pub fn start(
        id: u64,
        language: String,
        voice: Option<String>,
        events: mpsc::UnboundedSender<(u64, Event)>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        tokio::spawn(async move {
            let on_event = {
                let events = events.clone();
                move |event| drop(events.send((id, event)))
            };
            let result = async {
                let text = selection::text().await?;
                if text.trim().is_empty() {
                    bail!("No text is selected");
                }
                speak(text, &language, voice.as_deref(), stopped, on_event).await
            }
            .await;
            let _ = events.send((id, Event::Finished(result)));
        });
        Self { id, stop }
    }
}

/// Reads `text` aloud and returns when it was heard or `stop` is set.
pub async fn speak(
    text: String,
    language: &str,
    voice: Option<&str>,
    stop: Arc<AtomicBool>,
    on_event: impl Fn(Event),
) -> Result<()> {
    let language = match language {
        language::DETECT => detect(&text, language::system_locale().as_deref()),
        code => code,
    };
    let voice = find_voice(language, voice).with_context(|| {
        format!("There is no voice for the language \"{language}\": choose one in the settings")
    })?;
    tracing::info!(language, voice = voice.id, characters = text.chars().count(), "Reading aloud");
    let dir = pokka::download(voice, |percent| on_event(Event::Downloading(percent))).await?;
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    on_event(Event::Speaking);
    // The model is loaded every time, so it doesn't occupy memory in between.
    tokio::task::spawn_blocking(move || pokka::Speaker::load(&dir)?.speak(&text, voice, &stop))
        .await?
}

/// The voice for texts in `language`: the preferred one if it speaks it, else the default.
pub fn find_voice(language: &str, preferred: Option<&str>) -> Option<&'static Voice> {
    let mut voices = VOICES.iter().filter(|v| v.language == language);
    voices
        .clone()
        .find(|v| Some(v.id) == preferred)
        .or_else(|| voices.next())
}

/// The language of `text`. A few words can be too little to tell: then the system language
/// if there is a voice for it, else English.
fn detect(text: &str, system_locale: Option<&str>) -> &'static str {
    pokka_core::language::detect(text).unwrap_or_else(|| {
        system_locale
            .and_then(|locale| locale.split(['.', '@', '_', '-']).next())
            .and_then(|code| find_voice(code, None))
            .map_or("en", |voice| voice.language)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unclear_text_is_read_in_the_system_language() {
        assert_eq!(detect("Guten Morgen, wie geht es dir?", Some("en_US.UTF-8")), "de");
        assert_eq!(detect("1234", Some("de_DE.UTF-8")), "de");
        assert_eq!(detect("1234", Some("fi_FI.UTF-8")), "en");
        assert_eq!(detect("1234", None), "en");
    }

    #[test]
    fn the_preferred_voice_only_reads_its_language() {
        let id = |language, preferred| find_voice(language, preferred).map(|v| v.id);
        assert_eq!(id("en", Some("en-gb-m")), Some("en-gb-m"));
        assert_eq!(id("de", Some("en-gb-m")), Some("de"));
        assert_eq!(id("en", Some("future-voice")), Some("en-us-f"));
        assert_eq!(id("ja", None), None);
    }

    #[test]
    fn every_language_has_a_voice() {
        for (code, _) in LANGUAGES {
            assert!(find_voice(code, None).is_some(), "{code}");
        }
        for voice in VOICES {
            assert!(LANGUAGES.iter().any(|(code, _)| *code == voice.language), "{}", voice.id);
        }
    }
}

//! Speech recognition via tinyasr (`vendor/tinyasr`): small models for a few languages
//! each. The language setting decides which one is loaded, and a dictation recognizes
//! exactly that language.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;
use tinyasr::{Event, Files, Models, Options, Session, Word};

use super::worker::{num_threads, to_f32, Audio, AudioReceiver, Dictation, TextSender};
use super::AsrEvent;
use crate::download::{download_missing, model_dir, ModelFile};
use crate::language;

/// A model and the languages it is used for.
#[derive(Debug, PartialEq, Eq)]
pub struct Pack {
    /// Directory below `~/.freisprech/tinyasr/`; a new model version gets a new one.
    dir: &'static str,
    /// Codes as the model file names them.
    languages: &'static [&'static str],
    model: ModelFile,
}

/// Files of TelegramMessenger/TinyASR (Apache-2.0), pinned to a Hugging Face commit.
macro_rules! file {
    ($name:literal, $size:literal, $sha256:literal) => {
        ModelFile {
            name: $name,
            url: concat!(
                "https://huggingface.co/TelegramMessenger/TinyASR/resolve/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models/",
                $name
            ),
            size: $size,
            sha256: $sha256,
        }
    };
}

const SILERO_VAD: ModelFile = file!(
    "silero_vad.onnx.gz",
    1_936_861,
    "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13"
);

const PACKS: &[Pack] = &[
    Pack {
        dir: "en-ru-uk-v1",
        languages: &["en", "ru", "uk"],
        model: file!(
            "en-ru-uk.tzf.gz",
            33_400_935,
            "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53"
        ),
    },
    Pack {
        dir: "fr-de-v1",
        languages: &["fr", "de"],
        model: file!(
            "fr-de.tzf.gz",
            32_274_593,
            "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226"
        ),
    },
    // Has English too, which the first pack covers.
    Pack {
        dir: "en-es-it-pt-v1",
        languages: &["es", "it", "pt"],
        model: file!(
            "en-es-it-pt.tzf.gz",
            32_201_841,
            "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20"
        ),
    },
    // Has two kinds of Norwegian too, which the settings don't offer.
    Pack {
        dir: "nl-sv-no-da-is-af-v1",
        languages: &["nl", "sv", "da", "is", "af"],
        model: file!(
            "nl-sv-no-da-is-af.tzf.gz",
            38_278_216,
            "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234"
        ),
    },
    Pack {
        dir: "pl-cs-sk-v1",
        languages: &["pl", "cs", "sk"],
        model: file!(
            "pl-cs-sk.tzf.gz",
            31_813_763,
            "66ecf9a7b787e9dc77e8b1eb56357e38f309101ea8c531825b34961f8da891fd"
        ),
    },
    Pack {
        dir: "tr-az-v1",
        languages: &["tr", "az"],
        model: file!(
            "tr-az.tzf.gz",
            31_313_496,
            "8c24de3262e4615cb0734a32be7ebf9e48eaddf60d9a9bfd4f95d16bb0691a78"
        ),
    },
];

/// The pack for a language setting, and the language's code in it.
pub fn find(setting: &str) -> Result<(&'static Pack, &'static str)> {
    let locale = match setting {
        language::DETECT => bail!("TinyASR can't detect the language: choose one"),
        language::SYSTEM => language::system_locale()
            .context("The system language is unknown: choose a language for TinyASR")?,
        code => code.to_owned(),
    };
    find_locale(&locale)
        .with_context(|| format!("TinyASR has no model for {locale}: choose another language"))
}

/// `de_DE.UTF-8`, `de-AT` or `de` -> `de`.
fn find_locale(locale: &str) -> Option<(&'static Pack, &'static str)> {
    let code = locale.split(['.', '@', '_', '-']).next()?.to_ascii_lowercase();
    PACKS.iter().find_map(|pack| {
        let language = pack.languages.iter().find(|l| **l == code)?;
        Some((pack, *language))
    })
}

/// A loaded pack.
pub struct Engine(Arc<Models>);

impl Engine {
    /// Downloads the pack on first use (reporting progress in percent) and loads it.
    pub async fn load(pack: &'static Pack, on_progress: impl FnMut(f64) + Send + 'static) -> Result<Self> {
        let dir = model_dir("tinyasr", pack.dir)?;
        download_missing(&dir, &[&pack.model, &SILERO_VAD], on_progress).await?;
        let models = tokio::task::spawn_blocking(move || {
            let asr = unzip(&dir.join(pack.model.name))?;
            let vad = unzip(&dir.join(SILERO_VAD.name))?;
            let mut models = Models::load(Files { asr: &asr, vad: &vad })
                .map_err(|err| anyhow!("Failed to load the model: {err}"))?;
            models.set_threads(num_threads());
            anyhow::Ok(models)
        })
        .await??;
        Ok(Self(Arc::new(models)))
    }

    /// Starts the worker thread that recognizes the audio. `language`: a code from
    /// [`find`]. `partials`: also send the sentence in progress.
    pub fn start_dictation(&self, language: String, partials: bool) -> Result<Dictation> {
        let models = self.0.clone();
        Dictation::spawn("tinyasr", move |audio, text| {
            if let Err(err) = recognize(&models, &language, partials, audio, text) {
                tracing::error!("TinyASR: {err}");
            }
        })
    }
}

fn unzip(path: &Path) -> Result<Vec<u8>> {
    let failed = || format!("Cannot read {}", path.display());
    let mut data = Vec::new();
    GzDecoder::new(File::open(path).with_context(failed)?)
        .read_to_end(&mut data)
        .with_context(failed)?;
    Ok(data)
}

fn recognize(
    models: &Models,
    language: &str,
    partials: bool,
    audio: AudioReceiver,
    text: TextSender,
) -> Result<(), String> {
    // The same final text for about half the CPU time.
    let options = Options { low_cpu: true, ..Options::default() };
    let mut session = Session::new(models, language, options)?;
    let mut phrase = Phrase::new(partials);
    let mut emit = |events: Vec<Event>| {
        for event in events.into_iter().filter_map(|event| phrase.handle(event)) {
            let _ = text.send(event);
        }
    };
    while let Ok(Audio::Samples(samples)) = audio.recv() {
        emit(session.push(&to_f32(&samples)));
    }
    emit(session.finish());
    Ok(())
}

/// Turns tinyasr's events into ours. tinyasr finishes a sentence only when the next one
/// has begun, and its partials then hold both. But [`AsrEvent::Final`] ends everything
/// shown before it: words of the next sentence would be deleted and typed again, or typed
/// twice where deleting isn't possible. So partials stop at the end of a sentence, and if
/// more words were shown than the finished sentence has, it waits for the rest.
struct Phrase {
    partials: bool,
    /// Finished sentences that wait for the rest of what was shown.
    head: String,
    /// Most words a partial of this phrase had.
    shown: usize,
}

impl Phrase {
    fn new(partials: bool) -> Self {
        Self {
            partials,
            head: String::new(),
            shown: 0,
        }
    }

    fn handle(&mut self, event: Event) -> Option<AsrEvent> {
        match event {
            Event::Commit(words) => {
                append(&mut self.head, &words);
                (self.head.split_whitespace().count() >= self.shown).then(|| self.end())
            }
            Event::Partial { open, tail } => {
                let words: Vec<Word> = open.into_iter().chain(tail).collect();
                if words.is_empty() {
                    // Nothing is in progress any more. Sent even when nothing was
                    // finished: partials typed for noise are removed again.
                    return (self.shown > 0 || !self.head.is_empty()).then(|| self.end());
                }
                if !self.partials {
                    return None;
                }
                let end = words
                    .iter()
                    .position(|w| w.text.ends_with(['.', '?', '!', '…']))
                    .map_or(words.len(), |i| i + 1);
                let mut text = self.head.clone();
                append(&mut text, &words[..end]);
                self.shown = self.shown.max(text.split_whitespace().count());
                Some(AsrEvent::Partial(text))
            }
            // Paragraphs (no such model is loaded) and diagnostics.
            Event::Replace(_) | Event::Eou { .. } => None,
        }
    }

    fn end(&mut self) -> AsrEvent {
        self.shown = 0;
        AsrEvent::Final(std::mem::take(&mut self.head))
    }
}

fn append(text: &mut String, words: &[Word]) {
    for word in words {
        if !word.join && !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<Word> {
        text.split_whitespace()
            .map(|w| Word { text: w.into(), start: 0.0, end: 0.0, join: false })
            .collect()
    }

    fn partial(open: &str, tail: &str) -> Event {
        Event::Partial { open: words(open), tail: words(tail) }
    }

    fn commit(text: &str) -> Event {
        Event::Commit(words(text))
    }

    fn run(partials: bool, events: Vec<Event>) -> Vec<AsrEvent> {
        let mut phrase = Phrase::new(partials);
        events.into_iter().filter_map(|e| phrase.handle(e)).collect()
    }

    fn shown(text: &str) -> AsrEvent {
        AsrEvent::Partial(text.into())
    }

    fn done(text: &str) -> AsrEvent {
        AsrEvent::Final(text.into())
    }

    #[test]
    fn the_next_sentence_is_shown_only_after_the_finished_one() {
        assert_eq!(
            run(
                true,
                vec![
                    partial("Ask not for", "you"),
                    partial("Ask not for you. Ask", "what"),
                    commit("Ask not for you."),
                    partial("Ask what", ""),
                    commit("Ask what."),
                    partial("", ""),
                ]
            ),
            [
                shown("Ask not for you"),
                shown("Ask not for you."),
                done("Ask not for you."),
                shown("Ask what"),
                done("Ask what."),
            ]
        );
    }

    #[test]
    fn a_sentence_end_inside_the_shown_words_keeps_the_phrase_open() {
        assert_eq!(
            run(
                true,
                vec![
                    partial("one two three four", ""),
                    commit("One two."),
                    partial("Three four five", ""),
                    commit("Three four five."),
                    partial("", ""),
                ]
            ),
            [
                shown("one two three four"),
                shown("One two. Three four five"),
                done("One two. Three four five."),
            ]
        );
    }

    #[test]
    fn a_shorter_final_ends_the_phrase_once_nothing_is_open() {
        assert_eq!(
            run(true, vec![partial("one two three", ""), commit("One two."), partial("", "")]),
            [shown("one two three"), done("One two.")]
        );
    }

    #[test]
    fn withdrawn_words_are_removed() {
        assert_eq!(
            run(true, vec![partial("", ""), partial("", "uh huh"), partial("", "")]),
            [shown("uh huh"), done("")]
        );
    }

    #[test]
    fn without_partials_each_sentence_is_sent_when_finished() {
        assert_eq!(
            run(
                false,
                vec![partial("One two. Three", ""), commit("One two."), partial("Three", ""), commit("Three."), partial("", "")]
            ),
            [done("One two."), done("Three.")]
        );
    }

    #[test]
    fn languages_are_found_by_locale() {
        let find = |locale| find_locale(locale).map(|(pack, language)| (pack.dir, language));
        assert_eq!(find("de_DE.UTF-8"), Some(("fr-de-v1", "de")));
        assert_eq!(find("en-GB"), Some(("en-ru-uk-v1", "en")));
        assert_eq!(find("pt"), Some(("en-es-it-pt-v1", "pt")));
        assert_eq!(find("fi_FI"), None);
        assert_eq!(find("C.UTF-8"), None);
    }

    #[test]
    fn detecting_the_language_is_refused() {
        assert!(super::find(language::DETECT).is_err());
    }
}

//! Speech recognition. Three backends: Foundry Local (Nemotron), sherpa-onnx (Parakeet
//! Ultra, which recognizes each phrase after a pause, and Nemotron) and tinyasr (TinyASR,
//! which revises each sentence until it is finished). Nemotron streams text while you
//! speak on both.

mod download;
mod foundry;
mod sherpa;
mod tinyasr;
mod worker;

use std::fmt;
use std::io::{IsTerminal, Write};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::language;

/// PCM format the engines expect.
pub const SAMPLE_RATE: u32 = 16_000;

/// The runtime that runs a [`Model`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Foundry,
    Sherpa,
    TinyAsr,
}

impl Backend {
    pub const ALL: &[Backend] = &[Backend::Foundry, Backend::Sherpa, Backend::TinyAsr];

    /// The models this backend offers, in the order the settings list them.
    pub fn models(self) -> impl Iterator<Item = Model> {
        Model::ALL.iter().copied().filter(move |m| m.backend() == self)
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Backend::Foundry => "Foundry Local",
            Backend::Sherpa => "sherpa-onnx",
            Backend::TinyAsr => "tinyasr",
        })
    }
}

/// The speech model, chosen in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Model {
    /// NVIDIA Nemotron 3.5 streaming via Foundry Local
    #[default]
    Nemotron,
    /// Moondream Parakeet Ultra via sherpa-onnx
    ParakeetUltra,
    /// NVIDIA Nemotron 3.5 streaming via sherpa-onnx
    SherpaNemotron,
    /// Telegram's TinyASR via tinyasr
    TinyAsr,
}

impl Model {
    pub const ALL: &[Model] = &[
        Model::Nemotron,
        Model::ParakeetUltra,
        Model::SherpaNemotron,
        Model::TinyAsr,
    ];

    pub fn backend(self) -> Backend {
        match self {
            Model::Nemotron => Backend::Foundry,
            Model::ParakeetUltra | Model::SherpaNemotron => Backend::Sherpa,
            Model::TinyAsr => Backend::TinyAsr,
        }
    }

    /// Whether the model can detect the language from speech.
    pub fn detects_language(self) -> bool {
        self != Model::TinyAsr
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Model::Nemotron | Model::SherpaNemotron => "Nemotron 3.5 streaming (live)",
            Model::ParakeetUltra => "Parakeet Ultra (per phrase, 25 European languages)",
            Model::TinyAsr => "TinyASR (small, one fixed language)",
        })
    }
}

/// What has to be loaded for a model and its language setting. Only TinyASR needs another
/// model for some languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    model: Model,
    /// `None` for the other models, or if TinyASR doesn't have the language.
    pack: Option<&'static tinyasr::Pack>,
}

impl Selection {
    pub fn new(model: Model, language: &str) -> Self {
        let pack = match model {
            Model::TinyAsr => tinyasr::find(language).ok().map(|(pack, _)| pack),
            _ => None,
        };
        Self { model, pack }
    }
}

/// A loaded ASR model. Load once, then start one [`Dictation`] per recording.
pub struct AsrEngine {
    selection: Selection,
    inner: EngineInner,
}

enum EngineInner {
    Foundry(foundry::Engine),
    Sherpa(sherpa::Engine),
    TinyAsr(tinyasr::Engine),
}

impl AsrEngine {
    /// Downloads the model on first use (reporting progress in percent) and loads it.
    /// `language`: the language setting.
    pub async fn load(
        model: Model,
        language: &str,
        on_progress: impl FnMut(f64) + Send + 'static,
    ) -> Result<Self> {
        tracing::info!(?model, language, "Loading model");
        let inner = match model {
            Model::Nemotron => {
                EngineInner::Foundry(foundry::Engine::load(foundry::NEMOTRON, on_progress).await?)
            }
            Model::ParakeetUltra => {
                EngineInner::Sherpa(sherpa::Engine::load(sherpa::PARAKEET_ULTRA, on_progress).await?)
            }
            Model::SherpaNemotron => {
                EngineInner::Sherpa(sherpa::Engine::load(sherpa::NEMOTRON, on_progress).await?)
            }
            Model::TinyAsr => {
                let (pack, _) = tinyasr::find(language)?;
                EngineInner::TinyAsr(tinyasr::Engine::load(pack, on_progress).await?)
            }
        };
        Ok(Self {
            selection: Selection::new(model, language),
            inner,
        })
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }

    /// Opens a transcription. `language` is the language setting: `"de"`, `"de-DE"`,
    /// `"system"` or `"auto"`. Parakeet detects the language itself and ignores it; for
    /// TinyASR it must belong to the loaded [`Selection`]. `partials`: also send
    /// [`AsrEvent::Partial`]s while a phrase is spoken (engines that recognize phrase by
    /// phrase).
    pub async fn start_dictation(&self, language: &str, partials: bool) -> Result<Dictation> {
        let resolved = match &self.inner {
            EngineInner::TinyAsr(_) => tinyasr::find(language)?.1,
            _ => &language::resolve(language),
        };
        tracing::info!(
            setting = language,
            language = resolved,
            model = ?self.selection.model,
            "Dictation started"
        );
        let inner = match &self.inner {
            EngineInner::Foundry(engine) => {
                Inner::Foundry(engine.start_dictation(Some(resolved)).await?)
            }
            EngineInner::Sherpa(engine) => {
                Inner::Worker(engine.start_dictation(Some(resolved), partials)?)
            }
            EngineInner::TinyAsr(engine) => {
                Inner::Worker(engine.start_dictation(resolved.to_owned(), partials)?)
            }
        };
        Ok(Dictation {
            inner,
            text: String::new(),
        })
    }
}

/// Recognized text.
#[derive(Debug, Clone, PartialEq)]
pub enum AsrEvent {
    /// Append-only text from a streaming engine, starting with a space where one belongs:
    /// once returned, it is never revised.
    Piece(String),
    /// The phrase in progress as the latest decode sees it; replaces the previous partial.
    Partial(String),
    /// The finished phrase; replaces its partials.
    Final(String),
}

/// One running transcription: push audio via [`AudioInput`], read text via [`Dictation::next`].
pub struct Dictation {
    inner: Inner,
    text: String,
}

enum Inner {
    Foundry(foundry::Dictation),
    Worker(worker::Dictation),
}

impl Dictation {
    /// Handle for the audio pump; can be moved to another task.
    pub fn input(&self) -> AudioInput {
        match &self.inner {
            Inner::Foundry(d) => AudioInput::Foundry(d.input()),
            Inner::Worker(d) => AudioInput::Worker(d.input()),
        }
    }

    /// Next recognized text, or `None` once the session has ended.
    pub async fn next(&mut self) -> Option<Result<AsrEvent>> {
        let event = match &mut self.inner {
            Inner::Foundry(d) => d.next().await.map(|piece| piece.map(AsrEvent::Piece)),
            Inner::Worker(d) => d.next().await,
        };
        match &event {
            Some(Ok(AsrEvent::Piece(piece))) => self.text.push_str(piece),
            Some(Ok(AsrEvent::Final(phrase))) if !phrase.is_empty() => {
                self.text.push(' ');
                self.text.push_str(phrase);
            }
            _ => {}
        }
        event
    }

    /// Signals end of audio; [`next`](Self::next) then yields the remaining text and ends.
    pub fn end_audio(&self) {
        match &self.inner {
            Inner::Foundry(d) => d.end_audio(),
            Inner::Worker(d) => d.end_audio(),
        }
    }

    /// Signals end of audio, waits for the remaining text and returns the full transcript.
    pub async fn finish(mut self) -> Result<String> {
        self.end_audio();
        while let Some(result) = self.next().await {
            result?;
        }
        // Removed language tags leave double spaces behind.
        Ok(self.text.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// Write end of a [`Dictation`]: accepts 16 kHz mono PCM samples.
#[derive(Clone)]
pub enum AudioInput {
    Foundry(foundry::AudioInput),
    Worker(worker::AudioInput),
}

impl AudioInput {
    pub fn push(&self, samples: &[i16]) -> Result<()> {
        match self {
            Self::Foundry(input) => input.push(samples),
            Self::Worker(input) => input.push(samples),
        }
    }
}

/// Download progress on the command line, like the Foundry Local samples. Without a
/// terminal (started from the desktop), every 10 % goes to the log instead.
struct DownloadProgress {
    terminal: bool,
    /// Last reported value: tenths of a percent on a terminal, else tens.
    shown: Option<u32>,
}

impl DownloadProgress {
    const BAR_WIDTH: usize = 30;

    fn new() -> Self {
        Self {
            terminal: std::io::stderr().is_terminal(),
            shown: None,
        }
    }

    fn update(&mut self, percent: f64) {
        let percent = percent.clamp(0.0, 100.0);
        let step = if self.terminal { percent * 10.0 } else { percent / 10.0 } as u32;
        if self.shown.is_some_and(|shown| step <= shown) {
            return;
        }
        self.shown = Some(step);
        if self.terminal {
            let filled = (percent / 100.0 * Self::BAR_WIDTH as f64) as usize;
            eprint!(
                "\r  Model download [{}{}] {percent:5.1} %",
                "#".repeat(filled),
                "-".repeat(Self::BAR_WIDTH - filled)
            );
            let _ = std::io::stderr().flush();
        } else {
            tracing::info!("Model download: {} %", step * 10);
        }
    }

    /// Ends the progress bar's line on a terminal.
    fn done() {
        if std::io::stderr().is_terminal() {
            eprintln!();
        }
    }
}

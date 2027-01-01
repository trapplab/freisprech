//! Speech recognition via Foundry Local (streaming Nemotron ASR).

use std::sync::Arc;

use anyhow::{Context, Result};
use foundry_local_sdk::{
    AudioSession, FoundryLocalConfig, FoundryLocalManager, Item, ItemQueue, ItemStream, LogLevel,
    Model, Request, RequestOptions,
};
use tokio_stream::StreamExt;

use super::SAMPLE_RATE;
use crate::download::DownloadProgress;

pub const NEMOTRON: &str = "nemotron-3.5-asr-streaming-0.6b";

const APP_NAME: &str = "freisprech";

/// A loaded Foundry Local model.
pub struct Engine {
    _manager: Arc<FoundryLocalManager>,
    model: Arc<Model>,
}

impl Engine {
    /// Downloads the model on first use (reporting progress in percent) and loads it.
    pub async fn load(alias: &str, on_progress: impl FnMut(f64) + Send + 'static) -> Result<Self> {
        let log_level = if tracing::enabled!(tracing::Level::DEBUG) {
            LogLevel::Debug
        } else {
            LogLevel::Warn
        };
        let mut config = FoundryLocalConfig::new(APP_NAME).log_level(log_level);
        if let Some(dir) = native_lib_dir()? {
            config = config.library_path(dir);
        }
        let manager = FoundryLocalManager::create(config)
            .context("Failed to initialize Foundry Local")?;
        let model = manager
            .catalog()
            .get_model(alias)
            .await
            .with_context(|| format!("Model '{alias}' not in catalog"))?;
        tracing::info!(id = model.id(), "Model found");

        if !model.is_cached().await? {
            let mut on_progress = on_progress;
            let mut progress = DownloadProgress::new();
            tracing::info!("Downloading model …");
            let result = model
                .download(Some(move |p| {
                    progress.update(p);
                    on_progress(p);
                }))
                .await;
            DownloadProgress::done();
            result?;
            tracing::info!("Model downloaded");
        }
        model.load().await?;

        Ok(Self {
            _manager: manager,
            model,
        })
    }

    /// Opens a streaming transcription. `language` is e.g. `"de"`, `"de-DE"` or `"auto"`;
    /// `None` leaves the engine default (English).
    pub async fn start_dictation(&self, language: Option<&str>) -> Result<Dictation> {
        let session = AudioSession::new(&self.model).await?;
        let queue = session.create_input_queue()?;

        // The first item describes the raw PCM format of everything pushed into the queue.
        let format = Item::audio_data(Vec::new(), Some("pcm"), SAMPLE_RATE as i32, 1);
        let mut request = Request::from_items(vec![format]).with_input_queue(queue.clone());
        if let Some(lang) = language {
            request = request.with_options(RequestOptions {
                additional_options: vec![("language".into(), lang.into())],
                ..Default::default()
            });
        }
        let stream = session.process_streaming_request(request);

        Ok(Dictation {
            _session: session,
            queue,
            stream,
        })
    }
}

/// One running streaming transcription.
pub struct Dictation {
    _session: AudioSession,
    queue: ItemQueue,
    stream: ItemStream,
}

impl Dictation {
    pub fn input(&self) -> AudioInput {
        AudioInput(self.queue.clone())
    }

    /// Next piece of recognized text, or `None` once the session has ended.
    ///
    /// Nemotron emits append-only token text: once returned, a piece is never revised.
    pub async fn next(&mut self) -> Option<Result<String>> {
        loop {
            let item = match self.stream.next().await? {
                Ok(item) => item,
                Err(e) => return Some(Err(e.into())),
            };
            tracing::debug!(?item, "ASR-Item");
            let piece = match item {
                Item::SpeechSegment(seg) => seg.text,
                Item::Text { text, .. } => text,
                _ => continue,
            };
            if piece.is_empty() || is_language_tag(&piece) {
                continue;
            }
            return Some(Ok(piece));
        }
    }

    pub fn end_audio(&self) {
        self.queue.mark_finished();
    }
}

/// With `language = "auto"` the model emits the detected locale as a token, e.g. `" <de-DE>"`.
fn is_language_tag(piece: &str) -> bool {
    let t = piece.trim();
    t.len() > 2 && t.starts_with('<') && t.ends_with('>')
}

#[derive(Clone)]
pub struct AudioInput(ItemQueue);

impl AudioInput {
    pub fn push(&self, samples: &[i16]) -> Result<()> {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        self.0.push(&Item::bytes(bytes))?;
        Ok(())
    }
}

/// Where the native Foundry engine lives, unless `FOUNDRY_LOCAL_LIB_DIR` says otherwise:
/// `native/` next to the executable, else the copy embedded with `bundle-native`, else the
/// project's `native/` (development). Needed because autostart runs the binary directly,
/// without cargo's environment.
fn native_lib_dir() -> Result<Option<String>> {
    if std::env::var_os("FOUNDRY_LOCAL_LIB_DIR").is_some() {
        return Ok(None);
    }
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("native")))
        .filter(|dir| dir.is_dir());
    #[cfg(feature = "bundle-native")]
    let fallback = match beside_exe {
        Some(_) => None,
        None => Some(crate::install::unpack_native()?),
    };
    #[cfg(not(feature = "bundle-native"))]
    let fallback = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("native"));
    Ok(beside_exe
        .into_iter()
        .chain(fallback)
        .find(|dir| dir.is_dir())
        .map(|dir| dir.to_string_lossy().into_owned()))
}

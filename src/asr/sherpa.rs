//! Speech recognition via sherpa-onnx, for two kinds of models:
//! - offline (Parakeet Ultra): Silero VAD cuts the audio into phrases at pauses, and each
//!   phrase is recognized as a whole, so text arrives phrase by phrase;
//! - streaming (Nemotron): text arrives while speaking, append-only.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{mpsc as std_mpsc, Arc};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig, OnlineRecognizer,
    OnlineRecognizerConfig, OnlineStream, OnlineTransducerModelConfig, SileroVadModelConfig,
    VadModelConfig, VoiceActivityDetector,
};
use tokio::sync::mpsc;

use super::{DownloadProgress, SAMPLE_RATE};

/// A model: where its files come from, and how sherpa-onnx runs it.
pub struct Spec {
    /// Directory below `~/.freisprech/sherpa/`; a new model version gets a new one.
    dir: &'static str,
    kind: Kind,
    files: &'static [ModelFile],
}

#[derive(Clone, Copy)]
enum Kind {
    /// Offline NeMo transducer, fed phrase by phrase.
    Offline,
    /// Streaming transducer, fed continuously.
    Streaming,
}

/// A file of a model, downloaded once into the model directory.
struct ModelFile {
    name: &'static str,
    url: &'static str,
    /// Expected size in bytes; a file of another size is downloaded again.
    size: u64,
}

const SILERO_VAD: ModelFile = ModelFile {
    name: "silero_vad.onnx",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx",
    size: 643_854,
};

/// Moondream's Parakeet Ultra (CC-BY-4.0) in the int8 ONNX conversion of Marmalade STT,
/// plus Silero VAD (MIT) in the sherpa-onnx export. Sizes as listed in Marmalade STT's
/// NOTICE.md.
pub const PARAKEET_ULTRA: &Spec = &Spec {
    dir: "parakeet-ultra-v1",
    kind: Kind::Offline,
    files: &[
        ModelFile {
            name: "encoder.int8.onnx",
            url: "https://github.com/maxwhipw/marmalade-stt-engines/releases/download/v1/parakeet-ultra-encoder.int8.onnx",
            size: 652_282_526,
        },
        ModelFile {
            name: "decoder.int8.onnx",
            url: "https://github.com/maxwhipw/marmalade-stt-engines/releases/download/v1/parakeet-ultra-decoder.int8.onnx",
            size: 11_845_274,
        },
        ModelFile {
            name: "joiner.int8.onnx",
            url: "https://github.com/maxwhipw/marmalade-stt-engines/releases/download/v1/parakeet-ultra-joiner.int8.onnx",
            size: 6_355_277,
        },
        ModelFile {
            name: "tokens.txt",
            url: "https://github.com/maxwhipw/marmalade-stt-engines/releases/download/v1/parakeet-ultra-tokens.txt",
            size: 93_939,
        },
        SILERO_VAD,
    ],
};

/// NVIDIA's Nemotron 3.5 ASR streaming 0.6B (OpenMDW-1.1), k2-fsa's int8 export with a
/// 1120 ms chunk, pinned to a Hugging Face commit.
pub const NEMOTRON: &Spec = &Spec {
    dir: "nemotron-3.5-streaming-1120ms-v1",
    kind: Kind::Streaming,
    files: &[
        ModelFile {
            name: "encoder.int8.onnx",
            url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11/resolve/cba1c96ca5ef0e8393b50584ae153a79145dc492/encoder.int8.onnx",
            size: 657_601_521,
        },
        ModelFile {
            name: "decoder.int8.onnx",
            url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11/resolve/cba1c96ca5ef0e8393b50584ae153a79145dc492/decoder.int8.onnx",
            size: 14_978_075,
        },
        ModelFile {
            name: "joiner.int8.onnx",
            url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11/resolve/cba1c96ca5ef0e8393b50584ae153a79145dc492/joiner.int8.onnx",
            size: 9_504_438,
        },
        ModelFile {
            name: "tokens.txt",
            url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11/resolve/cba1c96ca5ef0e8393b50584ae153a79145dc492/tokens.txt",
            size: 131_440,
        },
    ],
};

/// Samples per VAD step; Silero VAD at 16 kHz expects 512.
const VAD_WINDOW: usize = 512;
/// Silence that ends a phrase.
const PAUSE: f32 = 0.6;
/// Longer phrases are cut, so text doesn't wait for a pause forever.
const MAX_PHRASE: f32 = 20.0;
/// Silence fed after the last audio of a streaming model, so its last chunk (1120 ms) is
/// complete and decoded.
const STREAM_TAIL: f32 = 1.2;

/// A loaded model.
pub enum Engine {
    Offline {
        recognizer: Arc<OfflineRecognizer>,
        vad: VadModelConfig,
    },
    Streaming {
        recognizer: Arc<OnlineRecognizer>,
    },
}

impl Engine {
    /// Downloads the model on first use (reporting progress in percent) and loads it.
    pub async fn load(spec: &'static Spec, on_progress: impl FnMut(f64) + Send + 'static) -> Result<Self> {
        let dir = dirs::home_dir()
            .context("No home directory")?
            .join(".freisprech")
            .join("sherpa")
            .join(spec.dir);
        download_missing(&dir, spec.files, on_progress).await?;

        let path = |name: &str| Some(dir.join(name).to_string_lossy().into_owned());
        match spec.kind {
            Kind::Offline => {
                let mut config = OfflineRecognizerConfig::default();
                config.model_config.transducer = OfflineTransducerModelConfig {
                    encoder: path("encoder.int8.onnx"),
                    decoder: path("decoder.int8.onnx"),
                    joiner: path("joiner.int8.onnx"),
                };
                config.model_config.tokens = path("tokens.txt");
                config.model_config.model_type = Some("nemo_transducer".into());
                config.model_config.num_threads = num_threads();
                config.decoding_method = Some("greedy_search".into());
                let vad = VadModelConfig {
                    silero_vad: SileroVadModelConfig {
                        model: path(SILERO_VAD.name),
                        threshold: 0.5,
                        min_silence_duration: PAUSE,
                        min_speech_duration: 0.25,
                        window_size: VAD_WINDOW as i32,
                        max_speech_duration: MAX_PHRASE,
                    },
                    sample_rate: SAMPLE_RATE as i32,
                    num_threads: 1,
                    ..Default::default()
                };
                let recognizer =
                    tokio::task::spawn_blocking(move || OfflineRecognizer::create(&config))
                        .await?
                        .context("Failed to load the model")?;
                Ok(Self::Offline {
                    recognizer: Arc::new(recognizer),
                    vad,
                })
            }
            Kind::Streaming => {
                let mut config = OnlineRecognizerConfig::default();
                config.model_config.transducer = OnlineTransducerModelConfig {
                    encoder: path("encoder.int8.onnx"),
                    decoder: path("decoder.int8.onnx"),
                    joiner: path("joiner.int8.onnx"),
                };
                config.model_config.tokens = path("tokens.txt");
                config.model_config.num_threads = num_threads();
                config.decoding_method = Some("greedy_search".into());
                // One stream per dictation, no resets: text only ever grows.
                config.enable_endpoint = false;
                let recognizer =
                    tokio::task::spawn_blocking(move || OnlineRecognizer::create(&config))
                        .await?
                        .context("Failed to load the model")?;
                Ok(Self::Streaming {
                    recognizer: Arc::new(recognizer),
                })
            }
        }
    }

    /// Starts the worker thread that recognizes the audio. `language` is a hint for
    /// streaming Nemotron (`"auto"` = detect); Parakeet always detects it.
    pub fn start_dictation(&self, language: Option<&str>) -> Result<Dictation> {
        let worker = match self {
            Self::Offline { recognizer, vad } => {
                if language.is_some_and(|l| l != crate::language::DETECT) {
                    tracing::info!("Parakeet detects the language itself; the setting is ignored");
                }
                let vad = VoiceActivityDetector::create(vad, MAX_PHRASE + 10.0)
                    .context("Failed to load Silero VAD")?;
                Worker::Offline(OfflineWorker {
                    recognizer: recognizer.clone(),
                    vad,
                    pending: Vec::with_capacity(VAD_WINDOW * 4),
                })
            }
            Self::Streaming { recognizer } => {
                let stream = recognizer.create_stream();
                if let Some(lang) = language.filter(|l| *l != crate::language::DETECT) {
                    stream.set_option("language", lang);
                }
                Worker::Streaming(StreamingWorker {
                    recognizer: recognizer.clone(),
                    stream,
                    text: String::new(),
                })
            }
        };
        let (audio_tx, audio_rx) = std_mpsc::channel();
        let (text_tx, text_rx) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("sherpa".into())
            .spawn(move || worker.run(audio_rx, text_tx))?;
        Ok(Dictation {
            audio: audio_tx,
            text: text_rx,
        })
    }
}

/// Threads for the encoder: half the cores, at most 8. The other half stays free for
/// the desktop and for the audio capture.
fn num_threads() -> i32 {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    (cores / 2).clamp(1, 8) as i32
}

enum Audio {
    Samples(Vec<i16>),
    End,
}

pub struct Dictation {
    audio: std_mpsc::Sender<Audio>,
    text: mpsc::UnboundedReceiver<String>,
}

impl Dictation {
    pub fn input(&self) -> AudioInput {
        AudioInput(self.audio.clone())
    }

    /// Next piece of text, or `None` once the audio has ended and everything is recognized.
    pub async fn next(&mut self) -> Option<Result<String>> {
        self.text.recv().await.map(Ok)
    }

    pub fn end_audio(&self) {
        let _ = self.audio.send(Audio::End);
    }
}

#[derive(Clone)]
pub struct AudioInput(std_mpsc::Sender<Audio>);

impl AudioInput {
    pub fn push(&self, samples: &[i16]) -> Result<()> {
        self.0
            .send(Audio::Samples(samples.to_vec()))
            .context("Speech recognition has stopped")
    }
}

/// Runs on its own thread: recognition is blocking CPU work.
enum Worker {
    Offline(OfflineWorker),
    Streaming(StreamingWorker),
}

impl Worker {
    /// Runs until the audio ends (or every sender is gone), then recognizes the rest.
    /// Dropping `text` at the end ends the dictation's text stream.
    fn run(mut self, audio: std_mpsc::Receiver<Audio>, text: mpsc::UnboundedSender<String>) {
        let mut emit = |piece: String| {
            let _ = text.send(piece);
        };
        while let Ok(Audio::Samples(samples)) = audio.recv() {
            let samples: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
            match &mut self {
                Self::Offline(w) => w.feed(&samples, &mut emit),
                Self::Streaming(w) => w.feed(&samples, &mut emit),
            }
        }
        match &mut self {
            Self::Offline(w) => w.finish(&mut emit),
            Self::Streaming(w) => w.finish(&mut emit),
        }
    }
}

struct OfflineWorker {
    recognizer: Arc<OfflineRecognizer>,
    vad: VoiceActivityDetector,
    /// Samples not yet passed to the VAD, less than one window.
    pending: Vec<f32>,
}

impl OfflineWorker {
    fn feed(&mut self, samples: &[f32], emit: &mut impl FnMut(String)) {
        self.pending.extend_from_slice(samples);
        let windows = self.pending.len() / VAD_WINDOW * VAD_WINDOW;
        for window in self.pending[..windows].as_chunks::<VAD_WINDOW>().0 {
            self.vad.accept_waveform(window);
        }
        self.pending.drain(..windows);
        self.recognize_phrases(emit);
    }

    fn finish(&mut self, emit: &mut impl FnMut(String)) {
        if !self.pending.is_empty() {
            self.vad.accept_waveform(&self.pending);
        }
        self.vad.flush();
        self.recognize_phrases(emit);
    }

    fn recognize_phrases(&mut self, emit: &mut impl FnMut(String)) {
        while !self.vad.is_empty() {
            let samples = self.vad.front().map(|segment| segment.samples().to_vec());
            self.vad.pop();
            let Some(samples) = samples else { continue };
            let started = std::time::Instant::now();
            let stream = self.recognizer.create_stream();
            stream.accept_waveform(SAMPLE_RATE as i32, &samples);
            self.recognizer.decode(&stream);
            let text = stream.get_result().map(|r| r.text).unwrap_or_default();
            tracing::debug!(
                audio_s = samples.len() as f32 / SAMPLE_RATE as f32,
                decode_ms = started.elapsed().as_millis() as u64,
                "Phrase recognized"
            );
            let text = text.trim();
            if !text.is_empty() {
                emit(format!(" {text}"));
            }
        }
    }
}

struct StreamingWorker {
    recognizer: Arc<OnlineRecognizer>,
    stream: OnlineStream,
    /// Text emitted so far, without language tags.
    text: String,
}

impl StreamingWorker {
    fn feed(&mut self, samples: &[f32], emit: &mut impl FnMut(String)) {
        self.stream.accept_waveform(SAMPLE_RATE as i32, samples);
        self.decode(emit);
    }

    fn finish(&mut self, emit: &mut impl FnMut(String)) {
        let tail = vec![0.0; (STREAM_TAIL * SAMPLE_RATE as f32) as usize];
        self.stream.accept_waveform(SAMPLE_RATE as i32, &tail);
        self.stream.input_finished();
        self.decode(emit);
    }

    /// Decodes what is ready and emits the text that is new since the last call.
    fn decode(&mut self, emit: &mut impl FnMut(String)) {
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
        }
        let Some(result) = self.recognizer.get_result(&self.stream) else {
            return;
        };
        let text = strip_language_tags(&result.text);
        match text.strip_prefix(self.text.as_str()) {
            Some("") => {}
            Some(new) => {
                emit(new.to_owned());
                self.text = text;
            }
            // Greedy transducer output only grows; anything else would need retyping.
            None => tracing::warn!("Streaming text changed, skipping the revision"),
        }
    }
}

/// With `language` unset the model writes the detected locale, e.g. `<de-DE>`.
fn strip_language_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let tag = rest[start + 1..].find('>').filter(|&end| {
            let inner = &rest[start + 1..start + 1 + end];
            (2..=10).contains(&inner.len())
                && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        });
        match tag {
            Some(end) => {
                rest = &rest[start + 2 + end..];
                // Keep one space where the tag stood between words.
                if out.is_empty() || out.ends_with(' ') {
                    rest = rest.strip_prefix(' ').unwrap_or(rest);
                }
            }
            None => {
                out.push('<');
                rest = &rest[start + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Downloads every file that is missing or has the wrong size, reporting progress in
/// percent of all bytes still to download.
async fn download_missing(
    dir: &Path,
    files: &[ModelFile],
    mut on_progress: impl FnMut(f64),
) -> Result<()> {
    let missing: Vec<&ModelFile> = files
        .iter()
        .filter(|file| fs::metadata(dir.join(file.name)).ok().map(|m| m.len()) != Some(file.size))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir).with_context(|| format!("Cannot create {}", dir.display()))?;
    let total: u64 = missing.iter().map(|file| file.size).sum();
    tracing::info!(dir = %dir.display(), bytes = total, "Downloading model …");

    let client = reqwest::Client::builder()
        .user_agent(concat!("freisprech/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let mut progress = DownloadProgress::new();
    let mut done = 0u64;
    let mut report = |done: u64| {
        let percent = done as f64 * 100.0 / total as f64;
        progress.update(percent);
        on_progress(percent);
    };
    for file in missing {
        let target = dir.join(file.name);
        let part: PathBuf = dir.join(format!("{}.part", file.name));
        let mut response = client
            .get(file.url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("Failed to download {}", file.url))?;
        let mut out = fs::File::create(&part)
            .with_context(|| format!("Cannot create {}", part.display()))?;
        let mut written = 0u64;
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("Failed to download {}", file.url))?
        {
            out.write_all(&chunk)?;
            written += chunk.len() as u64;
            report(done + written);
        }
        out.flush()?;
        drop(out);
        if written != file.size {
            let _ = fs::remove_file(&part);
            bail!(
                "Download of {} incomplete: {written} of {} bytes",
                file.name,
                file.size
            );
        }
        fs::rename(&part, &target)?;
        done += file.size;
    }
    DownloadProgress::done();
    tracing::info!("Model downloaded");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::strip_language_tags;

    #[test]
    fn language_tags_are_removed() {
        assert_eq!(strip_language_tags(" <de-DE> Hallo Welt"), " Hallo Welt");
        assert_eq!(strip_language_tags("Hallo <en-US> world"), "Hallo world");
        assert_eq!(strip_language_tags("a <b and c> d"), "a <b and c> d");
        assert_eq!(strip_language_tags("x < y"), "x < y");
    }
}

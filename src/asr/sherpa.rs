//! Speech recognition via sherpa-onnx, for two kinds of models:
//! - offline (Parakeet Ultra): Silero VAD cuts the audio into phrases at pauses, and each
//!   phrase is recognized as a whole, so text arrives phrase by phrase;
//! - streaming (Nemotron): text arrives while speaking, append-only.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{mpsc as std_mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig, OnlineRecognizer,
    OnlineRecognizerConfig, OnlineStream, OnlineTransducerModelConfig, SileroVadModelConfig,
    VadModelConfig, VoiceActivityDetector,
};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use super::{AsrEvent, DownloadProgress, SAMPLE_RATE};

/// A model: where its files come from, and how sherpa-onnx runs it.
pub struct Spec {
    /// Directory below `~/.freisprech/sherpa/`; a new model version gets a new one.
    dir: &'static str,
    kind: Kind,
    encoder: ModelFile,
    decoder: ModelFile,
    joiner: ModelFile,
    tokens: ModelFile,
}

impl Spec {
    /// Every file the model needs, including the VAD for offline models.
    fn files(&self) -> Vec<&ModelFile> {
        let mut files = vec![&self.encoder, &self.decoder, &self.joiner, &self.tokens];
        if let Kind::Offline = self.kind {
            files.push(&SILERO_VAD);
        }
        files
    }
}

#[derive(Clone, Copy)]
enum Kind {
    /// Offline NeMo transducer, fed phrase by phrase.
    Offline,
    /// Streaming transducer, fed continuously.
    Streaming,
}

/// A file of a model, downloaded once into the model directory and kept only if its
/// SHA-256 matches.
struct ModelFile {
    name: &'static str,
    url: &'static str,
    size: u64,
    sha256: &'static str,
}

const SILERO_VAD: ModelFile = ModelFile {
    name: "silero_vad.onnx",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx",
    size: 643_854,
    sha256: "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
};

/// Moondream's Parakeet Ultra (CC-BY-4.0) in the int8 ONNX conversion of Marmalade STT,
/// plus Silero VAD (MIT) in the sherpa-onnx export. Sizes and hashes as listed in
/// Marmalade STT's NOTICE.md.
pub const PARAKEET_ULTRA: &Spec = &Spec {
    dir: "parakeet-ultra-v1",
    kind: Kind::Offline,
    encoder: ModelFile {
        name: "encoder.int8.onnx",
        url: "https://github.com/maxwhipw/marmalade-stt-engines/releases/download/v1/parakeet-ultra-encoder.int8.onnx",
        size: 652_282_526,
        sha256: "7ef3ca4ffb49d60d4faa757b2930c8cec9927e73c24f6155d5b23a00229a7ed6",
    },
    decoder: ModelFile {
        name: "decoder.int8.onnx",
        url: "https://github.com/maxwhipw/marmalade-stt-engines/releases/download/v1/parakeet-ultra-decoder.int8.onnx",
        size: 11_845_274,
        sha256: "1fab98fe6c12aded87d2da66272cc9e148d0a0044ce3850a12fe56302ec4a922",
    },
    joiner: ModelFile {
        name: "joiner.int8.onnx",
        url: "https://github.com/maxwhipw/marmalade-stt-engines/releases/download/v1/parakeet-ultra-joiner.int8.onnx",
        size: 6_355_277,
        sha256: "8ba94c6919c17a6bd27368fb89533628a72ffc81d4acedebf3cdcb2cae331dbb",
    },
    tokens: ModelFile {
        name: "tokens.txt",
        url: "https://github.com/maxwhipw/marmalade-stt-engines/releases/download/v1/parakeet-ultra-tokens.txt",
        size: 93_939,
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
    },
};

/// NVIDIA's Nemotron 3.5 ASR streaming 0.6B (OpenMDW-1.1), k2-fsa's int8 export with a
/// 1120 ms chunk, pinned to a Hugging Face commit. Hashes as in Marmalade STT's NOTICE.md.
pub const NEMOTRON: &Spec = &Spec {
    dir: "nemotron-3.5-streaming-1120ms-v1",
    kind: Kind::Streaming,
    encoder: ModelFile {
        name: "encoder.int8.onnx",
        url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11/resolve/cba1c96ca5ef0e8393b50584ae153a79145dc492/encoder.int8.onnx",
        size: 657_601_521,
        sha256: "2fff2166acaa535bd969fb223c1f0783d71029f143cb298bc54c2afe85abf772",
    },
    decoder: ModelFile {
        name: "decoder.int8.onnx",
        url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11/resolve/cba1c96ca5ef0e8393b50584ae153a79145dc492/decoder.int8.onnx",
        size: 14_978_075,
        sha256: "19f9c98fc6d0a2c33a65a43b36fdb2e914c26c0aa9764be3aebc502a1e982fb0",
    },
    joiner: ModelFile {
        name: "joiner.int8.onnx",
        url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11/resolve/cba1c96ca5ef0e8393b50584ae153a79145dc492/joiner.int8.onnx",
        size: 9_504_438,
        sha256: "4101c7c679a0bc30483794b27a059e34e79232aa2068d78d51231a22c8b0d7ce",
    },
    tokens: ModelFile {
        name: "tokens.txt",
        url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11/resolve/cba1c96ca5ef0e8393b50584ae153a79145dc492/tokens.txt",
        size: 131_440,
        sha256: "729cc103155bafa785f9cd45746cd41cabe97eab7182fc04d594129587958f8a",
    },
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
        download_missing(&dir, &spec.files(), on_progress).await?;

        let path = |name: &str| Some(dir.join(name).to_string_lossy().into_owned());
        match spec.kind {
            Kind::Offline => {
                let mut config = OfflineRecognizerConfig::default();
                config.model_config.transducer = OfflineTransducerModelConfig {
                    encoder: path(spec.encoder.name),
                    decoder: path(spec.decoder.name),
                    joiner: path(spec.joiner.name),
                };
                config.model_config.tokens = path(spec.tokens.name);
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
                    encoder: path(spec.encoder.name),
                    decoder: path(spec.decoder.name),
                    joiner: path(spec.joiner.name),
                };
                config.model_config.tokens = path(spec.tokens.name);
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
    /// streaming Nemotron (`"auto"` = detect); Parakeet always detects it. `partials`:
    /// Parakeet also re-decodes the phrase in progress (see [`Partials`]).
    pub fn start_dictation(&self, language: Option<&str>, partials: bool) -> Result<Dictation> {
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
                    fed: 0,
                    partials: partials.then(Partials::default),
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
    text: mpsc::UnboundedReceiver<AsrEvent>,
}

impl Dictation {
    pub fn input(&self) -> AudioInput {
        AudioInput(self.audio.clone())
    }

    /// Next recognized text, or `None` once the audio has ended and everything is recognized.
    pub async fn next(&mut self) -> Option<Result<AsrEvent>> {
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
    fn run(mut self, audio: std_mpsc::Receiver<Audio>, text: mpsc::UnboundedSender<AsrEvent>) {
        let mut emit = |event: AsrEvent| {
            let _ = text.send(event);
        };
        'audio: while let Ok(mut message) = audio.recv() {
            // Take in everything that is queued before decoding a partial: when decoding
            // falls behind, it catches up instead of showing stale text.
            loop {
                let Audio::Samples(samples) = message else { break 'audio };
                let samples: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
                match &mut self {
                    Self::Offline(w) => w.feed(&samples, &mut emit),
                    Self::Streaming(w) => w.feed(&samples, &mut emit),
                }
                match audio.try_recv() {
                    Ok(next) => message = next,
                    Err(_) => break,
                }
            }
            if let Self::Offline(w) = &mut self {
                w.partial(&mut emit);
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
    /// Samples passed to the VAD so far; the VAD counts segment starts the same way.
    fed: i64,
    /// `None`: only finished phrases are recognized.
    partials: Option<Partials>,
}

/// Live text for an offline model, as Marmalade STT does it: while speech goes on, the
/// audio of the phrase in progress is decoded again and again, at most every
/// [`PARTIAL_INTERVAL`] and never more often than decoding takes. Past
/// [`PARTIAL_MAX`], the audio up to the quietest moment shortly before the end is
/// decoded once and its text kept in front, so a partial never decodes more than that.
#[derive(Default)]
struct Partials {
    /// Audio of the phrase in progress, plus a little from before it.
    audio: Vec<f32>,
    /// Sample index of `audio[0]` in the dictation.
    start: i64,
    /// Text of audio already cut off the front of `audio`.
    head: String,
    speaking: bool,
    /// When the last partial decode started, and how long it took.
    last: Option<(Instant, Duration)>,
}

impl Partials {
    /// Forgets the audio before sample `index`.
    fn drop_before(&mut self, index: i64) {
        let n = (index - self.start).clamp(0, self.audio.len() as i64) as usize;
        self.audio.drain(..n);
        self.start += n as i64;
    }

    fn due(&self) -> bool {
        self.last.is_none_or(|(started, took)| {
            started.elapsed() >= PARTIAL_INTERVAL.max(took * 2)
        })
    }
}

/// Re-decode the phrase in progress at most this often.
const PARTIAL_INTERVAL: Duration = Duration::from_millis(200);
/// Most audio one partial decodes, in seconds.
const PARTIAL_MAX: f32 = 6.0;
/// Audio kept from before the VAD noticed speech: it reports speech only after
/// `min_speech_duration` plus a window, and the first syllable shouldn't be cut.
const PARTIAL_PREROLL: f32 = 0.6;
/// No partial for less audio than this.
const PARTIAL_MIN: f32 = 0.3;

impl OfflineWorker {
    fn feed(&mut self, samples: &[f32], emit: &mut impl FnMut(AsrEvent)) {
        self.pending.extend_from_slice(samples);
        let windows = self.pending.len() / VAD_WINDOW * VAD_WINDOW;
        for window in self.pending[..windows].as_chunks::<VAD_WINDOW>().0 {
            self.vad.accept_waveform(window);
        }
        self.fed += windows as i64;
        if let Some(partials) = &mut self.partials {
            partials.audio.extend_from_slice(&self.pending[..windows]);
            // Outside speech only the pre-roll is needed.
            if !self.vad.detected() {
                partials.drop_before(self.fed - seconds(PARTIAL_PREROLL) as i64);
            }
        }
        self.pending.drain(..windows);
        self.recognize_phrases(emit);
    }

    fn finish(&mut self, emit: &mut impl FnMut(AsrEvent)) {
        if !self.pending.is_empty() {
            self.vad.accept_waveform(&self.pending);
        }
        self.vad.flush();
        self.recognize_phrases(emit);
    }

    /// Recognizes every phrase the VAD has closed.
    fn recognize_phrases(&mut self, emit: &mut impl FnMut(AsrEvent)) {
        while !self.vad.is_empty() {
            let segment = self
                .vad
                .front()
                .map(|segment| (segment.start(), segment.samples().to_vec()));
            self.vad.pop();
            let Some((start, samples)) = segment else { continue };
            if let Some(partials) = &mut self.partials {
                partials.drop_before(start + samples.len() as i64);
                partials.head.clear();
                partials.last = None;
            }
            // Sent even when empty: it ends the phrase, so partials typed for noise are
            // removed again.
            emit(AsrEvent::Final(self.decode(&samples, "Phrase recognized")));
        }
    }

    /// Decodes the phrase in progress again, if it is time to.
    fn partial(&mut self, emit: &mut impl FnMut(AsrEvent)) {
        let speaking = self.vad.detected();
        let Some(partials) = &mut self.partials else { return };
        if speaking && !partials.speaking {
            partials.drop_before(self.fed - seconds(PARTIAL_PREROLL) as i64);
            partials.head.clear();
        }
        partials.speaking = speaking;
        if !speaking || !partials.due() || partials.audio.len() < seconds(PARTIAL_MIN) {
            return;
        }
        let started = Instant::now();
        let mut partials = self.partials.take().expect("checked above");
        if partials.audio.len() > seconds(PARTIAL_MAX) {
            let cut = quietest_window(&partials.audio);
            let head = self.decode(&partials.audio[..cut], "Partial head recognized");
            if !head.is_empty() {
                if !partials.head.is_empty() {
                    partials.head.push(' ');
                }
                partials.head.push_str(&head);
            }
            partials.drain_front(cut);
        }
        let tail = self.decode(&partials.audio, "Partial recognized");
        let text = [partials.head.as_str(), tail.as_str()]
            .iter()
            .filter(|t| !t.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        partials.last = Some((started, started.elapsed()));
        self.partials = Some(partials);
        if !text.is_empty() {
            emit(AsrEvent::Partial(text));
        }
    }

    fn decode(&self, samples: &[f32], what: &'static str) -> String {
        let started = Instant::now();
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(SAMPLE_RATE as i32, samples);
        self.recognizer.decode(&stream);
        let text = stream.get_result().map(|r| r.text).unwrap_or_default();
        tracing::debug!(
            audio_s = samples.len() as f32 / SAMPLE_RATE as f32,
            decode_ms = started.elapsed().as_millis() as u64,
            "{what}"
        );
        text.trim().to_owned()
    }
}

impl Partials {
    fn drain_front(&mut self, n: usize) {
        self.audio.drain(..n);
        self.start += n as i64;
    }
}

fn seconds(s: f32) -> usize {
    (s * SAMPLE_RATE as f32) as usize
}

/// Where to cut long audio: the start of the quietest VAD window between 2.5 s and 0.5 s
/// before the end, where a word boundary most likely is.
fn quietest_window(audio: &[f32]) -> usize {
    let from = audio.len().saturating_sub(seconds(2.5));
    let to = audio.len().saturating_sub(seconds(0.5));
    (from..to.saturating_sub(VAD_WINDOW))
        .step_by(VAD_WINDOW / 2)
        .min_by(|&a, &b| {
            let energy = |i: usize| audio[i..i + VAD_WINDOW].iter().map(|s| s * s).sum::<f32>();
            energy(a).total_cmp(&energy(b))
        })
        .unwrap_or(from)
}

struct StreamingWorker {
    recognizer: Arc<OnlineRecognizer>,
    stream: OnlineStream,
    /// Text emitted so far, without language tags.
    text: String,
}

impl StreamingWorker {
    fn feed(&mut self, samples: &[f32], emit: &mut impl FnMut(AsrEvent)) {
        self.stream.accept_waveform(SAMPLE_RATE as i32, samples);
        self.decode(emit);
    }

    fn finish(&mut self, emit: &mut impl FnMut(AsrEvent)) {
        let tail = vec![0.0; seconds(STREAM_TAIL)];
        self.stream.accept_waveform(SAMPLE_RATE as i32, &tail);
        self.stream.input_finished();
        self.decode(emit);
    }

    /// Decodes what is ready and emits the text that is new since the last call.
    fn decode(&mut self, emit: &mut impl FnMut(AsrEvent)) {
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
                emit(AsrEvent::Piece(new.to_owned()));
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

/// Lists the files whose SHA-256 was checked, as `<sha256>  <name>` lines, so the hashes
/// are computed once and not on every start.
const VERIFIED: &str = "verified.sha256";
/// Longest wait for the next piece of a download before giving up.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Downloads every file that is missing or doesn't match its SHA-256, reporting progress
/// in percent of all bytes still to download.
async fn download_missing(
    dir: &Path,
    files: &[&ModelFile],
    mut on_progress: impl FnMut(f64),
) -> Result<()> {
    let marker = dir.join(VERIFIED);
    let verified = fs::read_to_string(&marker).unwrap_or_default();
    let mut missing = Vec::new();
    let mut changed = false;
    for &file in files {
        let path = dir.join(file.name);
        if fs::metadata(&path).ok().map(|m| m.len()) == Some(file.size) {
            if verified.lines().any(|line| line == verified_line(file)) {
                continue;
            }
            // Complete, but not checked yet (e.g. from an earlier version).
            changed = true;
            if tokio::task::spawn_blocking(move || sha256_file(&path)).await?? == file.sha256 {
                continue;
            }
            tracing::warn!(file = file.name, "Checksum mismatch, downloading again");
        }
        missing.push(file);
    }
    if !missing.is_empty() {
        download(dir, &missing, &mut on_progress).await?;
        changed = true;
    }
    if changed {
        let lines: String = files.iter().map(|f| verified_line(f) + "\n").collect();
        fs::write(&marker, lines).with_context(|| format!("Cannot write {}", marker.display()))?;
    }
    Ok(())
}

fn verified_line(file: &ModelFile) -> String {
    format!("{}  {}", file.sha256, file.name)
}

fn sha256_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Downloads the files into `dir`, each via a `.part` file that is renamed only once its
/// size and SHA-256 match.
async fn download(dir: &Path, files: &[&ModelFile], on_progress: &mut impl FnMut(f64)) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("Cannot create {}", dir.display()))?;
    let total: u64 = files.iter().map(|file| file.size).sum();
    tracing::info!(dir = %dir.display(), bytes = total, "Downloading model …");

    let client = reqwest::Client::builder()
        .user_agent(concat!("freisprech/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(READ_TIMEOUT)
        .build()?;
    let mut progress = DownloadProgress::new();
    // Last reported value in tenths of a percent: the status goes to the UI and the tray,
    // so it is sent only when it changes, not for every chunk.
    let mut reported = None;
    let mut report = |done: u64| {
        let percent = done as f64 * 100.0 / total as f64;
        let tenths = (percent * 10.0) as u32;
        if reported.is_some_and(|r| tenths <= r) {
            return;
        }
        reported = Some(tenths);
        progress.update(percent);
        on_progress(percent);
    };
    let mut done = 0u64;
    for &file in files {
        let target = dir.join(file.name);
        let part: PathBuf = dir.join(format!("{}.part", file.name));
        let result = download_file(&client, file, &part, |written| report(done + written)).await;
        if let Err(err) = result {
            let _ = fs::remove_file(&part);
            return Err(err);
        }
        fs::rename(&part, &target)?;
        done += file.size;
    }
    DownloadProgress::done();
    tracing::info!("Model downloaded");
    Ok(())
}

async fn download_file(
    client: &reqwest::Client,
    file: &ModelFile,
    part: &Path,
    mut on_written: impl FnMut(u64),
) -> Result<()> {
    let failed = || format!("Failed to download {}", file.url);
    let mut response = client
        .get(file.url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .with_context(failed)?;
    let mut out =
        fs::File::create(part).with_context(|| format!("Cannot create {}", part.display()))?;
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    while let Some(chunk) = response.chunk().await.with_context(failed)? {
        out.write_all(&chunk)?;
        hasher.update(&chunk);
        written += chunk.len() as u64;
        on_written(written);
    }
    out.flush()?;
    if written != file.size {
        bail!("Download of {} incomplete: {written} of {} bytes", file.name, file.size);
    }
    let sha256 = hex(&hasher.finalize());
    if sha256 != file.sha256 {
        bail!("Download of {} has the wrong checksum: {sha256}", file.name);
    }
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

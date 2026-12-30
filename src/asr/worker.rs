//! A dictation whose recognition is blocking CPU work on its own thread: audio goes in
//! through one channel, text comes out through another.

use std::sync::mpsc as std_mpsc;

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use super::AsrEvent;

pub enum Audio {
    Samples(Vec<i16>),
    End,
}

pub type AudioReceiver = std_mpsc::Receiver<Audio>;
pub type TextSender = mpsc::UnboundedSender<AsrEvent>;

pub struct Dictation {
    audio: std_mpsc::Sender<Audio>,
    text: mpsc::UnboundedReceiver<AsrEvent>,
}

impl Dictation {
    /// Runs `work` on a thread called `name`. It recognizes until the audio ends (or every
    /// sender is gone), then the rest; dropping its text sender ends the text stream.
    pub fn spawn(
        name: &str,
        work: impl FnOnce(AudioReceiver, TextSender) + Send + 'static,
    ) -> Result<Self> {
        let (audio_tx, audio_rx) = std_mpsc::channel();
        let (text_tx, text_rx) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || work(audio_rx, text_tx))?;
        Ok(Self {
            audio: audio_tx,
            text: text_rx,
        })
    }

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

/// Samples as the engines take them, in [-1, 1].
pub fn to_f32(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|&s| f32::from(s) / 32768.0).collect()
}

/// Threads for recognition: half the cores, at most 8. The other half stays free for the
/// desktop and for the audio capture.
pub fn num_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    (cores / 2).clamp(1, 8)
}

//! Plays synthesized speech on the default output device while more of it is generated.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler};

/// Seconds of speech to have before (re)starting, so a slow computer makes one longer
/// pause instead of many short gaps.
const PREBUFFER: f32 = 0.5;
/// Most seconds to generate ahead.
const MAX_AHEAD: f32 = 10.0;
/// What the device itself may still have to play when our queue is empty.
const DEVICE_LATENCY: Duration = Duration::from_millis(300);
const POLL: Duration = Duration::from_millis(20);

pub struct Playback<'a> {
    _stream: cpal::Stream,
    queue: Arc<Mutex<Queue>>,
    /// The device is gone; nothing plays the queue any more.
    lost: Arc<AtomicBool>,
    stop: &'a AtomicBool,
    resampler: Option<Fft<f32>>,
    /// Samples at the source rate that don't fill a resampler block yet.
    pending: Vec<f32>,
    device_rate: u32,
}

impl<'a> Playback<'a> {
    /// Opens the device for mono samples at `rate`. `stop` ends every wait.
    pub fn start(rate: u32, stop: &'a AtomicBool) -> Result<Self> {
        let device = cpal::default_host()
            .default_output_device()
            .context("No audio output found")?;
        let supported = device.default_output_config()?;
        let config: StreamConfig = supported.config();
        let device_rate = config.sample_rate;
        tracing::info!(
            rate = device_rate,
            channels = config.channels,
            format = ?supported.sample_format(),
            "Audio output opened"
        );
        let resampler = if device_rate == rate {
            None
        } else {
            let block = rate as usize / 50;
            let fft = Fft::new(rate as usize, device_rate as usize, block, 1, FixedSync::Input)
                .map_err(|e| anyhow!("Resampler: {e}"))?;
            Some(fft)
        };
        let queue = Arc::new(Mutex::new(Queue::new(seconds(PREBUFFER, device_rate))));
        let lost = Arc::new(AtomicBool::new(false));
        let stream = match supported.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, config, queue.clone(), lost.clone())?,
            SampleFormat::I16 => build::<i16>(&device, config, queue.clone(), lost.clone())?,
            SampleFormat::I32 => build::<i32>(&device, config, queue.clone(), lost.clone())?,
            SampleFormat::U16 => build::<u16>(&device, config, queue.clone(), lost.clone())?,
            other => bail!("Unsupported sample format: {other:?}"),
        };
        stream.play()?;
        Ok(Self {
            _stream: stream,
            queue,
            lost,
            stop,
            resampler,
            pending: Vec::new(),
            device_rate,
        })
    }

    /// Queues samples, waiting while enough is queued already. `false` once stopped.
    pub fn push(&mut self, samples: &[f32]) -> Result<bool> {
        let max_ahead = seconds(MAX_AHEAD, self.device_rate);
        if !self.wait_until(|queue| queue.samples.len() < max_ahead)? {
            return Ok(false);
        }
        self.enqueue(samples)?;
        Ok(true)
    }

    /// Waits until everything was heard, or the playback is stopped.
    pub fn finish(mut self) -> Result<()> {
        if let Some(resampler) = &self.resampler {
            // Fill the last block, and push the resampler's delay out.
            let block = resampler.input_frames_next();
            let delay = resampler.output_delay().div_ceil(resampler.output_frames_next());
            let fill = (block - self.pending.len() % block) % block;
            self.enqueue(&vec![0.0; fill + delay * block])?;
        }
        lock(&self.queue).ended = true;
        if self.wait_until(|queue| queue.samples.is_empty())? {
            std::thread::sleep(DEVICE_LATENCY);
        }
        Ok(())
    }

    fn enqueue(&mut self, samples: &[f32]) -> Result<()> {
        let Some(resampler) = &mut self.resampler else {
            lock(&self.queue).samples.extend(samples);
            return Ok(());
        };
        self.pending.extend_from_slice(samples);
        let block = resampler.input_frames_next();
        let whole = self.pending.len() / block * block;
        for input in self.pending[..whole].chunks_exact(block) {
            let input = InterleavedSlice::new(input, 1, block)
                .expect("buffer size matches channel count");
            let output = resampler.process(&input, None).context("Resampling failed")?;
            lock(&self.queue).samples.extend(output.take_data());
        }
        self.pending.drain(..whole);
        Ok(())
    }

    /// `false` if stopped before `done`.
    fn wait_until(&self, done: impl Fn(&Queue) -> bool) -> Result<bool> {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            if self.lost.load(Ordering::Relaxed) {
                bail!("The audio output was disconnected");
            }
            if done(&lock(&self.queue)) {
                return Ok(true);
            }
            std::thread::sleep(POLL);
        }
    }
}

fn seconds(seconds: f32, rate: u32) -> usize {
    (seconds * rate as f32) as usize
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    queue: Arc<Mutex<Queue>>,
    lost: Arc<AtomicBool>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let mut queue = lock(&queue);
            for frame in data.chunks_mut(channels) {
                frame.fill(T::from_sample(queue.next()));
            }
        },
        move |err| {
            tracing::warn!(%err, "Audio output error");
            if matches!(
                err.kind(),
                ErrorKind::DeviceNotAvailable
                    | ErrorKind::HostUnavailable
                    | ErrorKind::StreamInvalidated
            ) {
                lost.store(true, Ordering::Relaxed);
            }
        },
        None,
    )?;
    Ok(stream)
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Samples at the device rate that wait to be played.
struct Queue {
    samples: VecDeque<f32>,
    prebuffer: usize,
    playing: bool,
    /// Nothing more will be queued: play the rest, however little it is.
    ended: bool,
}

impl Queue {
    fn new(prebuffer: usize) -> Self {
        Self {
            samples: VecDeque::new(),
            prebuffer,
            playing: false,
            ended: false,
        }
    }

    /// The next sample to play; silence while buffering.
    fn next(&mut self) -> f32 {
        if !self.playing && !self.ended && self.samples.len() < self.prebuffer {
            return 0.0;
        }
        let sample = self.samples.pop_front();
        self.playing = sample.is_some();
        sample.unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_waits_for_the_prebuffer_again_after_running_dry() {
        let mut queue = Queue::new(3);
        queue.samples.extend([1.0, 2.0]);
        assert_eq!(queue.next(), 0.0);
        queue.samples.push_back(3.0);
        assert_eq!([queue.next(), queue.next(), queue.next(), queue.next()], [1.0, 2.0, 3.0, 0.0]);
        queue.samples.push_back(4.0);
        assert_eq!(queue.next(), 0.0);
        queue.ended = true;
        assert_eq!([queue.next(), queue.next()], [4.0, 0.0]);
    }
}

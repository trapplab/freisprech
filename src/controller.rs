//! The main loop. Dictation: shortcut -> microphone -> ASR -> live typing. Reading aloud
//! (`speech`) runs next to it, and ends when a dictation starts.
//! Runs on its own thread with its own tokio runtime, next to the UI thread.

use std::io::Write;
use std::time::Duration;

use anyhow::{bail, Result};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::asr::{self, AsrEngine, AsrEvent, Dictation};
use crate::audio;
use crate::config::Config;
use crate::hotkey::{Hotkey, HotkeyEvent};
use crate::revise::{Ledger, Stabilizer};
use crate::speech::{self, Reading};
use crate::typer::Typer;

#[cfg(target_os = "linux")]
pub const APP_ID: &str = "io.github.trapplab.Freisprech";

/// Longest wait for the user to let go of the shortcut before typing anyway.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(1);
/// How often to look for focus changes and user input while dictating.
const OBSERVE_INTERVAL: Duration = Duration::from_millis(100);
/// Longest wait for the controller to release the engine when quitting.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Starting,
    Downloading(f64),
    LoadingModel,
    /// Whether the global shortcuts are bound, else only `--toggle` and `--speak` work.
    Ready { shortcut: bool, read_aloud: bool },
    Recording,
    /// Reading text aloud.
    Speaking,
    /// The last dictation failed; the next one may still work.
    Error(String),
    /// Reading aloud failed; the next time may still work.
    SpeechFailed(String),
    /// The model could not be downloaded or loaded; the next dictation tries again.
    LoadFailed(String),
    /// Setup failed; nothing works until restart.
    Fatal(String),
}

impl Status {
    pub fn describe(&self) -> String {
        match self {
            Status::Starting => "Starting …".into(),
            Status::Downloading(p) => format!("Downloading model … {p:.0} %"),
            Status::LoadingModel => "Loading model …".into(),
            Status::Ready { shortcut: true, read_aloud: true } => {
                "Ready – Ctrl+Alt+D dictates, Ctrl+Alt+F reads selected text".into()
            }
            Status::Ready { shortcut: true, read_aloud: false } => {
                "Ready – Ctrl+Alt+D starts dictation".into()
            }
            Status::Ready { shortcut: false, .. } => {
                "Ready – no global shortcut, see settings".into()
            }
            Status::Recording => "Recording – press the shortcut again to stop".into(),
            Status::Speaking => "Reading aloud – press the shortcut again to stop".into(),
            Status::Error(msg) => format!("Last dictation failed: {msg}"),
            Status::SpeechFailed(msg) => format!("Reading aloud failed: {msg}"),
            Status::LoadFailed(msg) => {
                format!("Model not loaded: {msg} – the shortcut tries again")
            }
            Status::Fatal(msg) => format!("Error: {msg}"),
        }
    }
}

/// Handle to the controller thread.
pub struct Controller {
    shutdown: oneshot::Sender<()>,
    done: std::sync::mpsc::Receiver<()>,
}

impl Controller {
    /// Stops the controller and waits until the ASR engine is released. The native
    /// Foundry engine must be torn down before the process exits: left to the library's
    /// static destructors, its telemetry shutdown crashes.
    pub fn shutdown(self) {
        let _ = self.shutdown.send(());
        if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
            self.done.recv_timeout(SHUTDOWN_TIMEOUT)
        {
            tracing::warn!("Controller did not stop in time");
        }
    }
}

/// Starts the controller thread. Settings are read at the start of each dictation and
/// reading; `commands` work like the shortcuts.
pub fn spawn(
    config: watch::Receiver<Config>,
    commands: mpsc::UnboundedReceiver<HotkeyEvent>,
    status: mpsc::UnboundedSender<Status>,
) -> Controller {
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("controller".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Runtime::new() {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = status.send(Status::Fatal(err.to_string()));
                    return;
                }
            };
            // Returning from `run` early drops the engine, the portal sessions and any
            // running dictation.
            let result = runtime.block_on(async {
                tokio::select! {
                    _ = shutdown_rx => Ok(()),
                    result = run(config, commands, status.clone()) => result,
                }
            });
            if let Err(err) = result {
                tracing::error!("{err:#}");
                let _ = status.send(Status::Fatal(format!("{err:#}")));
            }
            // Blocking ASR calls may still hold the engine; give them a moment to finish.
            runtime.shutdown_timeout(Duration::from_secs(2));
            let _ = done_tx.send(());
        });
    if let Err(err) = spawned {
        tracing::error!(%err, "Failed to start controller thread");
    }
    Controller {
        shutdown: shutdown_tx,
        done: done_rx,
    }
}

async fn run(
    mut config: watch::Receiver<Config>,
    commands: mpsc::UnboundedReceiver<HotkeyEvent>,
    status: mpsc::UnboundedSender<Status>,
) -> Result<()> {
    let _ = status.send(Status::Starting);

    #[cfg(target_os = "linux")]
    crate::install::register_app().await?;
    let mut typer = Typer::connect().await?;
    let mut hotkey = Hotkey::bind(commands).await;
    let ready = Status::Ready {
        shortcut: hotkey.has_shortcut(),
        read_aloud: hotkey.has_read_aloud(),
    };

    // What was last loaded or tried; a settings change reloads only if it differs.
    let settings = config.borrow_and_update().clone();
    let mut attempted = selection(&settings);
    // `idle`: the status while nothing is going on.
    let (mut engine, mut idle) = load_engine(&settings, &status, &ready).await;
    let mut settings_open = true;

    let (speech_tx, mut speech_rx) = mpsc::unbounded_channel();
    let mut reading: Option<Reading> = None;
    let mut readings = 0;
    // The download of a stopped reading goes on and is still shown.
    let mut voice_downloading = false;

    loop {
        tokio::select! {
            event = hotkey.next() => match event {
                Some(HotkeyEvent::Pressed) => {
                    // The microphone would hear it.
                    reading = None;
                    let settings = config.borrow().clone();
                    // Retries a failed load, or catches up with a change made meanwhile.
                    let wanted = selection(&settings);
                    if engine.as_ref().map(AsrEngine::selection) != Some(wanted) {
                        attempted = wanted;
                        drop(engine.take());
                        (engine, idle) = load_engine(&settings, &status, &ready).await;
                    }
                    let Some(engine) = &engine else { continue };
                    let _ = status.send(Status::Recording);
                    match dictate(engine, &settings, &mut typer, &mut hotkey).await {
                        Ok(()) => {
                            let _ = status.send(ready.clone());
                        }
                        Err(err) => {
                            tracing::error!("Dictation failed: {err:#}");
                            let _ = status.send(Status::Error(format!("{err:#}")));
                        }
                    }
                }
                Some(HotkeyEvent::Released) => {}
                Some(HotkeyEvent::ReadAloud) => {
                    if reading.take().is_some() {
                        let _ = status.send(idle.clone());
                        continue;
                    }
                    let settings = config.borrow().clone();
                    readings += 1;
                    reading = Some(Reading::start(
                        readings,
                        settings.speech_language,
                        settings.speech_voice,
                        speech_tx.clone(),
                    ));
                }
                None => bail!("Lost connection to the shortcut"),
            },
            Some((id, event)) = speech_rx.recv() => {
                let current = reading.as_ref().is_some_and(|reading| reading.id == id);
                match event {
                    speech::Event::Downloading(percent) => {
                        voice_downloading = true;
                        let _ = status.send(Status::Downloading(percent));
                    }
                    speech::Event::Speaking => {
                        voice_downloading = false;
                        if current {
                            let _ = status.send(Status::Speaking);
                        }
                    }
                    speech::Event::Finished(result) => {
                        let shown = current || (voice_downloading && reading.is_none());
                        voice_downloading = false;
                        if current {
                            reading = None;
                        }
                        let after = match result {
                            Ok(()) => idle.clone(),
                            Err(err) => {
                                tracing::error!("Reading aloud failed: {err:#}");
                                Status::SpeechFailed(format!("{err:#}"))
                            }
                        };
                        if shown {
                            let _ = status.send(after);
                        }
                    }
                }
            }
            // A different engine in the settings: switch now, so its download starts
            // right away instead of at the next dictation.
            changed = config.changed(), if settings_open => {
                if changed.is_err() {
                    settings_open = false;
                    continue;
                }
                let settings = config.borrow_and_update().clone();
                let wanted = selection(&settings);
                if wanted != attempted {
                    attempted = wanted;
                    // Free the old model's memory before loading the new one.
                    drop(engine.take());
                    (engine, idle) = load_engine(&settings, &status, &ready).await;
                }
            }
        }
    }
}

fn selection(settings: &Config) -> asr::Selection {
    asr::Selection::new(settings.engine, settings.language_for(settings.engine))
}

/// Downloads (on first use) and loads a model, and returns it with the resulting status,
/// which it also reports. A failed load is retried at the next dictation.
async fn load_engine(
    settings: &Config,
    status: &mpsc::UnboundedSender<Status>,
    ready: &Status,
) -> (Option<AsrEngine>, Status) {
    let _ = status.send(Status::LoadingModel);
    let progress = status.clone();
    let model = settings.engine;
    let result = AsrEngine::load(model, settings.language_for(model), move |p| {
        let _ = progress.send(Status::Downloading(p));
    })
    .await;
    let (engine, after) = match result {
        Ok(engine) => (Some(engine), ready.clone()),
        Err(err) => {
            tracing::error!(?model, "Failed to load model: {err:#}");
            (None, Status::LoadFailed(format!("{err:#}")))
        }
    };
    let _ = status.send(after.clone());
    (engine, after)
}

/// One dictation from shortcut press to shortcut press, typing text as it is recognized.
async fn dictate(
    engine: &AsrEngine,
    settings: &Config,
    typer: &mut Typer,
    hotkey: &mut Hotkey,
) -> Result<()> {
    let mut dictation = engine
        .start_dictation(settings.language_for(settings.engine), settings.revise)
        .await?;
    let (mic, pump) = start_microphone(&dictation, settings.microphone.as_deref())?;
    let mut out = LiveOutput::new(typer, settings.revise).await?;
    let mut observe = tokio::time::interval(OBSERVE_INTERVAL);

    // Recording: until the shortcut is pressed again.
    loop {
        tokio::select! {
            _ = observe.tick() => out.typer.observe(),
            event = hotkey.next() => match event {
                Some(HotkeyEvent::Pressed) => break,
                Some(HotkeyEvent::Released) => out.release().await?,
                // Nothing is read while recording, but its keys are down now.
                Some(HotkeyEvent::ReadAloud) => out.hold(),
                None => bail!("Lost connection to the shortcut"),
            },
            _ = out.hold_expired() => out.release().await?,
            piece = dictation.next() => match piece {
                Some(piece) => out.push(piece?).await?,
                None => break,
            },
        }
    }

    // Stopping: close the microphone, then type what the model still has buffered.
    out.hold();
    mic.stop();
    pump.await?;
    dictation.end_audio();
    loop {
        tokio::select! {
            event = hotkey.next() => match event {
                Some(HotkeyEvent::Released) => out.release().await?,
                Some(HotkeyEvent::ReadAloud) => out.hold(),
                _ => {}
            },
            _ = out.hold_expired() => out.release().await?,
            piece = dictation.next() => match piece {
                Some(piece) => out.push(piece?).await?,
                None => break,
            },
        }
    }
    out.wait_and_flush().await?;
    tracing::info!("Dictation stopped");
    Ok(())
}

/// Types recognized text live, but holds it back while the shortcut keys are still down:
/// otherwise the held Ctrl+Alt would turn the typed letters into shortcuts. Partials of
/// the phrase in progress are typed as far as they are stable, and the finished phrase
/// corrects them (`revise`).
struct LiveOutput<'a> {
    typer: &'a mut Typer,
    ledger: Ledger,
    stabilizer: Stabilizer,
    held_until: Option<Instant>,
}

impl<'a> LiveOutput<'a> {
    async fn new(typer: &'a mut Typer, revise: bool) -> Result<Self> {
        typer.begin().await?;
        let max_delete = typer.max_delete();
        let mut out = Self {
            typer,
            ledger: Ledger::new(revise, max_delete),
            stabilizer: Stabilizer::default(),
            held_until: None,
        };
        out.hold();
        Ok(out)
    }

    /// Called on the shortcut's key events, which are not changes to the typed text.
    fn hold(&mut self) {
        self.typer.accept_input();
        self.held_until = Some(Instant::now() + RELEASE_TIMEOUT);
    }

    async fn release(&mut self) -> Result<()> {
        self.typer.accept_input();
        self.held_until = None;
        self.flush().await
    }

    /// Resolves when the hold times out; never while nothing is held.
    async fn hold_expired(&self) {
        match self.held_until {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    }

    async fn push(&mut self, event: AsrEvent) -> Result<()> {
        match event {
            AsrEvent::Piece(piece) => {
                eprint!("{piece}");
                self.ledger.append(&piece);
            }
            AsrEvent::Partial(partial) => {
                let stable = self.stabilizer.update(&partial);
                self.ledger.set_phrase(&stable);
            }
            AsrEvent::Final(phrase) => {
                if !phrase.is_empty() {
                    eprint!(" {phrase}");
                }
                self.ledger.set_phrase(&phrase);
                self.ledger.end_phrase();
                self.stabilizer.reset();
            }
        }
        let _ = std::io::stderr().flush();
        if self.held_until.is_none() {
            self.flush().await?;
        }
        Ok(())
    }

    async fn wait_and_flush(mut self) -> Result<()> {
        if self.held_until.is_some() {
            self.hold_expired().await;
        }
        self.release().await
    }

    async fn flush(&mut self) -> Result<()> {
        let typer = &*self.typer;
        let Some(edit) = self.ledger.edit(|| typer.untouched()) else {
            return Ok(());
        };
        self.typer.backspace(edit.delete).await?;
        // A skipped character would make later Backspaces reach text that isn't ours.
        if !edit.insert.is_empty() && !self.typer.type_text(&edit.insert).await? {
            self.ledger.freeze();
        }
        Ok(())
    }
}

/// Opens the microphone and forwards its audio into the dictation.
/// Stopping or dropping the returned microphone ends the pump task.
fn start_microphone(
    dictation: &Dictation,
    device: Option<&str>,
) -> Result<(audio::Microphone, JoinHandle<()>)> {
    let input = dictation.input();
    let (pcm_tx, mut pcm_rx) = mpsc::channel::<Vec<i16>>(32);
    let pump = tokio::spawn(async move {
        while let Some(chunk) = pcm_rx.recv().await {
            if let Err(err) = input.push(&chunk) {
                tracing::error!(%err, "Failed to pass audio to the ASR");
                break;
            }
        }
    });
    let mic = audio::Microphone::start(device, pcm_tx)?;
    Ok((mic, pump))
}

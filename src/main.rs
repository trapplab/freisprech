// Windows: a GUI app, so starting it opens no console window. Started from a terminal,
// `attach_parent_console` connects to it for log and CLI output.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod asr;
mod audio;
mod config;
mod controller;
mod download;
mod hotkey;
mod install;
#[cfg(target_os = "linux")]
mod ipc;
mod language;
mod license;
mod logging;
mod revise;
mod selection;
mod speech;
mod tray;
mod typer;
mod ui;
mod update;
#[cfg(target_os = "linux")]
mod x11;

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::sync::{mpsc, watch};

use asr::AsrEngine;
use config::Config;
use typer::Typer;

/// Local dictation assistant: Ctrl+Alt+D starts/stops, speech is typed live. Ctrl+Alt+F
/// reads the selected text aloud.
/// Without options it runs in the background with a tray icon.
#[derive(Parser)]
struct Cli {
    /// Open the settings window on start
    #[arg(long)]
    settings: bool,

    /// Start/stop dictation in the running instance – for a custom shortcut on
    /// desktops without the GlobalShortcuts portal (GNOME before 48)
    #[cfg(target_os = "linux")]
    #[arg(long)]
    toggle: bool,

    /// Read the selected text aloud in the running instance, or stop reading – for a custom
    /// shortcut like --toggle
    #[cfg(target_os = "linux")]
    #[arg(long, conflicts_with = "toggle")]
    speak: bool,

    /// Print the licenses of Freisprech and the software it contains
    #[arg(long)]
    licenses: bool,

    /// Remove the installed copy, its menu entry and autostart (model, settings and logs
    /// stay)
    #[arg(long)]
    uninstall: bool,

    /// Test: only transcribe an audio file and print the text (raw PCM, 16 kHz, mono, s16le;
    /// e.g. `ffmpeg -i in.wav -ar 16000 -ac 1 -f s16le in.pcm`)
    #[arg(long)]
    file: Option<PathBuf>,

    /// With --file: feed the file in real time instead of as fast as possible
    #[arg(long)]
    realtime: bool,

    /// Test: dictate from the microphone until Enter, print the text instead of typing it,
    /// and save the audio as the model received it (format as for --file)
    #[arg(long, value_name = "FILE")]
    record: Option<PathBuf>,

    /// With --file or --record: language instead of the setting, e.g. `en`, `de-DE`,
    /// `auto` (detect from speech) or `system` (system language). With --speak-text: `en`,
    /// `de`, … or `auto` (detect from the text)
    #[arg(long, value_name = "CODE")]
    language: Option<String>,

    /// With --file or --record: speech model instead of the setting
    #[arg(long, value_enum)]
    engine: Option<asr::Model>,

    /// Test: only type this text, without speech recognition
    #[arg(long, value_name = "TEXT")]
    type_text: Option<String>,

    /// With --type-text: seconds to wait, to switch to another window
    #[arg(long, default_value_t = 3)]
    type_delay: u64,

    /// Test: only read this text aloud
    #[arg(long, value_name = "TEXT")]
    speak_text: Option<String>,
}

fn main() -> Result<()> {
    #[cfg(windows)]
    attach_parent_console();
    let cli = Cli::parse();
    if cli.licenses {
        // A reader that stops early (`| head`) is not an error.
        let _ = std::io::stdout().write_all(
            concat!(include_str!("../LICENSE"), "\n", include_str!("../THIRD-PARTY-LICENSES.txt"))
                .as_bytes(),
        );
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if cli.toggle || cli.speak {
        let command = if cli.speak { ipc::Command::Speak } else { ipc::Command::Toggle };
        anyhow::ensure!(ipc::send(command), "Freisprech is not running");
        return Ok(());
    }
    speech::limit_threads();
    let _log_guard = logging::init()?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log_dir = %logging::log_dir().display(), "Start");

    let result = if cli.uninstall {
        uninstall()
    } else if cli.file.is_some()
        || cli.record.is_some()
        || cli.type_text.is_some()
        || cli.speak_text.is_some()
    {
        tokio::runtime::Runtime::new()?.block_on(run_test_mode(&cli))
    } else {
        run_app(cli.settings)
    };
    if let Err(err) = &result {
        tracing::error!("{err:#}");
    }
    result
}

/// Windows: a GUI app has no console of its own. Started from a terminal, write logs,
/// `--help` and test output there; otherwise (menu, autostart) only the log file is used.
#[cfg(windows)]
fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // Fails without a parent console, which is fine.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Normal operation: controller thread in the background, tray + settings on the main thread.
fn run_app(show_settings: bool) -> Result<()> {
    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (settings_tx, settings_rx) = mpsc::unbounded_channel();
    #[cfg(target_os = "linux")]
    {
        if ipc::send(ipc::Command::Settings) {
            tracing::info!("Already running – opened its settings");
            return Ok(());
        }
        if let Err(err) = ipc::listen(command_tx, settings_tx) {
            tracing::warn!("Control via --toggle and --speak not available: {err:#}");
        }
    }
    #[cfg(not(target_os = "linux"))]
    drop((command_tx, settings_tx));

    let config = Config::load();
    let (config_tx, config_rx) = watch::channel(config.clone());
    let (status_tx, status_rx) = mpsc::unbounded_channel();
    let controller = controller::spawn(config_rx, command_rx, status_tx);
    let result = ui::run(config, config_tx, status_rx, settings_rx, show_settings);
    controller.shutdown();
    install::spawn_after_exit();
    Ok(result?)
}

fn uninstall() -> Result<()> {
    #[cfg(target_os = "linux")]
    anyhow::ensure!(
        !ipc::send(ipc::Command::Settings),
        "Freisprech is running – use Uninstall in the settings window that just opened"
    );
    #[cfg(windows)]
    install::stop_other_instances();
    install::uninstall()?;
    install::spawn_after_exit();
    println!("Freisprech uninstalled. Model, settings and logs were kept.");
    Ok(())
}

async fn run_test_mode(cli: &Cli) -> Result<()> {
    let config = Config::load();
    if cli.file.is_some() || cli.record.is_some() {
        let model = cli.engine.unwrap_or(config.engine);
        let language = cli.language.as_deref().unwrap_or(config.language_for(model));
        let engine = AsrEngine::load(model, language, |_| {}).await?;
        if let Some(path) = &cli.file {
            println!("{}", transcribe_file(&engine, language, path, cli.realtime).await?);
        }
        if let Some(path) = &cli.record {
            let microphone = config.microphone.as_deref();
            println!("{}", record(&engine, language, microphone, path).await?);
        }
    }
    if let Some(text) = &cli.type_text {
        #[cfg(target_os = "linux")]
        install::register_app().await?;
        let mut typer = Typer::connect().await?;
        countdown(cli.type_delay).await;
        typer.type_text(text).await?;
    }
    if let Some(text) = &cli.speak_text {
        let language = cli.language.as_deref().unwrap_or(&config.speech_language);
        let voice = config.speech_voice.as_deref();
        speech::speak(text.clone(), language, voice, Default::default(), |_| {}).await?;
    }
    Ok(())
}

async fn transcribe_file(
    engine: &AsrEngine,
    language: &str,
    path: &Path,
    realtime: bool,
) -> Result<String> {
    let dictation = engine.start_dictation(language, false).await?;
    let input = dictation.input();
    let bytes = std::fs::read(path)?;
    let samples: Vec<i16> = bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    for chunk in samples.chunks(asr::SAMPLE_RATE as usize / 10) {
        input.push(chunk)?;
        if realtime {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    dictation.finish().await
}

/// Dictates from the microphone until Enter, showing the text as it is recognized, and
/// saves the audio that went into the model.
async fn record(
    engine: &AsrEngine,
    language: &str,
    microphone: Option<&str>,
    path: &Path,
) -> Result<String> {
    let file = File::create(path).with_context(|| format!("Cannot create {}", path.display()))?;
    let mut file = BufWriter::new(file);
    let mut dictation = engine.start_dictation(language, false).await?;
    let input = dictation.input();
    let (pcm_tx, mut pcm_rx) = mpsc::channel::<Vec<i16>>(32);
    let pump = tokio::spawn(async move {
        while let Some(chunk) = pcm_rx.recv().await {
            input.push(&chunk)?;
            let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
            file.write_all(&bytes)?;
        }
        file.flush()?;
        anyhow::Ok(())
    });
    let mic = audio::Microphone::start(microphone, pcm_tx)?;

    eprintln!("Recording – press Enter to stop");
    let mut enter = tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new()));
    loop {
        tokio::select! {
            _ = &mut enter => break,
            piece = dictation.next() => match piece {
                Some(event) => {
                    match event? {
                        asr::AsrEvent::Piece(piece) => eprint!("{piece}"),
                        asr::AsrEvent::Final(phrase) if !phrase.is_empty() => eprint!(" {phrase}"),
                        asr::AsrEvent::Final(_) => {}
                        asr::AsrEvent::Partial(_) => {}
                    }
                    let _ = std::io::stderr().flush();
                }
                None => break,
            },
        }
    }
    mic.stop();
    pump.await??;
    let text = dictation.finish().await?;
    eprintln!("\nSaved to {}", path.display());
    Ok(text)
}

async fn countdown(seconds: u64) {
    for s in (1..=seconds).rev() {
        eprint!("\rTyping in {s} s – click into the target window now … ");
        let _ = std::io::stderr().flush();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    eprintln!("\rTyping …{:40}", "");
}

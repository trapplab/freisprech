//! Model files: downloaded on first use into `~/.freisprech/`, and kept only if their
//! SHA-256 matches.

use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

/// A file of a model, downloaded once into the model directory and kept only if its
/// SHA-256 matches.
#[derive(Debug, PartialEq, Eq)]
pub struct ModelFile {
    /// Path in the model directory, with `/` between folders.
    pub name: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// Where a backend keeps the files of a model.
pub fn model_dir(backend: &str, model: &str) -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("No home directory")?
        .join(".freisprech")
        .join(backend)
        .join(model))
}

/// Lists the files whose SHA-256 was checked, as `<sha256>  <name>` lines, so the hashes
/// are computed once and not on every start.
const VERIFIED: &str = "verified.sha256";
/// Longest wait for the next piece of a download before giving up.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Downloads every file that is missing or doesn't match its SHA-256, reporting progress
/// in percent of all bytes still to download.
pub async fn download_missing(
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
        if let Some(folder) = target.parent() {
            fs::create_dir_all(folder)?;
        }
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

/// Download progress on the command line, like the Foundry Local samples. Without a
/// terminal (started from the desktop), every 10 % goes to the log instead.
pub struct DownloadProgress {
    terminal: bool,
    /// Last reported value: tenths of a percent on a terminal, else tens.
    shown: Option<u32>,
}

impl DownloadProgress {
    const BAR_WIDTH: usize = 30;

    pub fn new() -> Self {
        Self {
            terminal: std::io::stderr().is_terminal(),
            shown: None,
        }
    }

    pub fn update(&mut self, percent: f64) {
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
    pub fn done() {
        if std::io::stderr().is_terminal() {
            eprintln!();
        }
    }
}

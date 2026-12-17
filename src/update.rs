//! Update check against GitHub releases, and installing their executable.

use std::cmp::Ordering;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::install;

const LATEST_RELEASE: &str = "https://api.github.com/repos/trapplab/freisprech/releases/latest";
const RELEASES: &str = "https://api.github.com/repos/trapplab/freisprech/releases?per_page=100";

/// A release newer than the running version.
#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    /// Web page with the release notes.
    pub page: String,
    download: String,
    size: u64,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

/// The latest allowed release, if it is newer than the running version.
pub async fn check(include_prereleases: bool) -> Result<Option<Release>> {
    let url = if include_prereleases {
        RELEASES
    } else {
        LATEST_RELEASE
    };
    let response = client()?
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("Failed to check for updates")?;
    let bytes = response.bytes().await?;
    let releases = if include_prereleases {
        serde_json::from_slice(&bytes).context("Unexpected answer from GitHub")?
    } else {
        vec![serde_json::from_slice(&bytes).context("Unexpected answer from GitHub")?]
    };
    let Some(latest) = newest_release(releases, env!("CARGO_PKG_VERSION"), include_prereleases)
    else {
        return Ok(None);
    };
    let name = asset_name();
    let asset = latest
        .assets
        .into_iter()
        .find(|asset| asset.name == name)
        .with_context(|| format!("Release {} has no {name} for this system", latest.tag_name))?;
    Ok(Some(Release {
        version: latest.tag_name,
        page: latest.html_url,
        download: asset.browser_download_url,
        size: asset.size,
    }))
}

/// Downloads the release and installs it over the installed copy. Returns the installed
/// path, to be started once this process has exited.
pub async fn install(release: Release) -> Result<PathBuf> {
    tracing::info!(version = release.version, "Downloading update");
    let data = client()?
        .get(&release.download)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("Failed to download the update")?
        .bytes()
        .await
        .context("Failed to download the update")?;
    anyhow::ensure!(
        data.len() as u64 == release.size,
        "Download incomplete: {} of {} bytes",
        data.len(),
        release.size
    );
    tokio::task::spawn_blocking(move || install::install_update(&data, &release.version)).await?
}

fn client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        // GitHub's API rejects requests without one.
        .user_agent(concat!("freisprech/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .build()
}

/// As named by the release workflow, e.g. `freisprech-windows-x86_64.exe`.
fn asset_name() -> String {
    use std::env::consts::{ARCH, EXE_SUFFIX, OS};
    format!("freisprech-{OS}-{ARCH}{EXE_SUFFIX}")
}

fn newest_release(
    releases: Vec<GithubRelease>,
    current: &str,
    include_prereleases: bool,
) -> Option<GithubRelease> {
    let current = Version::parse(current)?;
    releases
        .into_iter()
        .filter(|release| !release.draft && (include_prereleases || !release.prerelease))
        .filter_map(|release| Some((Version::parse(&release.tag_name)?, release)))
        .filter(|(version, _)| version > &current)
        .max_by(|(left, _), (right, _)| left.cmp(right))
        .map(|(_, release)| release)
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct Version {
    core: [u64; 3],
    prerelease: Option<Vec<Identifier>>,
}

#[derive(Debug, Clone, Eq, Ord, PartialEq, PartialOrd)]
enum Identifier {
    Numeric(u64),
    Text(String),
}

impl Version {
    fn parse(version: &str) -> Option<Self> {
        let version = version.trim_start_matches('v');
        let version = version
            .split_once('+')
            .map_or(version, |(version, _)| version);
        let (core, prerelease) = version
            .split_once('-')
            .map_or((version, None), |(core, prerelease)| {
                (core, Some(prerelease))
            });
        let mut numbers = core.split('.').map(str::parse);
        let core = [
            numbers.next()?.ok()?,
            numbers.next()?.ok()?,
            numbers.next()?.ok()?,
        ];
        if numbers.next().is_some() {
            return None;
        }
        let prerelease = match prerelease {
            Some(prerelease) => Some(
                prerelease
                    .split('.')
                    .map(|identifier| {
                        if identifier.is_empty()
                            || !identifier
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '-')
                        {
                            return None;
                        }
                        Some(match identifier.parse() {
                            Ok(number) => Identifier::Numeric(number),
                            Err(_) => Identifier::Text(identifier.to_owned()),
                        })
                    })
                    .collect::<Option<Vec<_>>>()?,
            ),
            None => None,
        };
        Some(Self { core, prerelease })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(left), Some(right)) => left.cmp(right),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github_release(tag: &str, prerelease: bool, draft: bool) -> GithubRelease {
        GithubRelease {
            tag_name: tag.to_owned(),
            html_url: String::new(),
            draft,
            prerelease,
            assets: Vec::new(),
        }
    }

    #[test]
    fn semantic_version_precedence_includes_prereleases() {
        let versions = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-beta",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1-alpha",
        ];
        for pair in versions.windows(2) {
            assert!(
                Version::parse(pair[0]) < Version::parse(pair[1]),
                "{pair:?}"
            );
        }
        assert_eq!(Version::parse("v1.2.3+build.4"), Version::parse("1.2.3"));
    }

    #[test]
    fn stable_channel_ignores_prereleases_and_drafts() {
        let releases = vec![
            github_release("2.0.0", false, true),
            github_release("1.2.0-rc1", true, false),
            github_release("1.1.0", false, false),
        ];
        let latest = newest_release(releases, "1.0.0", false).unwrap();
        assert_eq!(latest.tag_name, "1.1.0");
    }

    #[test]
    fn prerelease_channel_selects_newest_allowed_version() {
        let releases = vec![
            github_release("1.1.0-beta.2", true, false),
            github_release("1.1.0-alpha.1", true, false),
            github_release("1.1.0-rc.1", true, false),
            github_release("invalid", true, false),
        ];
        let latest = newest_release(releases, "1.0.0", true).unwrap();
        assert_eq!(latest.tag_name, "1.1.0-rc.1");
    }
}

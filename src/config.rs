//! User settings, stored as TOML in the config directory.

use std::path::PathBuf;

use anyhow::Result;
use serde::de::IntoDeserializer;
use serde::{Deserialize, Deserializer, Serialize};

use crate::asr::Model;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Language hint for the ASR, e.g. "de"; "auto" = detect from speech, "system" = system language.
    pub language: String,
    /// Input device name; `None` = system default.
    pub microphone: Option<String>,
    /// Speech model. An unknown one (from a newer version) falls back to the default
    /// without discarding the other settings.
    #[serde(deserialize_with = "model_or_default")]
    pub engine: Model,
    /// Whether Freisprech may correct the words it typed itself while a phrase is
    /// recognized (live text for Parakeet); off: Parakeet types each phrase once.
    pub revise: bool,
    /// Whether update checks include GitHub pre-releases.
    pub prerelease_updates: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: crate::language::DETECT.into(),
            microphone: None,
            engine: Model::default(),
            revise: true,
            prerelease_updates: false,
        }
    }
}

fn model_or_default<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Model, D::Error> {
    let name = String::deserialize(deserializer)?;
    Ok(
        Model::deserialize(name.as_str().into_deserializer()).unwrap_or_else(
            |err: serde::de::value::Error| {
                tracing::warn!(name, %err, "Unknown speech model, using the default");
                Model::default()
            },
        ),
    )
}

impl Config {
    /// Linux: `~/.config/freisprech/config.toml`, Windows: `%APPDATA%\freisprech\config.toml`.
    fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_default()
            .join("freisprech")
            .join("config.toml")
    }

    /// Falls back to defaults if the file is missing or unreadable.
    pub fn load() -> Self {
        let path = Self::path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str(&text).unwrap_or_else(|err| {
            tracing::warn!(path = %path.display(), %err, "Invalid configuration, using defaults");
            Self::default()
        })
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, toml::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_model_keeps_the_other_settings() {
        let config: Config = toml::from_str("language = \"de\"\nengine = \"future-model\"\n").unwrap();
        assert_eq!(config.language, "de");
        assert_eq!(config.engine, Model::default());
        assert!(!config.prerelease_updates);
        assert!(config.revise);
    }

    #[test]
    fn model_round_trips() {
        let config = Config {
            engine: Model::ParakeetUltra,
            prerelease_updates: true,
            ..Config::default()
        };
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
    }
}

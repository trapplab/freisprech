//! User settings, stored as TOML in the config directory.

use std::path::PathBuf;

use anyhow::Result;
use serde::de::IntoDeserializer;
use serde::{Deserialize, Deserializer, Serialize};

use crate::asr::{Backend, Model};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Language hint for the ASR, e.g. "de"; "auto" = detect from speech, "system" = system language.
    pub language: String,
    /// The language for TinyASR, which can't detect it: like `language`, but not "auto".
    pub tinyasr_language: String,
    /// Input device name; `None` = system default.
    pub microphone: Option<String>,
    /// Speech model. An unknown one (from a newer version) falls back to the default
    /// without discarding the other settings.
    #[serde(deserialize_with = "model_or_default")]
    pub engine: Model,
    /// The model last used on each backend that was switched away from.
    #[serde(deserialize_with = "known_models")]
    pub last_models: Vec<Model>,
    /// Whether Freisprech may correct the words it typed itself while a phrase is
    /// recognized (live text for Parakeet and TinyASR); off: they type each phrase once.
    pub revise: bool,
    /// Language of the text that is read aloud, e.g. "de"; "auto" = detect from the text.
    pub speech_language: String,
    /// Preferred voice, used for texts in its language; `None` or an unknown one = the
    /// default voice of the language.
    pub speech_voice: Option<String>,
    /// Whether update checks include GitHub pre-releases.
    pub prerelease_updates: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: crate::language::DETECT.into(),
            tinyasr_language: crate::language::SYSTEM.into(),
            microphone: None,
            engine: Model::default(),
            last_models: Vec::new(),
            revise: true,
            speech_language: crate::language::DETECT.into(),
            speech_voice: None,
            prerelease_updates: false,
        }
    }
}

fn model_or_default<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Model, D::Error> {
    let name = String::deserialize(deserializer)?;
    Ok(known_model(&name).unwrap_or_default())
}

fn known_models<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Model>, D::Error> {
    let names = Vec::<String>::deserialize(deserializer)?;
    Ok(names.iter().filter_map(|name| known_model(name)).collect())
}

fn known_model(name: &str) -> Option<Model> {
    Model::deserialize(name.into_deserializer())
        .inspect_err(|err: &serde::de::value::Error| {
            tracing::warn!(name, %err, "Ignoring unknown speech model");
        })
        .ok()
}

impl Config {
    /// The language setting that applies to `model`.
    pub fn language_for(&self, model: Model) -> &str {
        if model.detects_language() {
            &self.language
        } else {
            &self.tinyasr_language
        }
    }

    /// Sets the language for the chosen model.
    pub fn set_language(&mut self, language: &str) {
        let setting = if self.engine.detects_language() {
            &mut self.language
        } else {
            &mut self.tinyasr_language
        };
        *setting = language.to_owned();
    }

    /// Switches to the model last used on `backend`, or else its first one.
    pub fn set_backend(&mut self, backend: Backend) {
        let current = self.engine.backend();
        if backend == current {
            return;
        }
        let last = self.last_models.iter().copied().find(|m| m.backend() == backend);
        let Some(model) = last.or_else(|| backend.models().next()) else {
            return;
        };
        self.last_models.retain(|m| m.backend() != current);
        self.last_models.push(self.engine);
        self.engine = model;
    }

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
    fn each_backend_keeps_its_last_model() {
        // A file from before models were remembered.
        let mut config: Config = toml::from_str("engine = \"sherpa-nemotron\"\n").unwrap();
        config.set_backend(Backend::TinyAsr);
        assert_eq!(config.engine, Model::TinyAsr);
        let text = toml::to_string_pretty(&config).unwrap();
        let mut config: Config = toml::from_str(&text).unwrap();
        config.set_backend(Backend::Foundry);
        config.set_backend(Backend::Sherpa);
        assert_eq!(config.engine, Model::SherpaNemotron);

        // The latest choice counts, not the first one remembered.
        config.engine = Model::ParakeetUltra;
        config.set_backend(Backend::Sherpa);
        assert_eq!(config.engine, Model::ParakeetUltra);
        config.set_backend(Backend::Foundry);
        config.set_backend(Backend::Sherpa);
        assert_eq!(config.engine, Model::ParakeetUltra);
    }

    #[test]
    fn unknown_last_models_are_skipped() {
        let config: Config = toml::from_str(
            "language = \"de\"\nlast_models = [\"future-model\", \"sherpa-nemotron\"]\n",
        )
        .unwrap();
        assert_eq!(config.language, "de");
        assert_eq!(config.last_models, [Model::SherpaNemotron]);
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

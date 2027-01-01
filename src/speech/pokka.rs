//! Speech synthesis via pokka (`vendor/pokka-core`) with the model Pokka Mini.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, Result};
use pokka_core::chunking::default_max_tokens;
use pokka_core::{
    default_chunk_max_steps, filter_silence_stop, short_chunk_silence_samples, GenParams,
    PokkaFrontend, Runtime, SilenceStopMonitor, StreamSilenceTrimmer, DEFAULT_FADE_SAMPLES,
    DEFAULT_PARAGRAPH_PAUSE_SAMPLES, DEFAULT_SENTENCE_PAUSE_SAMPLES, SAMPLE_RATE,
};

use super::playback::Playback;
use crate::download::{download_missing, model_dir, ModelFile};
use crate::license::License;

pub const LICENSE: License = License {
    name: "Apache-2.0",
    url: "https://huggingface.co/bgub/pokka",
};
/// Lists the source and licence of every voice.
pub const VOICES_URL: &str =
    "https://huggingface.co/bgub/pokka/blob/main/voices/ATTRIBUTION.md";

/// Files of bgub/pokka (Apache-2.0), pinned to a Hugging Face commit.
macro_rules! file {
    ($name:expr, $size:literal, $sha256:literal) => {
        ModelFile {
            name: $name,
            url: concat!(
                "https://huggingface.co/bgub/pokka/resolve/1d01f1defb43f71f35869675f0dd00be3a366ed1/pokka-mini-q8/",
                $name
            ),
            size: $size,
            sha256: $sha256,
        }
    };
}

/// The model with its pronunciation dictionaries.
const MODEL: &[ModelFile] = &[
    file!("model.safetensors", 151_480_484, "67bc4bab4f51d418e4252bb4cdacfe4f68e52df6de38977519cc12731d7d869c"),
    file!("config.json", 1_687, "315296e750449ce832c087687698a7d61ffd7b29407d9e45d9b91c1812931cdf"),
    file!("tokenizer-v5.json", 961_201, "631b948cc618319785a833f1d210b2d4c4278e7a2690cc0d559578e771036b46"),
    file!("assets/en_us.json.gz", 1_347_651, "321b89f9cb51f374bee52c06d29a12af8bace6319266568d37c61185163f99b0"),
    file!("assets/en_gb.json.gz", 1_425_942, "d428710d59953a0025471750112ba8c60f2e9c355d6127cc3341d49097242a55"),
    file!("assets/en_pos.bin.gz", 1_217_674, "bc01b62dbef62ebc5620f0b43671598dd4b2543bba663fc7e4ff4c46a21f5327"),
    file!("assets/fr_ipa.json.gz", 1_087_353, "48d90776a0cbcf27e947a4a48f24c73117ae3a2aba37d53ea1568740a9e3dae9"),
    file!("assets/ru_stress.json.gz", 2_319_790, "c90d5eb5144d828b1ba92b423ead39d18c765eef3060e3345f5afb5688539901"),
    file!("assets/zh_phrases.json.gz", 1_803_247, "b96fcd897a3e9c58260b51afbac017f6c9994fb1e1851205fc45f6a199a97837"),
];

/// A voice: a few seconds of a speaker, encoded for the model.
#[derive(Debug, PartialEq, Eq)]
pub struct Voice {
    /// Name in the settings file.
    pub id: &'static str,
    pub name: &'static str,
    /// Code of the language it speaks.
    pub language: &'static str,
    /// Decides the pronunciation.
    variety: Option<&'static str>,
    license: &'static str,
    file: ModelFile,
}

impl Voice {
    pub fn license(&self) -> License {
        License { name: self.license, url: VOICES_URL }
    }
}

macro_rules! voice {
    ($id:literal, $name:literal, $language:literal, $variety:expr, $license:literal, $size:literal, $sha256:literal) => {
        Voice {
            id: $id,
            name: $name,
            language: $language,
            variety: $variety,
            license: $license,
            file: file!(concat!("voices/presets/", $id, ".safetensors"), $size, $sha256),
        }
    };
}

/// The first voice of a language is its default. The model's Japanese voices are left out:
/// Japanese needs a dictionary that the Rust library doesn't have.
#[rustfmt::skip]
pub const VOICES: &[Voice] = &[
    voice!("en-us-f", "English (US), female", "en", Some("en-US"), "CC0-1.0", 8_608, "be449ded6dae9556589dde9accdc56328596982e68df619246ee73a526fd2989"),
    voice!("en-us-f2", "English (US), female 2", "en", Some("en-US"), "CC-BY-4.0", 8_616, "b47676c4fb205cb32ae8b869f8787d30d54c2ded50cd62e2a0730eb6b257ab5a"),
    voice!("en-us-m", "English (US), male", "en", Some("en-US"), "CC-BY-4.0", 7_112, "c6087d75fbc9541d9a7697be533c83bc1f32cb2960104d879ecab9a6cdc207f5"),
    voice!("en-us-m2", "English (US), male 2", "en", Some("en-US"), "CC-BY-4.0", 8_616, "602350dde103ab48ba053445220bbbf92c23f1a3854cf4f312ee56c93b738247"),
    voice!("en-gb-f", "English (UK), female", "en", Some("en-GB"), "CC-BY-4.0", 8_608, "a751f195ef83bce4785d766a00def0a60134a8dc4699115de21ad01098ae3497"),
    voice!("en-gb-m", "English (UK), male", "en", Some("en-GB"), "CC-BY-4.0", 8_608, "4c4d727291d330dc415f79d0b247a0d00ca6677477eb75eb9fc30677f5159f1f"),
    voice!("en-gb-m2", "English (UK), male 2", "en", Some("en-GB"), "CC0-1.0", 8_608, "151a3a720d9350896836b28ef1ecafd3e61956b8bc072d43d31fbe1b6c9925b1"),
    voice!("en-gb-m3", "English (UK), male 3", "en", Some("en-GB"), "CC-BY-4.0", 6_296, "bf5104d9a2a7984f06797330b73848f049da648324b34b21afc5704e338b7d2c"),
    voice!("en-au-m", "English (Australia), male", "en", Some("en-AU"), "CC-BY-4.0", 8_608, "55945123010e36f855275dfdda94ac04ca15f609497daad2ef555a25b3fef396"),
    voice!("en-intl-f", "English (international), female", "en", Some("en-US"), "CC0-1.0", 8_608, "46e70765937a0d45d8a5e59133f45fec5f53676e48c603828c97f83a7b5c13b8"),
    voice!("en-intl-m", "English (international), male", "en", Some("en-US"), "CC0-1.0", 8_616, "2882f57827e82754390c290779cac03889acde3407a97132f44e582796eab0b5"),
    voice!("de", "German, male", "de", None, "CC-BY-4.0", 8_064, "ae3b7cd063d6e46017d70959df4f44ddc490850fa3519c76105e3f3490f08949"),
    voice!("fr", "French, female", "fr", None, "CC-BY-4.0", 8_056, "a58e1569d61615b6ee6ae48aa056803d665b25b8410e0bbcf7aaa403a100d006"),
    voice!("es", "Spanish, female", "es", None, "CC-BY-4.0", 8_624, "287ce6401fcf41cd360a6396a89200ef327c99a036b8200f37f299bf1df0113c"),
    voice!("es-m", "Spanish, male", "es", None, "CC-BY-4.0", 8_624, "9ab9640f3fac9adf05f9907c8b01f0c81a928f1fac09db6e4378f669cabfc6f1"),
    voice!("it", "Italian, female", "it", None, "CC-BY-4.0", 8_616, "679f524fe0769eb3428b3fc3ad2fe53ce3591c514bb44804a65a704597390140"),
    voice!("pt", "Portuguese, male", "pt", None, "CC-BY-4.0", 8_624, "aa40e47ef166b881b024610d92178f53052787a0915748ae0533231f1c4d0fee"),
    voice!("cs", "Czech, female", "cs", None, "CC-BY-4.0", 8_600, "5d13434450fb7aec5ecc6e247b5f42595e785e9e1e0914864de981dba593e779"),
    voice!("uk", "Ukrainian, female", "uk", None, "Apache-2.0", 8_584, "535c1d68a21f67aa22550fc5009871597b36f57b7b258ac15d2e036ee54f4099"),
    voice!("ru", "Russian, male", "ru", None, "CC-BY-4.0", 8_616, "dfd2c49b874690cab695c092841577facddf1063d36a2c009642852f34d17783"),
    voice!("ru-f", "Russian, female", "ru", None, "CC-BY-4.0", 8_624, "2f5ef3e780ac2237c9b8bbee7a078979db67bf267f956a0d16363f615a2fd3c6"),
    voice!("ar", "Arabic, female", "ar", Some("ar-MSA"), "CC-BY-4.0", 8_624, "7cd2e8bf1fd64ee7e47c80219743727228f167bb92a3137eaad19eb292c3b87d"),
    voice!("fa", "Persian, female", "fa", None, "CC0-1.0", 8_568, "a833a0831d6aead58444c5a7dd1129a2ea5dec3543ac988719a14bff5df32ee4"),
    voice!("hi", "Hindi, female", "hi", None, "CC-BY-4.0", 8_592, "143362e6ece2635639f54adcc57bd1920c9fe2497087d3bccb70d70b7a67762b"),
    voice!("hi-m", "Hindi, male", "hi", None, "CC-BY-4.0", 8_584, "e64ce90eedf07c4950ccc3dd25dc087e1619e18a4f05e0ba82c3fad12e0a6d56"),
    voice!("zh", "Chinese (Mandarin), female", "zh", None, "Apache-2.0", 8_584, "ac9671f4f53fc58dc59d0d48b495043d9fea882678dc3a10547a15b78a501b2f"),
    voice!("ko", "Korean, male", "ko", None, "CC-BY-4.0", 8_616, "25680205d3c3cdc4ff418db7b933719a036a5147e675441df437c59316688881"),
    voice!("ko-f", "Korean, female", "ko", None, "CC-BY-4.0", 7_344, "92e967f29a475d6794d9d37f1828f2fa189dc04b0da66957182defb7d3fd5459"),
];

/// Downloads the model and the voice on first use (reporting progress in percent) and
/// returns their directory.
pub async fn download(voice: &Voice, on_progress: impl FnMut(f64)) -> Result<PathBuf> {
    // A download goes on when its reading was stopped; the next one waits for it.
    static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _running = RUNNING.lock().await;

    let dir = model_dir("pokka", "mini-1.1-q8")?;
    let files: Vec<&ModelFile> = MODEL.iter().chain([&voice.file]).collect();
    download_missing(&dir, &files, on_progress).await?;
    Ok(dir)
}

fn load_failed(err: String) -> anyhow::Error {
    anyhow!("Failed to load the voice model: {err}")
}

/// The loaded model with the voices that are downloaded.
pub struct Speaker {
    runtime: Runtime,
    frontend: PokkaFrontend,
}

impl Speaker {
    /// Loads the model from `dir`, which takes a fraction of a second.
    pub fn load(dir: &Path) -> Result<Self> {
        Ok(Self {
            runtime: Runtime::new(dir, false, "cpu").map_err(load_failed)?,
            frontend: PokkaFrontend::from_bundle_dir(dir).map_err(load_failed)?,
        })
    }

    /// Reads `text` aloud. Blocks until everything was heard or `stop` is set.
    pub fn speak(&self, text: &str, voice: &Voice, stop: &AtomicBool) -> Result<()> {
        let Self { runtime, frontend } = self;
        let (_, latents) = runtime.resolve_voice(voice.id, None).map_err(load_failed)?;
        let mut playback = Playback::start(SAMPLE_RATE as u32, stop)?;

        let max_tokens = default_max_tokens(voice.language);
        let parts = frontend.split_text_for_tts(text, voice.language, voice.variety, max_tokens);
        for (i, (part, paragraph_end)) in parts.iter().enumerate() {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            // The model makes up words for punctuation alone, such as "...".
            if !part.contains(char::is_alphanumeric) {
                continue;
            }
            let tokens = frontend.encode(voice.language, part, voice.variety);
            let params = GenParams {
                max_steps: default_chunk_max_steps(tokens.len()),
                seed: GenParams::default().seed + i as u64,
                ..GenParams::default()
            };
            let mut monitor =
                short_chunk_silence_samples(part, tokens.len()).map(SilenceStopMonitor::new);
            let mut trimmer = StreamSilenceTrimmer::new(DEFAULT_FADE_SAMPLES);
            let mut result = Ok(true);
            runtime
                .stream(&tokens, latents, &params, |pcm| {
                    let (pcm, go_on) = filter_silence_stop(&mut monitor, pcm);
                    if let Some(pcm) = trimmer.push(pcm) {
                        result = playback.push(&pcm);
                    }
                    go_on && matches!(result, Ok(true))
                })
                .map_err(|err| anyhow!("Speech synthesis failed: {err}"))?;
            if !result? {
                break;
            }
            if let Some(pcm) = trimmer.finish() {
                playback.push(&pcm)?;
            }
            if i + 1 < parts.len() {
                let pause = if *paragraph_end {
                    DEFAULT_PARAGRAPH_PAUSE_SAMPLES
                } else {
                    DEFAULT_SENTENCE_PAUSE_SAMPLES
                };
                playback.push(&vec![0.0; pause])?;
            }
        }
        playback.finish()
    }
}

# Freisprech

**Dictate into any app with local AI.**

Local dictation assistant for Linux and Windows. **Ctrl+Alt+D** starts and stops dictation, **Ctrl+Alt+F** reads selected text aloud. Speech is recognized **offline** with [Foundry Local](https://github.com/microsoft/foundry-local) and NVIDIA Nemotron ASR, and typed into the focused text field while you are still speaking. As an alternative, [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) runs Parakeet Ultra or Nemotron, and [tinyasr](https://github.com/dkaraush/tinyasr) runs the small TinyASR models. The app runs in the background with a tray icon.

## Usage

1. Download the file for your system from the [releases](https://github.com/trapplab/freisprech/releases) and start it:
   - Linux: `freisprech-linux-x86_64`. The browser drops the executable bit, so run `chmod +x freisprech-linux-x86_64` first (or tick "Executable" in the file properties).
   - Windows: `freisprech-windows-x86_64.exe`. It is not signed, so SmartScreen warns: *More info → Run anyway*.
2. On first start:
   - On Linux, confirm two desktop dialogs: the keyboard shortcuts and permission to type.
   - The model (about 760 MB) is downloaded once. Progress is shown in the tray tooltip, the settings window, the log and, when started from one, the terminal.
3. **Ctrl+Alt+D** starts dictation, pressing **Ctrl+Alt+D** again stops it.

The language is detected from speech, so you can switch languages while dictating. In the settings you can fix it to one language or to the *System language* (Linux `LANG`, Windows regional format); a fixed language only recognizes that language.

### Speech models

In the settings, **Backend** and **Speech model** choose the model. It is downloaded on first use and loaded instead of the previous one. Each backend remembers the model you last used with it.

| Backend | Model | Typing | Download |
|---|---|---|---|
| Foundry Local | Nemotron 3.5 streaming (default) | live, while you speak | about 760 MB |
| sherpa-onnx | Parakeet Ultra, 25 European languages | live with correction (see below), or per phrase | about 670 MB |
| sherpa-onnx | Nemotron 3.5 streaming (1120 ms) | live, while you speak | about 680 MB |
| tinyasr | TinyASR, one fixed language | live with correction (see below), or per sentence | about 35 MB per language group |

Parakeet Ultra detects the language itself and ignores the language setting. The two Nemotron entries are different exports of the same model, so each is downloaded separately.

TinyASR can't detect the language, so it has its own **Language** setting, which starts as the *System language* and is kept apart from the one of the other models. A dictation recognizes only that language. The language groups are English/Russian/Ukrainian, French/German, Spanish/Italian/Portuguese, Dutch/Swedish/Danish, Polish/Czech and Turkish; choosing a language from another group downloads and loads that one.

**Live correction** (settings, on by default): while you speak, Parakeet recognizes the phrase again and again and types the words that two passes agree on. At each pause the finished phrase replaces them: Freisprech presses Backspace over the words it typed itself in that phrase (at most 80 characters, 30 on Wayland) and types the correction. It never deletes text of a finished phrase or text it didn't type. It stops correcting for the rest of the dictation once a character couldn't be typed on the keyboard layout, on X11 once the focus has moved, and on Windows also once you pressed a key or used the mouse; Wayland doesn't report focus or input. With live correction off, Parakeet types each phrase once, after the pause. TinyASR works the same way, sentence by sentence. Nemotron is not affected.

### Read text aloud

Select text in any app and press **Ctrl+Alt+F** to hear it, press it again to stop. Starting a dictation stops it too. The model, Pokka Mini (about 160 MB), is downloaded on first use and runs offline on the CPU.

The **Read aloud** tab of the settings chooses the language and the voice. By default the language is detected from the text; a chosen voice is then used for texts in its language. Pokka Mini speaks German, English, French, Spanish, Italian, Portuguese, Czech, Ukrainian, Russian, Arabic, Persian, Hindi, Chinese and Korean.

- **Linux:** the text comes from the primary selection (what a middle click pastes). If that is turned off in the desktop, there is nothing to read.
- **Windows:** the app in front is asked to copy with Ctrl+Insert; afterwards the clipboard gets its previous content back. Apps that don't copy on Ctrl+Insert don't work.

### Settings

The settings are available from the tray icon, and on Linux also by starting the program a second time or from the app menu. Quit via the tray menu, or without a tray via the button in the settings window.

### Install, autostart, uninstall

The downloaded file runs from wherever it is, no installer needed. To keep it, use the **General** tab of the settings:

- **Install** in the settings copies the app to a fixed location, adds it to the app menu and restarts it from there.
- **Check for updates** in the settings looks for a newer stable release on GitHub. Enable **Pre-releases** to also receive alpha, beta and release-candidate versions. **Update** downloads it, replaces the installed copy (installs it if there is none) and restarts the app. To update by hand instead, quit the running app first, then start the new download and click **Install**.
- **Start at login** starts the installed copy in the tray at login. It is only available once installed.
- **Uninstall** in the settings of the installed copy removes the app, its menu entry, autostart and the unpacked native libraries. The model, settings and logs stay; see [Files](#files) to remove them too. On Windows the app can also be removed under *Settings → Apps → Installed apps*.

Everything goes into the user's home folder, no admin rights needed.

| Option | Purpose |
|---|---|
| `--settings` | Open the settings window on start |
| `--licenses` | Print the licenses of Freisprech and the software it contains |
| `--uninstall` | Uninstall like the button in the settings (on Linux, quit the running app first) |
| `--toggle` | Linux only: start/stop dictation in the running instance (fallback if the desktop offers no global shortcut) |
| `--speak` | Linux only: read the selected text aloud in the running instance, or stop reading (the same fallback) |
| `--file <pcm>` | Test: transcribe a file (16 kHz, mono, s16le) |
| `--record <pcm>` | Test: dictate until Enter, print the text and save the audio as the model received it, for `--file` |
| `--language <code>` | With `--file` or `--record`: language instead of the setting, e.g. `en`, `de-DE`, `auto` (not with TinyASR), `system` |
| `--engine <model>` | With `--file` or `--record`: speech model instead of the setting: `nemotron`, `parakeet-ultra`, `sherpa-nemotron`, `tiny-asr` |
| `--type-text <text>` | Test: type text without speech recognition |
| `--speak-text <text>` | Test: read this text aloud; `--language` overrides the setting |

## System requirements

| System | Status |
|---|---|
| KDE Plasma 6 (Wayland) | works, tested on Fedora 44 |
| Ubuntu 26.04, Debian 13 (GNOME ≥ 48, Wayland) | should work, untested |
| X11 desktops (e.g. Xfce, as on Kali Linux) | should work, untested: fixed shortcuts Ctrl+Alt+D and Ctrl+Alt+F, typing via XTEST |
| Ubuntu 24.04, Debian 12 and older (Wayland) | not supported: they lack the GlobalShortcuts portal or keyboard input via libei |
| Windows | compiles, untested |

The Linux binary needs glibc ≥ 2.35. Debian's GNOME has no tray by default.

## Files

| What | Linux | Windows |
|---|---|---|
| Installed app | `~/.local/bin/freisprech` | `%LOCALAPPDATA%\Programs\Freisprech\freisprech.exe` |
| Menu entry | `~/.local/share/applications/io.github.trapplab.Freisprech.desktop` (created on every start, points to the installed copy if there is one) | Start menu shortcut `Freisprech`, entry under *Installed apps* (registry `HKCU\…\Uninstall\Freisprech`) |
| Autostart | `~/.config/autostart/io.github.trapplab.Freisprech.desktop` | registry value `Freisprech` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` |
| Settings | `~/.config/freisprech/config.toml` | `%APPDATA%\freisprech\` |
| Logs | `~/.local/share/freisprech/logs/` | `%LOCALAPPDATA%\freisprech\logs\` |
| Native libraries (unpacked by the app) | `~/.local/share/freisprech/native/` | `%LOCALAPPDATA%\freisprech\native\` |
| Model cache | `~/.freisprech/` (sherpa-onnx models in `sherpa/`, TinyASR in `tinyasr/`, Pokka in `pokka/`) | `%USERPROFILE%\.freisprech\` (sherpa-onnx models in `sherpa\`, TinyASR in `tinyasr\`, Pokka in `pokka\`) |

## Development

```bash
scripts/fetch-native.sh     # native Foundry engine into native/ (Windows: .ps1)
cargo run --release                 # development, uses native/ in the project
scripts/build-linux.sh              # release: single file in dist/, built in a Debian 12 container
cargo build --release --features bundle-native   # release for Windows, run on Windows
```

A development build downloads the prebuilt static sherpa-onnx libraries (about 25 MB) from its GitHub release. `fetch-native.sh`/`.ps1` also fetch them into `native/sherpa/` and check their SHA-256; the release builds use that copy (`SHERPA_ONNX_ARCHIVE_DIR`).

`vendor/tinyasr/` and `vendor/pokka-core/` are copies of the tinyasr and pokka libraries (both Apache-2.0); their `Cargo.toml` says which version it is and why it is copied.

On Fedora the build needs `alsa-lib-devel` and `libxkbcommon-devel`, and `build-linux.sh` additionally needs `podman`.

The `bundle-native` feature embeds the native libraries (86 MB) zstd-compressed into the binary (about 50 MB in total). They are unpacked on first start.

## Release

Changes are listed in [`CHANGELOG.md`](CHANGELOG.md) under `Unreleased` as they are made. For a release, turn `Unreleased` into the new version, bump the version in `Cargo.toml`, commit, and push a matching tag:

```bash
git tag 0.2.0 && git push origin 0.2.0
```

Or let an agent do all of it: the skill [`bump-version`](.agents/skills/bump-version/SKILL.md) takes the version, updates `Cargo.toml`, `Cargo.lock` and `CHANGELOG.md`, verifies the build, commits, and pushes `main` and the tag.

The workflow [`.github/workflows/release.yml`](.github/workflows/release.yml) then builds the Linux and Windows binaries and creates a GitHub release with `SHA256SUMS`, using the version's section of `CHANGELOG.md` as release notes. It aborts if the tag does not match `Cargo.toml` or the changelog has no entries for it. Tags with a suffix such as `0.2.0-rc1` are marked as pre-releases. The workflow can also be started manually under *Actions → Release → Run workflow*; it then only builds (results as artifacts) without creating a release.

## Licenses

Freisprech itself is licensed under the [MIT License](LICENSE). The software it contains (Rust crates, ONNX Runtime, sherpa-onnx, Foundry Local and others) keeps its own licenses, listed with their full texts in [`THIRD-PARTY-LICENSES.txt`](THIRD-PARTY-LICENSES.txt); `freisprech --licenses` prints them too. After a change of `Cargo.lock` or `scripts/fetch-native.sh`, `scripts/third-party-licenses.py` writes that file again.

### Models

The models are not part of Freisprech: the app downloads them from their publishers. The settings show the license next to each backend, model and voice; a click opens its source.

- NVIDIA Nemotron 3.5 ASR Streaming 0.6B: OpenMDW-1.1. The sherpa-onnx variant is k2-fsa's int8 ONNX export ([Hugging Face](https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-1120ms-int8-2026-06-11)).
- Parakeet Ultra: created by Moondream (M87 Labs) from NVIDIA's Parakeet TDT 0.6B v3, CC BY 4.0. Freisprech downloads the int8 ONNX conversion made by [Marmalade STT](https://github.com/maxwhipw/marmalade-stt-android) (modified: converted and quantized, no retraining).
- TinyASR: Apache-2.0 ([Hugging Face](https://huggingface.co/TelegramMessenger/TinyASR)).
- Pokka Mini: Apache-2.0 ([Hugging Face](https://huggingface.co/bgub/pokka)), includes Kyutai's Mimi (CC BY 4.0). Each voice has its own license (CC0, CC BY 4.0 or Apache-2.0); the sources are listed in its [voice attribution](https://huggingface.co/bgub/pokka/blob/main/voices/ATTRIBUTION.md). The German voice is Thorsten Müller's Thorsten-Voice, CC BY 4.0.
- Silero VAD (pause detection for Parakeet and TinyASR): Silero Team, MIT, for Parakeet in the sherpa-onnx export.

## Notes

- **Linux:** On Wayland the shortcut and typing go through the XDG portals (GlobalShortcuts, RemoteDesktop + libei), on X11 through a key grab and the XTEST extension. Only one instance runs at a time: starting a second one opens the settings of the first.

# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.7.1] - 2027-01-02

### Fixed

- Reading aloud no longer makes up words for punctuation without text, such as "...".
- On Wayland, starting no longer fails at random with "Compositor provided no keyboard
  device", and the desktop no longer asks for the keyboard permission again because of it.

## [0.7.0] - 2027-01-01

### Added

- Read selected text aloud with Ctrl+Alt+F, offline with Pokka Mini in 14 languages (about
  160 MB, downloaded on first use). Language and voice are in the new "Read aloud" tab of
  the settings. On Wayland the desktop asks once to confirm the new shortcut.
- `--speak` (Linux) does the same from a custom shortcut.
- The settings show the license of every backend, model and voice.
- `--licenses` prints the licenses of the software Freisprech contains, which are also in
  `THIRD-PARTY-LICENSES.txt`.

### Changed

- Installation, autostart and updates moved to the "General" tab of the settings.

## [0.6.1] - 2026-12-30

### Fixed

- Linux (Wayland): a long sentence typed at once made the desktop close the keyboard
  connection. Long text is now sent in parts.
- Linux (Wayland): after the desktop closed the keyboard connection, every dictation
  failed with "Device has no ei_text" until a restart. The next dictation now reconnects.

## [0.6.0] - 2026-12-30

### Added

- Live correction for Parakeet Ultra: words appear while you speak and are corrected
  with Backspace at each pause. Only text Freisprech typed in the phrase is touched.
  Can be turned off in the settings.
- TinyASR as a third backend: about 35 MB per language group and quick to load. It
  recognizes one fixed language, which has its own setting. Live correction works with it.
- Each backend remembers its last speech model when you switch between backends.

## [0.5.0] - 2026-12-17

### Added

- An opt-in update channel for alpha, beta and release-candidate versions.
- sherpa-onnx as a second backend, with Parakeet Ultra (typed per phrase) and Nemotron.
  Backend and speech model are chosen in the settings.
- `--engine <model>` for `--file` and `--record`.

### Changed

- A model that fails to download or load no longer stops the app; the next dictation
  tries again.

## [0.4.0] - 2026-12-17

### Changed

- Foundry Local 2.5.0 stable release instead of a nightly build.

## [0.3.2] - 2026-11-04

### Fixed

- Windows: no console window opens; started from a terminal, it still logs there.

## [0.3.1] - 2026-10-02

### Added

- X11 sessions (e.g. Xfce): shortcut via a key grab, typing via XTEST.

## [0.3.0] - 2026-09-28

### Added

- Update check in the settings: installs a newer release and restarts.

## [0.2.0] - 2026-09-28

### Added

- `--record <file>`: dictate and save the audio for `--file`.
- `--language <code>` for `--file` and `--record`.
- *System language* as an option in the language setting.
- Microphone levels in the log.

### Changed

- Quiet microphones are amplified.
- Silent channels are no longer mixed in.

### Fixed

- The end of the last word was cut off when stopping.

## [0.1.1] - 2026-09-27

### Added

- **Install** in the settings copies the app to a fixed location (Linux `~/.local/bin`,
  Windows `%LOCALAPPDATA%\Programs\Freisprech`), adds it to the app menu and restarts it
  from there. On Windows it also appears under *Installed apps*.
- **Start at login** in the settings, once the app is installed.
- **Uninstall** in the settings and the `--uninstall` option. The model, settings and logs
  stay.

### Changed

- On Linux the menu entry points to the installed copy if there is one.

## [0.1.0] - 2026-09-27

### Added

- First release: offline dictation into any app with **Ctrl+Alt+D**, using Foundry Local
  and NVIDIA Nemotron ASR, typed live while speaking.
- Tray icon and settings window with language and microphone.
- Linux (Wayland, via the XDG portals) and Windows single-file binaries.

[Unreleased]: https://github.com/trapplab/freisprech/compare/0.7.1...HEAD
[0.7.1]: https://github.com/trapplab/freisprech/compare/0.7.0...0.7.1
[0.7.0]: https://github.com/trapplab/freisprech/compare/0.6.1...0.7.0
[0.6.1]: https://github.com/trapplab/freisprech/compare/0.6.0...0.6.1
[0.6.0]: https://github.com/trapplab/freisprech/compare/0.5.0...0.6.0
[0.5.0]: https://github.com/trapplab/freisprech/compare/0.4.0...0.5.0
[0.4.0]: https://github.com/trapplab/freisprech/compare/0.3.2...0.4.0
[0.3.2]: https://github.com/trapplab/freisprech/compare/0.3.1...0.3.2
[0.3.1]: https://github.com/trapplab/freisprech/compare/0.3.0...0.3.1
[0.3.0]: https://github.com/trapplab/freisprech/compare/0.2.0...0.3.0
[0.2.0]: https://github.com/trapplab/freisprech/compare/0.1.1...0.2.0
[0.1.1]: https://github.com/trapplab/freisprech/compare/0.1.0...0.1.1
[0.1.0]: https://github.com/trapplab/freisprech/releases/tag/0.1.0

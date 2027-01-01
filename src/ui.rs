//! Tray icon plus settings window. Runs as an iced daemon: it starts without a window,
//! and closing the window (X, Esc, "Close", on Windows also minimize) only hides it.
//! Quitting is only offered in the tray menu, like KeePass.

use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use iced::keyboard::{self, key};
use iced::time::Instant;
use iced::widget::{
    button, checkbox, column, container, pick_list, progress_bar, row, rule, space, text,
};
use iced::{border, window, Alignment, Element, Length, Size, Subscription, Task, Theme};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::UnboundedReceiverStream;

use crate::asr;
use crate::audio;
use crate::config::Config;
use crate::controller::Status;
use crate::install;
use crate::language;
use crate::license::License;
use crate::logging;
use crate::speech;
use crate::tray::{Tray, TrayEvent};
use crate::update;

/// Thickness of the progress bars.
const BAR_GIRTH: f32 = 6.0;
/// One sweep of the busy bar, there and back.
const BUSY_PERIOD: Duration = Duration::from_millis(1600);

/// Blocks on the UI event loop until the user quits. `settings_rx` asks to show the
/// settings window, e.g. when the app is started a second time.
pub fn run(
    config: Config,
    config_tx: watch::Sender<Config>,
    status_rx: mpsc::UnboundedReceiver<Status>,
    settings_rx: mpsc::UnboundedReceiver<()>,
    show_settings: bool,
) -> iced::Result {
    let init = Mutex::new(Some((config, config_tx, status_rx, settings_rx)));
    iced::daemon(
        move || {
            let (config, config_tx, status_rx, settings_rx) = init
                .lock()
                .expect("boot lock")
                .take()
                .expect("boot runs once");
            App::new(config, config_tx, status_rx, settings_rx, show_settings)
        },
        App::update,
        App::view,
    )
    .title(|_: &App, _| "Freisprech".to_owned())
    .subscription(App::subscription)
    .run()
}

#[derive(Debug, Clone)]
enum Message {
    Status(Status),
    Tray(TrayEvent),
    CloseRequested(window::Id),
    WindowClosed(window::Id),
    Resized(window::Id, Size),
    Key(keyboard::Event),
    /// Animation frame of the busy bar.
    Tick(Instant),
    Tab(Tab),
    Language(Language),
    Backend(asr::Backend),
    Engine(asr::Model),
    Microphone(Microphone),
    Revise(bool),
    SpeechLanguage(Language),
    Voice(Voice),
    /// Opens a web page, e.g. a licence.
    Open(&'static str),
    PrereleaseUpdates(bool),
    Autostart(bool),
    Install,
    /// Asks for confirmation first.
    Uninstall,
    UninstallConfirmed,
    UninstallCancelled,
    CheckUpdate,
    UpdateChecked(Result<Option<update::Release>, String>),
    ReleaseNotes,
    Update,
    /// The installed path of the new version.
    Updated(Result<std::path::PathBuf, String>),
    OpenLogDir,
    CloseWindow,
    Quit,
}

struct App {
    window: Option<window::Id>,
    tab: Tab,
    status: Status,
    config: Config,
    config_tx: watch::Sender<Config>,
    microphones: Vec<Microphone>,
    install: install::State,
    confirm_uninstall: bool,
    update: UpdateState,
    /// Last failed install, uninstall, autostart change or update.
    install_error: Option<String>,
    tray: Option<Tray>,
    /// Start and current frame of the busy bar animation.
    started: Instant,
    now: Instant,
}

impl App {
    fn new(
        config: Config,
        config_tx: watch::Sender<Config>,
        status_rx: mpsc::UnboundedReceiver<Status>,
        settings_rx: mpsc::UnboundedReceiver<()>,
        show_settings: bool,
    ) -> (Self, Task<Message>) {
        let (tray_tx, tray_rx) = mpsc::unbounded_channel();
        let tray = Tray::new(tray_tx)
            .inspect_err(|err| tracing::warn!("No tray icon available: {err:#}"))
            .ok();

        let mut app = Self {
            window: None,
            tab: Tab::Dictation,
            status: Status::Starting,
            config,
            config_tx,
            microphones: Vec::new(),
            install: install::State::default(),
            confirm_uninstall: false,
            update: UpdateState::Unchecked,
            install_error: None,
            tray,
            started: Instant::now(),
            now: Instant::now(),
        };
        let mut tasks = vec![
            Task::run(UnboundedReceiverStream::new(status_rx), Message::Status),
            Task::run(UnboundedReceiverStream::new(tray_rx), Message::Tray),
            Task::run(UnboundedReceiverStream::new(settings_rx), |()| {
                Message::Tray(TrayEvent::OpenSettings)
            }),
        ];
        // Without a tray there would be no way to reach the settings at all.
        if show_settings || app.tray.is_none() {
            tasks.push(app.open_settings());
        }
        (app, Task::batch(tasks))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        tracing::debug!(?message, "UI");
        match message {
            Message::Status(status) => {
                if let Some(tray) = &self.tray {
                    tray.set_status(&status);
                }
                self.status = status;
            }
            Message::Tray(TrayEvent::OpenSettings) => return self.open_settings(),
            Message::Tray(TrayEvent::Quit) | Message::Quit => return iced::exit(),
            Message::CloseRequested(id) => return window::close(id),
            Message::WindowClosed(id) => {
                if self.window == Some(id) {
                    self.window = None;
                }
            }
            // Windows reports a minimized window as zero-sized: hide it like KeePass does.
            Message::Resized(id, size) if size.width == 0.0 || size.height == 0.0 => {
                return window::close(id)
            }
            Message::Resized(..) => {}
            Message::Key(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(key::Named::Escape),
                ..
            })
            | Message::CloseWindow => {
                if let Some(id) = self.window {
                    return window::close(id);
                }
            }
            Message::Key(_) => {}
            Message::Tick(now) => self.now = now,
            Message::Tab(tab) => self.tab = tab,
            Message::Language(language) => {
                self.config.set_language(language.code);
                self.apply_config();
            }
            Message::Backend(backend) => {
                self.config.set_backend(backend);
                self.apply_config();
            }
            Message::Engine(engine) => {
                self.config.engine = engine;
                self.apply_config();
            }
            Message::Microphone(microphone) => {
                self.config.microphone = microphone.0;
                self.apply_config();
            }
            Message::Revise(enabled) => {
                self.config.revise = enabled;
                self.apply_config();
            }
            Message::SpeechLanguage(language) => {
                self.config.speech_language = language.code.to_owned();
                self.apply_config();
            }
            Message::Voice(voice) => {
                self.config.speech_voice = voice.0.map(|voice| voice.id.to_owned());
                self.apply_config();
            }
            Message::Open(url) => open(url),
            Message::PrereleaseUpdates(enabled) => {
                self.config.prerelease_updates = enabled;
                self.update = UpdateState::Unchecked;
                self.apply_config();
            }
            Message::Autostart(enabled) => {
                let result = install::set_autostart(enabled);
                self.install = install::State::read();
                self.report(result);
            }
            Message::Install => match install::install() {
                // Continue as the installed copy.
                Ok(path) => {
                    install::relaunch_after_exit(&path);
                    return iced::exit();
                }
                Err(err) => self.report(Err(err)),
            },
            Message::Uninstall => self.confirm_uninstall = true,
            Message::UninstallCancelled => self.confirm_uninstall = false,
            Message::UninstallConfirmed => {
                self.confirm_uninstall = false;
                match install::uninstall() {
                    Ok(()) => return iced::exit(),
                    Err(err) => self.report(Err(err)),
                }
            }
            Message::CheckUpdate => {
                self.update = UpdateState::Checking;
                self.install_error = None;
                return Task::perform(update::check(self.config.prerelease_updates), |result| {
                    Message::UpdateChecked(result.map_err(|err| format!("{err:#}")))
                });
            }
            Message::UpdateChecked(Ok(Some(release))) => {
                self.update = UpdateState::Available(release)
            }
            Message::UpdateChecked(Ok(None)) => self.update = UpdateState::Latest,
            Message::ReleaseNotes => {
                if let UpdateState::Available(release) = &self.update {
                    open(&release.page);
                }
            }
            Message::Update => {
                if let UpdateState::Available(release) = &self.update {
                    let release = release.clone();
                    self.update = UpdateState::Downloading(release.version.clone());
                    self.install_error = None;
                    return Task::perform(update::install(release), |result| {
                        Message::Updated(result.map_err(|err| format!("{err:#}")))
                    });
                }
            }
            // Continue as the new version, like after installing.
            Message::Updated(Ok(path)) => {
                install::relaunch_after_exit(&path);
                return iced::exit();
            }
            Message::UpdateChecked(Err(err)) | Message::Updated(Err(err)) => {
                tracing::error!("{err}");
                self.update = UpdateState::Unchecked;
                self.install_error = Some(err);
            }
            Message::OpenLogDir => open(logging::log_dir()),
        }
        Task::none()
    }

    fn view(&self, _window: window::Id) -> Element<'_, Message> {
        column![
            text("Freisprech").size(22),
            text(self.status.describe()),
            self.progress(),
            row![
                self.tab(Tab::Dictation),
                self.tab(Tab::ReadAloud),
                self.tab(Tab::General),
            ]
            .spacing(10),
            rule::horizontal(1),
            match self.tab {
                Tab::Dictation => self.dictation(),
                Tab::ReadAloud => self.read_aloud(),
                Tab::General => self.general(),
            },
            space::vertical(),
            row![
                button("Open log folder").on_press(Message::OpenLogDir),
                space::horizontal(),
            ]
            .push(self.tray.is_none().then(|| button("Quit").on_press(Message::Quit)))
            .push(button("Close").on_press(Message::CloseWindow))
            .spacing(10),
            text(if self.tray.is_some() {
                "The app keeps running in the tray. To quit: right-click the tray icon → Quit."
            } else {
                "The app keeps running in the background. Starting it again (e.g. from the app menu) \
                 reopens this window."
            })
            .size(12),
        ]
        .spacing(14)
        .padding(20)
        .into()
    }

    fn tab(&self, tab: Tab) -> Element<'_, Message> {
        let style = if tab == self.tab { button::primary } else { button::text };
        let label = match tab {
            Tab::Dictation => "Dictation",
            Tab::ReadAloud => "Read aloud",
            Tab::General => "General",
        };
        button(label).style(style).on_press(Message::Tab(tab)).into()
    }

    fn dictation(&self) -> Element<'_, Message> {
        let engine = self.config.engine;
        let backend = engine.backend();
        let languages: Vec<Language> = LANGUAGES
            .iter()
            .filter(|l| engine.detects_language() || l.code != language::DETECT)
            .copied()
            .collect();
        let language = languages
            .iter()
            .find(|l| l.code == self.config.language_for(engine))
            .copied();
        let microphone = Microphone(self.config.microphone.clone());

        column![
            setting("Language", pick_list(languages, language, Message::Language)),
            setting(
                "Backend",
                licensed(
                    pick_list(asr::Backend::ALL, Some(backend), Message::Backend),
                    backend.license()
                )
            ),
            setting(
                "Speech model",
                licensed(
                    pick_list(
                        backend.models().collect::<Vec<_>>(),
                        Some(engine),
                        Message::Engine
                    ),
                    engine.license()
                )
            ),
            setting(
                "Microphone",
                pick_list(self.microphones.as_slice(), Some(microphone), Message::Microphone)
            ),
            setting(
                "Live correction",
                checkbox(self.config.revise)
                    .label("Type words while speaking and fix them with Backspace (Parakeet, TinyASR)")
                    .on_toggle(Message::Revise)
            ),
            setting("Shortcut", text(self.hotkey_hint("Ctrl+Alt+D", "--toggle"))),
        ]
        .spacing(14)
        .into()
    }

    fn read_aloud(&self) -> Element<'_, Message> {
        let detect = Language { code: language::DETECT, name: "Detect from the text" };
        let languages: Vec<Language> = std::iter::once(detect)
            .chain(speech::LANGUAGES.iter().map(|&(code, name)| Language { code, name }))
            .collect();
        let language = languages
            .iter()
            .find(|l| l.code == self.config.speech_language)
            .copied();
        // A fixed language offers its voices. Otherwise a voice is a preference for texts
        // in its language.
        let preferred = self.config.speech_voice.as_deref();
        let fixed = language.filter(|l| *l != detect);
        let voices: Vec<Voice> = fixed
            .is_none()
            .then_some(Voice(None))
            .into_iter()
            .chain(
                speech::VOICES
                    .iter()
                    .filter(|v| fixed.is_none_or(|l| l.code == v.language))
                    .map(|v| Voice(Some(v))),
            )
            .collect();
        let voice = Voice(match fixed {
            Some(language) => speech::find_voice(language.code, preferred),
            None => speech::VOICES.iter().find(|v| Some(v.id) == preferred),
        });
        let voice_license = voice.0.map_or(
            License { name: "depends on the voice", url: speech::VOICES_URL },
            speech::Voice::license,
        );

        column![
            setting("Language", pick_list(languages, language, Message::SpeechLanguage)),
            setting("Speech model", licensed(text("Pokka Mini"), speech::LICENSE)),
            setting(
                "Voice",
                licensed(pick_list(voices, Some(voice), Message::Voice), voice_license)
            ),
            setting("Shortcut", text(self.hotkey_hint("Ctrl+Alt+F", "--speak"))),
            text(
                "Select text in any app and press the shortcut to hear it. Press it again to \
                 stop. The model (about 160 MB) is downloaded on first use."
            )
            .size(12),
        ]
        .spacing(14)
        .into()
    }

    fn general(&self) -> Element<'_, Message> {
        column![
            setting("Installation", self.installation()),
            setting("Autostart", self.autostart()),
            setting(
                "Pre-releases",
                checkbox(self.config.prerelease_updates)
                    .label("Include alpha, beta and release candidates")
                    .on_toggle(Message::PrereleaseUpdates)
            ),
            setting("Version", self.version()),
            self.install_note(),
        ]
        .spacing(14)
        .into()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            window::close_requests().map(Message::CloseRequested),
            window::close_events().map(Message::WindowClosed),
            window::resize_events().map(|(id, size)| Message::Resized(id, size)),
            keyboard::listen().map(Message::Key),
            if self.window.is_some() && self.busy() {
                iced::time::every(Duration::from_millis(30)).map(Message::Tick)
            } else {
                Subscription::none()
            },
        ])
    }

    /// Where the app runs from, with the button to install or uninstall it.
    fn installation(&self) -> Element<'_, Message> {
        let (info, action) = if self.confirm_uninstall {
            (
                "Uninstall Freisprech?".to_owned(),
                row![
                    button("Uninstall")
                        .style(button::danger)
                        .on_press(Message::UninstallConfirmed),
                    button("Cancel").on_press(Message::UninstallCancelled),
                ]
                .spacing(10),
            )
        } else if self.install.running_installed {
            (
                format!("Installed in {}", home_relative(&self.install.running_from)),
                row![button("Uninstall").on_press(Message::Uninstall)],
            )
        } else {
            (
                format!("Running from {}", home_relative(&self.install.running_from)),
                row![button("Install").on_press(Message::Install)],
            )
        };
        row![text(info).width(Length::Fill), action]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
    }

    /// Autostart always runs the installed copy, so it needs one.
    fn autostart(&self) -> Element<'_, Message> {
        let label = if self.install.can_autostart {
            "Start at login"
        } else {
            "Start at login (install first)"
        };
        checkbox(self.install.autostart)
            .label(label)
            .on_toggle_maybe(self.install.can_autostart.then_some(Message::Autostart))
            .into()
    }

    /// The running version, with the buttons to check for and install a newer one.
    fn version(&self) -> Element<'_, Message> {
        let current = env!("CARGO_PKG_VERSION");
        let (info, action): (String, Element<'_, Message>) = match &self.update {
            UpdateState::Unchecked => (
                current.to_owned(),
                button("Check for updates").on_press(Message::CheckUpdate).into(),
            ),
            UpdateState::Checking => (current.to_owned(), button("Checking …").into()),
            UpdateState::Latest => (
                format!("{current} is the latest"),
                button("Check again").on_press(Message::CheckUpdate).into(),
            ),
            UpdateState::Available(release) => (
                format!("{} available", release.version),
                row![
                    button("What's new").on_press(Message::ReleaseNotes),
                    button("Update").style(button::success).on_press(Message::Update),
                ]
                .spacing(10)
                .into(),
            ),
            UpdateState::Downloading(version) => {
                (format!("Downloading {version} …"), button("Update").into())
            }
        };
        row![text(info).width(Length::Fill), action]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
    }

    fn install_note(&self) -> Option<Element<'_, Message>> {
        let note = if let Some(err) = &self.install_error {
            err.clone()
        } else if self.confirm_uninstall {
            "Removes the app, its menu entry and autostart. The model, settings and logs stay \
             (see README to remove them too)."
                .to_owned()
        } else {
            return None;
        };
        Some(text(note).size(12).into())
    }

    fn report(&mut self, result: anyhow::Result<()>) {
        self.install_error = result.err().map(|err| {
            tracing::error!("{err:#}");
            format!("{err:#}")
        });
    }

    /// Working on something that reports no progress of its own.
    fn busy(&self) -> bool {
        matches!(self.status, Status::Starting | Status::LoadingModel)
    }

    /// The model download reports percent; starting and loading only that they run.
    fn progress(&self) -> Option<Element<'_, Message>> {
        match self.status {
            Status::Downloading(percent) => {
                Some(progress_bar(0.0..=100.0, percent as f32).girth(BAR_GIRTH).into())
            }
            _ if self.busy() => Some(busy_bar(self.now.duration_since(self.started))),
            _ => None,
        }
    }

    fn open_settings(&mut self) -> Task<Message> {
        if let Some(id) = self.window {
            return window::gain_focus(id);
        }
        // Refresh on every open so newly plugged-in microphones show up.
        self.microphones = std::iter::once(Microphone(None))
            .chain(audio::input_devices().into_iter().map(|name| Microphone(Some(name))))
            .collect();
        self.install = install::State::read();
        self.confirm_uninstall = false;
        self.install_error = None;

        let (id, open) = window::open(window::Settings {
            size: Size::new(720.0, 580.0),
            resizable: false,
            // Wayland does not tell apps about minimizing, so there is nothing to hide on.
            minimizable: cfg!(windows),
            exit_on_close_request: false,
            #[cfg(target_os = "linux")]
            platform_specific: window::settings::PlatformSpecific {
                application_id: crate::controller::APP_ID.to_owned(),
                ..Default::default()
            },
            ..Default::default()
        });
        self.window = Some(id);
        open.discard()
    }

    /// `option` does the same as the shortcut `keys` on the command line.
    fn hotkey_hint(&self, keys: &str, option: &str) -> String {
        let missing = match self.status {
            Status::Ready { shortcut: false, .. } => true,
            Status::Ready { read_aloud: false, .. } => option == "--speak",
            _ => false,
        };
        if missing && cfg!(windows) {
            format!("{keys} is already taken by another program")
        } else if missing {
            format!(
                "Not available – create your own shortcut that runs \"{} {option}\"",
                std::env::current_exe().unwrap_or_default().display()
            )
        } else if desktop_binds_shortcuts() {
            format!("{keys} (can be changed in the desktop's keyboard settings)")
        } else {
            keys.to_owned()
        }
    }

    fn apply_config(&mut self) {
        self.config_tx.send_replace(self.config.clone());
        if let Err(err) = self.config.save() {
            tracing::error!("Failed to save settings: {err:#}");
        }
    }
}

/// Whether the shortcuts belong to the desktop (Wayland); on X11 and Windows they are fixed.
fn desktop_binds_shortcuts() -> bool {
    #[cfg(target_os = "linux")]
    return !crate::x11::is_session();
    #[cfg(not(target_os = "linux"))]
    false
}

/// A control followed by a chip with the licence of what it shows; a click opens it.
fn licensed<'a>(
    control: impl Into<Element<'a, Message>>,
    license: License,
) -> Element<'a, Message> {
    let chip = button(text(license.name).size(11))
        .padding([2, 8])
        .style(|theme: &Theme, status| {
            let palette = theme.extended_palette();
            let color = match status {
                button::Status::Hovered | button::Status::Pressed => palette.background.strong,
                _ => palette.background.weak,
            };
            button::Style {
                background: Some(color.color.into()),
                text_color: color.text,
                border: border::rounded(10),
                ..button::Style::default()
            }
        })
        .on_press(Message::Open(license.url));
    row![control.into(), chip]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
}

fn setting<'a>(label: &'a str, control: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    row![text(label).width(140), control.into()]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
}

/// Progress bar without a known end: a block sliding back and forth, styled like
/// iced's progress bar.
fn busy_bar<'a>(elapsed: Duration) -> Element<'a, Message> {
    // Widths in thousandths of the track.
    const BLOCK: u16 = 250;
    let phase = elapsed.as_secs_f32() / BUSY_PERIOD.as_secs_f32() % 1.0;
    let position = 1.0 - (2.0 * phase - 1.0).abs();
    let before = ((1000 - BLOCK) as f32 * position) as u16;
    let after = 1000 - BLOCK - before;

    // A portion of 0 would not count as fill, so keep a sliver.
    let gap = |portion: u16| space().width(Length::FillPortion(portion.max(1)));
    let block = container(space())
        .width(Length::FillPortion(BLOCK))
        .height(Length::Fill)
        .style(|theme: &Theme| {
            container::background(theme.extended_palette().primary.base.color)
                .border(border::rounded(2))
        });
    container(row![gap(before), block, gap(after)])
        .height(BAR_GIRTH)
        .style(|theme: &Theme| {
            container::background(theme.extended_palette().background.strong.color)
                .border(border::rounded(2))
        })
        .into()
}

/// `~/…` for paths in the home folder, as Linux users know them.
fn home_relative(path: &std::path::Path) -> String {
    let home = dirs::home_dir().filter(|_| cfg!(target_os = "linux"));
    match home.as_deref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => std::path::Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// Opens a folder in the file manager or a web page in the browser.
fn open(target: impl AsRef<std::ffi::OsStr>) {
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    if let Err(err) = std::process::Command::new(program).arg(target).spawn() {
        tracing::error!(%err, "Failed to open folder or web page");
    }
}

/// Where the update check in the settings stands. Failures show as `install_error`.
#[derive(Debug, Clone)]
enum UpdateState {
    Unchecked,
    Checking,
    Latest,
    Available(update::Release),
    /// Downloading and installing this version.
    Downloading(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tab {
    Dictation,
    ReadAloud,
    General,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Language {
    code: &'static str,
    name: &'static str,
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

/// A selection of the models' languages; codes as understood by Foundry Local and
/// TinyASR, which offers all but [`language::DETECT`].
const LANGUAGES: &[Language] = &[
    Language { code: language::DETECT, name: "Detect from speech" },
    Language { code: language::SYSTEM, name: "System language" },
    Language { code: "de", name: "German" },
    Language { code: "en", name: "English" },
    Language { code: "fr", name: "French" },
    Language { code: "es", name: "Spanish" },
    Language { code: "it", name: "Italian" },
    Language { code: "nl", name: "Dutch" },
    Language { code: "pl", name: "Polish" },
    Language { code: "pt", name: "Portuguese" },
    Language { code: "cs", name: "Czech" },
    Language { code: "sv", name: "Swedish" },
    Language { code: "da", name: "Danish" },
    Language { code: "tr", name: "Turkish" },
    Language { code: "uk", name: "Ukrainian" },
    Language { code: "ru", name: "Russian" },
];

/// A voice for reading aloud; `None` = the default one of the text's language.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Voice(Option<&'static speech::Voice>);

impl fmt::Display for Voice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.map_or("Automatic", |voice| voice.name))
    }
}

/// Input device name; `None` = system default.
#[derive(Debug, Clone, PartialEq)]
struct Microphone(Option<String>);

impl fmt::Display for Microphone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_deref().unwrap_or("System default"))
    }
}

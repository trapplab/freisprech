//! Wayland: the RemoteDesktop portal hands out a libei connection. If the compositor
//! offers `ei_text`, UTF-8 is sent as is; otherwise every character is mapped through
//! the compositor's keymap to a key press plus the modifiers (Shift, AltGr) it needs.

use std::future::Future;
use std::os::unix::net::UnixStream;
use std::pin::pin;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use ashpd::desktop::remote_desktop::{
    ConnectToEISOptions, DeviceType, RemoteDesktop, SelectDevicesOptions, StartOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode, Session};
use ashpd::enumflags2::BitFlags;
use reis::ei;
use reis::event::{Connection, Device, DeviceCapability, EiEvent};
use reis::tokio::EiConvertEventStream;
use tokio::time::{timeout, timeout_at, Instant};
use tokio_stream::StreamExt;
use xkbcommon::xkb;

/// How long the compositor gets to hand out the libei socket and complete the handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the compositor gets to announce its devices after the handshake.
const DEVICE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often [`repolled`] looks for an answer that arrived unnoticed.
const REPOLL_INTERVAL: Duration = Duration::from_millis(50);
/// After a keyboard shows up, wait this long in case a text-capable device follows.
const TEXT_DEVICE_GRACE: Duration = Duration::from_millis(300);
/// Most bytes of UTF-8 in one `ei_text` request. The compositor closes the connection on
/// a longer one.
const MAX_UTF8: usize = 254;
/// Pause between synthetic key strokes so slow applications keep up.
const KEY_DELAY: Duration = Duration::from_millis(3);

pub struct Typer {
    _portal: RemoteDesktop,
    session: Session<RemoteDesktop>,
    connection: Connection,
    events: EiConvertEventStream,
    device: Device,
    /// `None` when the device accepts UTF-8 text directly.
    keys: Option<KeyMap>,
    sequence: u32,
    /// The connection or the device is gone; [`Typer::begin`] opens a new one.
    lost: bool,
}

impl Typer {
    /// Opens the portal session. Only the very first call shows a permission dialog:
    /// the portal's restore token is kept in the config directory.
    pub async fn connect() -> Result<Self> {
        let token_file = dirs::config_dir()
            .unwrap_or_default()
            .join("freisprech")
            .join("remote-desktop.token");
        let token = std::fs::read_to_string(&token_file).ok();
        let restored = token.as_deref().map(str::trim);
        let (typer, new_token) = match Self::open(restored).await {
            Ok(opened) => opened,
            Err(err) if restored.is_some() => {
                // A new session replaces a stale permission instead of making the app
                // fail before its global shortcut is bound.
                tracing::warn!("Saved keyboard permission failed, asking again: {err:#}");
                let _ = std::fs::remove_file(&token_file);
                Self::open(None).await?
            }
            Err(err) => return Err(err),
        };
        if let Some(new_token) = new_token {
            std::fs::create_dir_all(token_file.parent().unwrap())?;
            std::fs::write(&token_file, new_token)?;
        }
        Ok(typer)
    }

    async fn open(restore_token: Option<&str>) -> Result<(Self, Option<String>)> {
        let portal = RemoteDesktop::new()
            .await
            .context("RemoteDesktop portal not available")?;
        let session = portal.create_session(CreateSessionOptions::default()).await?;
        portal
            .select_devices(
                &session,
                SelectDevicesOptions::default()
                    .set_devices(BitFlags::from_flag(DeviceType::Keyboard))
                    .set_persist_mode(PersistMode::ExplicitlyRevoked)
                    .set_restore_token(restore_token),
            )
            .await?
            .response()?;
        let selected = portal
            .start(&session, None, StartOptions::default())
            .await?
            .response()
            .context("Keyboard access was not granted")?;
        let new_token = selected.restore_token().map(str::to_owned);

        // Neither step has a timeout of its own.
        let (connection, mut events) = timeout(CONNECT_TIMEOUT, async {
            let fd = portal
                .connect_to_eis(&session, ConnectToEISOptions::default())
                .await
                .context(
                    "The desktop does not offer keyboard input via libei \
                     (requires a recent GNOME, e.g. Ubuntu 26.04 / Debian 13, or KDE Plasma 6)",
                )?;
            tracing::debug!("Connected to EIS");
            let socket = UnixStream::from(fd);
            socket.set_nonblocking(true)?;
            let context = ei::Context::new(socket)?;
            let handshake =
                repolled(context.handshake_tokio("freisprech", ei::handshake::ContextType::Sender))
                    .await?;
            anyhow::Ok(handshake)
        })
        .await
        .context("The desktop did not answer the keyboard connection – try starting again")??;

        let device = wait_for_device(&connection, &mut events).await?;
        let keys = if device.has_capability(DeviceCapability::Text) {
            tracing::info!("Typing via ei_text (UTF-8)");
            None
        } else {
            tracing::info!("Typing via keyboard keymap");
            Some(KeyMap::from_device(&device)?)
        };

        let typer = Self {
            _portal: portal,
            session,
            connection,
            events,
            device,
            keys,
            sequence: 0,
            lost: false,
        };
        Ok((typer, new_token))
    }

    /// Starts a dictation: connects again if the compositor has closed the connection,
    /// also in the time since the last dictation.
    pub async fn begin(&mut self) -> Result<()> {
        if !self.lost {
            if let Err(err) = self.handle_pending_events().await {
                tracing::warn!("{err:#}");
            }
        }
        if self.lost {
            tracing::info!("Connecting the keyboard again");
            let _ = self.session.close().await;
            *self = Self::connect().await?;
        }
        Ok(())
    }

    /// Returns `false` if a character could not be typed and was skipped.
    pub async fn type_text(&mut self, text: &str) -> Result<bool> {
        let device = self.start_emulating().await?;
        let mut complete = true;
        let result = self.send_text(&device, text, &mut complete).await;
        self.stop_emulating(&device, result)?;
        Ok(complete)
    }

    /// Presses Backspace `count` times.
    pub async fn backspace(&mut self, count: usize) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let device = self.start_emulating().await?;
        let result = self.send_backspace(&device, count).await;
        self.stop_emulating(&device, result)
    }

    async fn start_emulating(&mut self) -> Result<ei::Device> {
        self.handle_pending_events().await?;
        let device = self.device.device().clone();
        device.start_emulating(self.connection.serial(), self.sequence);
        self.sequence = self.sequence.wrapping_add(1);
        Ok(device)
    }

    fn stop_emulating(&self, device: &ei::Device, result: Result<()>) -> Result<()> {
        device.stop_emulating(self.connection.serial());
        result.and(self.flush())
    }

    async fn send_text(&self, device: &ei::Device, text: &str, complete: &mut bool) -> Result<()> {
        match &self.keys {
            None => {
                let text_iface = self
                    .device
                    .interface::<ei::Text>()
                    .context("Device has no ei_text")?;
                // One request per frame.
                for (i, part) in utf8_parts(text).enumerate() {
                    if i > 0 {
                        tokio::time::sleep(KEY_DELAY).await;
                    }
                    text_iface.utf8(part);
                    self.frame(device);
                    self.flush()?;
                }
            }
            Some(keys) => {
                for c in text.chars() {
                    let Some(stroke) = keys.lookup(c) else {
                        tracing::warn!(?c, "Character not reachable on the keyboard layout");
                        *complete = false;
                        continue;
                    };
                    self.stroke(device, &stroke)?;
                    tokio::time::sleep(KEY_DELAY).await;
                }
            }
        }
        Ok(())
    }

    async fn send_backspace(&self, device: &ei::Device, count: usize) -> Result<()> {
        let stroke = match &self.keys {
            None => None,
            Some(keys) => Some(
                keys.lookup_keysym(xkb::Keysym::BackSpace)
                    .context("No Backspace key on the keyboard layout")?,
            ),
        };
        for _ in 0..count {
            match &stroke {
                None => {
                    let text_iface = self
                        .device
                        .interface::<ei::Text>()
                        .context("Device has no ei_text")?;
                    let keysym = xkb::Keysym::BackSpace.raw();
                    // One keysym change per frame, as for keys.
                    text_iface.keysym(keysym, ei::keyboard::KeyState::Press);
                    self.frame(device);
                    text_iface.keysym(keysym, ei::keyboard::KeyState::Released);
                    self.frame(device);
                    self.flush()?;
                }
                Some(stroke) => self.stroke(device, stroke)?,
            }
            tokio::time::sleep(KEY_DELAY).await;
        }
        Ok(())
    }

    /// Presses and releases one key with its modifiers.
    fn stroke(&self, device: &ei::Device, stroke: &Stroke) -> Result<()> {
        let keyboard = self
            .device
            .interface::<ei::Keyboard>()
            .context("Device has no keyboard")?;
        // One key change per frame; several in one frame is a client bug in libei.
        for &m in &stroke.modifiers {
            keyboard.key(evdev(m), ei::keyboard::KeyState::Press);
            self.frame(device);
        }
        keyboard.key(evdev(stroke.key), ei::keyboard::KeyState::Press);
        self.frame(device);
        keyboard.key(evdev(stroke.key), ei::keyboard::KeyState::Released);
        self.frame(device);
        for &m in stroke.modifiers.iter().rev() {
            keyboard.key(evdev(m), ei::keyboard::KeyState::Released);
            self.frame(device);
        }
        self.flush()
    }

    /// Processes queued compositor events (pings, pause/disconnect) without blocking.
    async fn handle_pending_events(&mut self) -> Result<()> {
        let result = self.read_pending_events().await;
        self.lost |= result.is_err();
        result
    }

    async fn read_pending_events(&mut self) -> Result<()> {
        while let Ok(event) = timeout(Duration::ZERO, self.events.next()).await {
            match event.context("Compositor closed the connection")?? {
                EiEvent::Disconnected(d) => bail!("Compositor closed the connection: {:?}", d.reason),
                EiEvent::DevicePaused(e) if e.device == self.device => {
                    bail!("Compositor paused the keyboard")
                }
                EiEvent::DeviceRemoved(e) if e.device == self.device => {
                    bail!("Compositor removed the keyboard")
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn frame(&self, device: &ei::Device) {
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let micros = now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1_000;
        device.frame(self.connection.serial(), micros);
    }

    fn flush(&self) -> Result<()> {
        self.connection
            .flush()
            .map_err(|e| anyhow!("libei connection: {e}"))
    }
}

/// `text` in parts of at most [`MAX_UTF8`] bytes, cut between characters.
fn utf8_parts(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        let (part, rest) = text.split_at(text.floor_char_boundary(MAX_UTF8));
        text = rest;
        (!part.is_empty()).then_some(part)
    })
}

/// Waits for `future`, polling it again every [`REPOLL_INTERVAL`]. The event stream of reis
/// can go to sleep without a waker, and then never notices the compositor's answer:
/// <https://github.com/ids1024/reis/pull/35>. With KWin that hit almost every second connection.
async fn repolled<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    loop {
        if let Ok(output) = timeout(REPOLL_INTERVAL, future.as_mut()).await {
            return output;
        }
    }
}

/// Binds keyboard + text on every seat and returns the best resumed device.
async fn wait_for_device(connection: &Connection, events: &mut EiConvertEventStream) -> Result<Device> {
    let mut keyboard = None;
    let mut deadline = Instant::now() + DEVICE_TIMEOUT;
    loop {
        let event = match timeout_at(deadline, repolled(events.next())).await {
            Err(_) => break,
            Ok(None) => bail!("libei connection was closed"),
            Ok(Some(event)) => event?,
        };
        match event {
            EiEvent::SeatAdded(e) => {
                e.seat
                    .bind_capabilities(DeviceCapability::Keyboard | DeviceCapability::Text);
                connection.flush().map_err(|e| anyhow!("libei connection: {e}"))?;
            }
            EiEvent::DeviceResumed(e) => {
                if e.device.has_capability(DeviceCapability::Text) {
                    return Ok(e.device);
                }
                if keyboard.is_none() && e.device.has_capability(DeviceCapability::Keyboard) {
                    keyboard = Some(e.device);
                    deadline = Instant::now() + TEXT_DEVICE_GRACE;
                }
            }
            EiEvent::Disconnected(d) => bail!("Compositor closed the connection: {:?}", d.reason),
            _ => {}
        }
    }
    keyboard.context("Compositor provided no keyboard device")
}

/// libei uses evdev keycodes, xkb keycodes are offset by 8.
fn evdev(xkb_keycode: u32) -> u32 {
    xkb_keycode - 8
}

struct Stroke {
    key: u32,
    modifiers: Vec<u32>,
}

/// Reverse lookup character -> key + modifier keys in the compositor's keymap.
struct KeyMap {
    keymap: xkb::Keymap,
    /// Modifier mask bit and the key that sets it (e.g. Shift_L, ISO_Level3_Shift).
    modifier_keys: Vec<(xkb::ModMask, u32)>,
    lock_mask: xkb::ModMask,
}

impl KeyMap {
    fn from_device(device: &Device) -> Result<Self> {
        let km = device.keymap().context("Compositor sent no keymap")?;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        // SAFETY: the fd is a keymap memfd of `size` bytes sent by the compositor.
        let keymap = unsafe {
            xkb::Keymap::new_from_fd(
                &context,
                km.fd.try_clone()?,
                km.size as usize,
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::COMPILE_NO_FLAGS,
            )
        }?
        .context("Failed to read keymap")?;

        let mut modifier_keys: Vec<(xkb::ModMask, u32)> = Vec::new();
        for kc in keycodes(&keymap) {
            let mut state = xkb::State::new(&keymap);
            state.update_key(xkb::Keycode::new(kc), xkb::KeyDirection::Down);
            let mask = state.serialize_mods(xkb::STATE_MODS_DEPRESSED);
            if mask.count_ones() == 1 && !modifier_keys.iter().any(|(m, _)| *m == mask) {
                modifier_keys.push((mask, kc));
            }
        }
        let lock_mask = 1 << keymap.mod_get_index("Lock");

        Ok(Self {
            keymap,
            modifier_keys,
            lock_mask,
        })
    }

    fn lookup(&self, c: char) -> Option<Stroke> {
        self.lookup_keysym(match c {
            '\n' => xkb::Keysym::Return,
            '\t' => xkb::Keysym::Tab,
            _ => xkb::utf32_to_keysym(c as u32),
        })
    }

    fn lookup_keysym(&self, keysym: xkb::Keysym) -> Option<Stroke> {
        let layout = 0;

        // Prefer the key/level that needs the fewest modifiers; never rely on Caps Lock.
        let mut best: Option<(u32, xkb::ModMask)> = None;
        for kc in keycodes(&self.keymap) {
            let code = xkb::Keycode::new(kc);
            for level in 0..self.keymap.num_levels_for_key(code, layout) {
                if !self
                    .keymap
                    .key_get_syms_by_level(code, layout, level)
                    .contains(&keysym)
                {
                    continue;
                }
                let mut masks = [0; 8];
                let n = self
                    .keymap
                    .key_get_mods_for_level(code, layout, level, &mut masks);
                for &mask in &masks[..n] {
                    let better = best.is_none_or(|(_, m)| mask.count_ones() < m.count_ones());
                    if mask & self.lock_mask == 0 && better {
                        best = Some((kc, mask));
                    }
                }
            }
        }

        let (key, mask) = best?;
        let modifiers = (0..32)
            .map(|bit| 1 << bit)
            .filter(|bit| mask & bit != 0)
            .map(|bit| {
                self.modifier_keys
                    .iter()
                    .find(|(m, _)| *m == bit)
                    .map(|(_, kc)| *kc)
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Stroke { key, modifiers })
    }
}

fn keycodes(keymap: &xkb::Keymap) -> std::ops::RangeInclusive<u32> {
    keymap.min_keycode().raw()..=keymap.max_keycode().raw()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn answer_arriving_in_two_parts_is_noticed() {
        use std::io::Write;

        // ei_handshake.handshake_version(1): object, length, opcode, version.
        let mut message = 0u64.to_ne_bytes().to_vec();
        for word in [20u32, 0, 1] {
            message.extend(word.to_ne_bytes());
        }
        let (client, mut server) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let context = ei::Context::new(client).unwrap();
        let mut events = reis::tokio::EiEventStream::new(context).unwrap();

        server.write_all(&message[..10]).unwrap();
        // A task of its own, so that nothing but the stream wakes it.
        let reader = tokio::spawn(async move { matches!(repolled(events.next()).await, Some(Ok(_))) });
        tokio::time::sleep(Duration::from_millis(20)).await;
        server.write_all(&message[10..]).unwrap();
        let noticed = timeout(Duration::from_secs(5), reader).await;
        assert!(noticed.expect("answer not noticed").unwrap());
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        // 'ä' takes two bytes and would straddle the limit.
        let text = format!("{}{}", "a".repeat(MAX_UTF8 - 1), "ä€".repeat(200));
        let parts: Vec<&str> = utf8_parts(&text).collect();
        assert_eq!(parts.concat(), text);
        assert_eq!(parts[0].len(), MAX_UTF8 - 1);
        assert!(parts.iter().all(|p| (1..=MAX_UTF8).contains(&p.len())));
        assert_eq!(utf8_parts(&"a".repeat(MAX_UTF8)).count(), 1);
        assert_eq!(utf8_parts("").count(), 0);
    }
}

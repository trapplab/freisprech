//! X11: asks the owner of the PRIMARY selection for its text.

use std::time::{Duration, Instant};

use anyhow::{bail, Context as _, Result};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

use super::{MAX_BYTES, TIMEOUT};
use crate::x11;

const POLL: Duration = Duration::from_millis(5);

pub fn text() -> Result<String> {
    let (conn, root) = x11::connect()?;
    let atom = |name: &[u8]| anyhow::Ok(conn.intern_atom(false, name)?.reply()?.atom);
    let utf8 = atom(b"UTF8_STRING")?;
    let incr = atom(b"INCR")?;
    let property = atom(b"FREISPRECH_SELECTION")?;
    // The owner puts the text on a window of ours. It goes away with the connection.
    let window = conn.generate_id()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )?;
    conn.convert_selection(window, AtomEnum::PRIMARY.into(), utf8, property, CURRENT_TIME)?;
    conn.flush()?;

    let deadline = Instant::now() + TIMEOUT;
    let answer = loop {
        match conn.poll_for_event()? {
            Some(Event::SelectionNotify(event)) => break event,
            Some(_) => {}
            None if Instant::now() > deadline => bail!("The application did not send it in time"),
            None => std::thread::sleep(POLL),
        }
    };
    // Nobody owns the selection, or it isn't text.
    if answer.property == NONE {
        return Ok(String::new());
    }
    let reply = conn
        .get_property(true, window, property, AtomEnum::ANY, 0, (MAX_BYTES / 4) as u32)?
        .reply()
        .context("No answer from the X server")?;
    // INCR: the owner wants to send it in pieces.
    if reply.type_ == incr || reply.bytes_after > 0 {
        bail!("It is too long");
    }
    Ok(String::from_utf8_lossy(&reply.value).into_owned())
}

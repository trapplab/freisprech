//! Wayland: the `ext-data-control` protocol lets an application without focus read the
//! primary selection.

use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsFd;
use std::time::Instant;

use anyhow::{bail, Context as _, Result};
use rustix::event::{poll, PollFd, PollFlags};
use wayland_client::backend::ObjectId;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::{self, ExtDataControlManagerV1},
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
};

use super::{MAX_BYTES, TIMEOUT};

/// Types of plain text, best first.
const TEXT_TYPES: &[&str] = &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// The selected text, or `None` if the compositor doesn't have the protocol.
pub fn text() -> Result<Option<String>> {
    let connection = Connection::connect_to_env().context("Cannot connect to Wayland")?;
    let (globals, mut queue) = registry_queue_init::<Offers>(&connection)?;
    let handle = queue.handle();
    let Ok(manager) = globals.bind::<ExtDataControlManagerV1, _, _>(&handle, 1..=1, ()) else {
        return Ok(None);
    };
    let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=1, ()).context("No seat")?;
    let _device = manager.get_data_device(&seat, &handle, ());
    let mut offers = Offers::default();
    queue.roundtrip(&mut offers)?;

    let Some(offer) = offers.primary else {
        return Ok(Some(String::new()));
    };
    let types = offers.types.remove(&offer.id()).unwrap_or_default();
    let Some(mime) = TEXT_TYPES.iter().find(|t| types.iter().any(|offered| offered == *t)) else {
        return Ok(Some(String::new()));
    };
    let (reader, writer) = std::io::pipe()?;
    offer.receive((*mime).to_owned(), writer.as_fd());
    connection.flush()?;
    // Our copy has to be closed, or the end of the text never shows.
    drop(writer);
    read_all(reader).map(Some)
}

/// Reads until the other application closes its end.
fn read_all(mut reader: std::io::PipeReader) -> Result<String> {
    let deadline = Instant::now() + TIMEOUT;
    let mut text = Vec::new();
    let mut buf = [0; 16 * 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ready = poll(&mut [PollFd::new(&reader, PollFlags::IN)], Some(&left.try_into()?))?;
        if ready == 0 {
            bail!("The application did not send it in time");
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(String::from_utf8_lossy(&text).into_owned());
        }
        text.extend_from_slice(&buf[..n]);
        if text.len() > MAX_BYTES {
            bail!("It is too long");
        }
    }
}

/// What the compositor tells about the selections.
#[derive(Default)]
struct Offers {
    /// MIME types of every offer.
    types: HashMap<ObjectId, Vec<String>>,
    primary: Option<ExtDataControlOfferV1>,
}

impl Dispatch<ExtDataControlDeviceV1, ()> for Offers {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_device_v1::Event::PrimarySelection { id } = event {
            state.primary = id;
        }
    }

    event_created_child!(Offers, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for Offers {
    fn event(
        state: &mut Self,
        offer: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.types.entry(offer.id()).or_default().push(mime_type);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Offers {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Offers {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for Offers {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: ext_data_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

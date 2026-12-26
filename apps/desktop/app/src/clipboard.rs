//! What the clipboard holds, read in one go: the kinds first, then text or else an image as the
//! program that copied it offers it. `arboard` gives up on a large content when its owner pauses
//! for 10 ms, and an owner that was left waiting serves nobody any more.
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Read,
    sync::mpsc::channel,
    thread,
    time::{Duration, Instant},
};
use wl_clipboard_rs::paste::{self, ClipboardType, MimeType, Seat};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{
            AtomEnum, ConnectionExt, CreateWindowAux, EventMask, Property, Window, WindowClass,
        },
    },
    rust_connection::RustConnection,
};

/// How long the owner may take for its first answer and for each part.
const PATIENCE: Duration = Duration::from_secs(5);

pub enum Found {
    Text(String),
    /// The bytes and the ending of a file name for them.
    Image(Vec<u8>, &'static str),
    /// Something else, or nothing.
    Other,
}

/// The images that agents read, best first: kind, ending and how such a file starts.
const IMAGES: [(&str, &str, &[u8]); 4] = [
    ("image/png", "png", b"\x89PNG\r\n\x1a\n"),
    ("image/jpeg", "jpg", b"\xff\xd8\xff"),
    ("image/webp", "webp", b"RIFF"),
    ("image/gif", "gif", b"GIF8"),
];

/// `None`: this desktop does not let a window look in this way.
pub fn read(limit: usize) -> Option<Result<Found>> {
    let found = wayland(limit).or_else(|| x11(limit))?;
    Some(found.and_then(|(text, bytes)| {
        if text {
            let text = String::from_utf8(bytes).ok();
            return Ok(Found::Text(text.context("the text is not UTF-8")?));
        }
        if bytes.is_empty() {
            return Ok(Found::Other);
        }
        let mut known = IMAGES.iter();
        match known.find(|(.., start)| bytes.starts_with(start)) {
            Some((_, ending, _)) => Ok(Found::Image(bytes, ending)),
            None => bail!("the clipboard holds a damaged image"),
        }
    }))
}

/// Whether it is text, and the content. Empty: neither text nor such an image.
type Content = (bool, Vec<u8>);

fn wayland(limit: usize) -> Option<Result<Content>> {
    std::env::var_os("WAYLAND_DISPLAY")?;
    let kinds = match paste::get_mime_types(ClipboardType::Regular, Seat::Unspecified) {
        Ok(kinds) => kinds,
        Err(paste::Error::ClipboardEmpty | paste::Error::NoMimeType) => {
            return Some(Ok((false, Vec::new())));
        }
        Err(_) => return None,
    };
    let text = kinds.iter().any(|kind| {
        kind.starts_with("text/plain") || matches!(kind.as_str(), "UTF8_STRING" | "STRING" | "TEXT")
    });
    let image = IMAGES.iter().find(|(kind, ..)| kinds.contains(*kind));
    let kind = match (text, image) {
        (true, _) => MimeType::Text,
        (_, Some((kind, ..))) => MimeType::Specific(kind),
        _ => return Some(Ok((false, Vec::new()))),
    };
    let (sender, content) = channel();
    // The owner can stop in the middle, and nothing ends the wait on a pipe.
    thread::spawn(move || {
        let read = || -> Result<Vec<u8>> {
            let seat = Seat::Unspecified;
            let (pipe, _) = paste::get_contents(ClipboardType::Regular, seat, kind)?;
            let mut bytes = Vec::new();
            pipe.take(limit as u64 + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= limit, TOO_LARGE);
            Ok(bytes)
        };
        let _ = sender.send(read());
    });
    let read = content.recv_timeout(PATIENCE * 3);
    let read = read.unwrap_or_else(|_| Err(anyhow::anyhow!(SILENT)));
    Some(read.map(|bytes| (text, bytes)))
}

const TOO_LARGE: &str = "it is larger than 25 MB";
const SILENT: &str = "the program that holds the clipboard does not answer";

fn x11(limit: usize) -> Option<Result<Content>> {
    std::env::var_os("DISPLAY")?;
    let (server, screen) = x11rb::connect(None).ok()?;
    Some(convert(&server, screen, limit))
}

fn convert(server: &RustConnection, screen: usize, limit: usize) -> Result<Content> {
    let window = server.generate_id()?;
    let root = server.setup().roots[screen].root;
    let events = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    let class = WindowClass::INPUT_ONLY;
    server.create_window(0, window, root, 0, 0, 1, 1, 0, class, 0, &events)?;
    let atom = |name: &[u8]| -> Result<u32> { Ok(server.intern_atom(false, name)?.reply()?.atom) };
    let selection = atom(b"CLIPBOARD")?;
    let (targets, utf8) = (atom(b"TARGETS")?, atom(b"UTF8_STRING")?);
    let (part, place) = (atom(b"INCR")?, atom(b"OTTIRI_PASTE")?);

    let ask = |target: u32| -> Result<bool> {
        server.delete_property(window, place)?;
        server.convert_selection(window, selection, target, place, x11rb::CURRENT_TIME)?;
        wait(server, |event| match event {
            Event::SelectionNotify(it) if it.target == target => {
                Some(it.property != u32::from(AtomEnum::NONE))
            }
            _ => None,
        })
    };
    let nothing = Ok((false, Vec::new()));
    if !ask(targets)? {
        return nothing;
    }
    let offered = server
        .get_property(true, window, place, AtomEnum::ANY, 0, 4096)?
        .reply()?;
    let offered: Vec<u32> = offered.value32().into_iter().flatten().collect();
    // A spreadsheet offers its cells as text and as an image.
    let text = offered.contains(&utf8);
    let mut target = text.then_some(utf8);
    for (kind, ..) in IMAGES {
        let kind = atom(kind.as_bytes())?;
        target = target.or(offered.contains(&kind).then_some(kind));
    }
    let Some(target) = target else {
        return nothing;
    };
    if !ask(target)? {
        return nothing;
    }
    let (kind, first) = take(server, window, place)?;
    if kind != part {
        ensure!(first.len() <= limit, TOO_LARGE);
        return Ok((text, first));
    }
    // The owner sends the next part after the one before was deleted. An empty one is the end.
    let mut bytes = Vec::new();
    loop {
        wait(server, |event| match event {
            Event::PropertyNotify(it) if it.atom == place && it.state == Property::NEW_VALUE => {
                Some(())
            }
            _ => None,
        })?;
        let (_, next) = take(server, window, place)?;
        if next.is_empty() {
            break;
        }
        // Read on to the end: an owner that waits for us serves nobody else.
        if bytes.len() <= limit {
            bytes.extend(next);
        }
    }
    ensure!(bytes.len() <= limit, TOO_LARGE);
    Ok((text, bytes))
}

/// Read the property and delete it.
fn take(server: &RustConnection, window: Window, place: u32) -> Result<(u32, Vec<u8>)> {
    let all = u32::MAX / 4;
    let reply = server
        .get_property(true, window, place, AtomEnum::ANY, 0, all)?
        .reply()?;
    Ok((reply.type_, reply.value))
}

fn wait<T>(server: &RustConnection, mut wanted: impl FnMut(&Event) -> Option<T>) -> Result<T> {
    server.flush()?;
    let end = Instant::now() + PATIENCE;
    while Instant::now() < end {
        match server.poll_for_event()? {
            Some(event) => {
                if let Some(found) = wanted(&event) {
                    return Ok(found);
                }
            }
            None => thread::sleep(Duration::from_millis(2)),
        }
    }
    bail!(SILENT)
}

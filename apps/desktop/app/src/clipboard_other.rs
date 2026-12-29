//! What the clipboard holds, where the system keeps it itself: text, or else an image.
use anyhow::{Context, Result, ensure};
use arboard::{Clipboard, Error};

pub enum Found {
    Text(String),
    /// The bytes and the ending of a file name for them.
    Image(Vec<u8>, &'static str),
    /// Something else, or nothing.
    Other,
}

pub fn read(limit: usize) -> Option<Result<Found>> {
    Some(look(limit))
}

fn look(limit: usize) -> Result<Found> {
    let mut clipboard = Clipboard::new().context("the clipboard cannot be read")?;
    let found = match clipboard.get_text() {
        Ok(text) => Found::Text(text),
        Err(Error::ContentNotAvailable) => match clipboard.get_image() {
            Ok(image) => Found::Image(crate::outside::png(&image)?, "png"),
            Err(Error::ContentNotAvailable) => Found::Other,
            Err(error) => return Err(error.into()),
        },
        Err(error) => return Err(error.into()),
    };
    let size = match &found {
        Found::Text(text) => text.len(),
        Found::Image(bytes, _) => bytes.len(),
        Found::Other => 0,
    };
    ensure!(size <= limit, "it is larger than 25 MB");
    Ok(found)
}

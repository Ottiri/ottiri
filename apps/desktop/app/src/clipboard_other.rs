//! What the clipboard holds, where the system keeps it itself: text, or else an image.
use anyhow::{Context, Result, ensure};
use arboard::{Clipboard, Error};

pub enum Found {
    Text(String),
    /// The paths of files that were copied in the Explorer.
    #[cfg(windows)]
    Files(Vec<String>),
    /// The bytes and the ending of a file name for them.
    Image(Vec<u8>, &'static str),
    /// Something else, or nothing.
    Other,
}

pub fn read(limit: usize) -> Option<Result<Found>> {
    Some(look(limit))
}

fn look(limit: usize) -> Result<Found> {
    #[cfg(target_os = "macos")]
    if let Some(found) = mac::look(limit)? {
        return Ok(found);
    }
    let mut clipboard = Clipboard::new().context("the clipboard cannot be read")?;
    #[cfg(windows)]
    if let Ok(files) = clipboard.get().file_list()
        && !files.is_empty()
    {
        let names = files.iter().map(|file| file.to_string_lossy().into_owned());
        return Ok(Found::Files(names.collect()));
    }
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
        #[cfg(windows)]
        Found::Files(_) => 0,
    };
    ensure!(size <= limit, TOO_LARGE);
    Ok(found)
}

const TOO_LARGE: &str = "it is larger than 25 MB";

/// What `arboard` does not tell: the names of copied files, and an image as the program that
/// copied it offers it.
#[cfg(target_os = "macos")]
mod mac {
    use super::{Found, TOO_LARGE};
    use anyhow::{Result, ensure};
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::{NSString, NSURL};

    /// The images that agents read, best first: kind and ending.
    const IMAGES: [(&str, &str); 4] = [
        ("public.png", "png"),
        ("public.jpeg", "jpg"),
        ("org.webmproject.webp", "webp"),
        ("com.compuserve.gif", "gif"),
    ];

    pub fn look(limit: usize) -> Result<Option<Found>> {
        let board = NSPasteboard::generalPasteboard();
        let kind = NSString::from_str("public.file-url");
        let items = board.pasteboardItems().into_iter().flatten();
        // The Finder also offers their names as text, without the folder.
        let files: Vec<String> = items
            .filter_map(|item| {
                let url = NSURL::URLWithString(&*item.stringForType(&kind)?)?;
                Some(escaped(&url.path()?.to_string()))
            })
            .collect();
        if !files.is_empty() {
            return Ok(Some(Found::Text(files.join(" "))));
        }
        if board
            .stringForType(&NSString::from_str("public.utf8-plain-text"))
            .is_some()
        {
            return Ok(None);
        }
        for (kind, ending) in IMAGES {
            if let Some(data) = board.dataForType(&NSString::from_str(kind)) {
                ensure!(data.len() <= limit, TOO_LARGE);
                return Ok(Some(Found::Image(data.to_vec(), ending)));
            }
        }
        Ok(None)
    }

    /// One word for a shell, as the Terminal of macOS writes a file that is dropped on it.
    fn escaped(path: &str) -> String {
        let mut word = String::new();
        for c in path.chars() {
            if c.is_ascii() && !c.is_ascii_alphanumeric() && !"/._-+,:@%=".contains(c) {
                word.push('\\');
            }
            word.push(c);
        }
        word
    }

    #[test]
    fn a_path_is_one_word() {
        assert_eq!(escaped("/a b/$(c)'ö.txt"), "/a\\ b/\\$\\(c\\)\\'ö.txt");
    }
}

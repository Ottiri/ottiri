//! Desktop notifications of macOS in their simplest form: a click does not lead to the session,
//! and one that was shown stays.
use super::Clicked;
use std::{
    process::{Command, Stdio},
    thread,
};
use uuid::Uuid;

/// The words come as arguments, so nothing in them is read as a script.
const SCRIPT: &str = "on run words
display notification (item 2 of words) with title (item 1 of words)
end run";

pub struct Notices;

impl Notices {
    pub fn new(_: Clicked) -> Self {
        Self
    }

    pub fn show(&self, _: (String, Uuid), title: String, body: &str) {
        let mut command = Command::new("/usr/bin/osascript");
        command.args(["-e", SCRIPT, "--", &title, body]);
        command.stdin(Stdio::null()).stdout(Stdio::null());
        match command.spawn() {
            Ok(mut child) => drop(thread::spawn(move || child.wait())),
            Err(error) => eprintln!("Desktop notification not shown: {error}"),
        }
    }

    pub fn close(&self, _: (String, Uuid)) {}
}

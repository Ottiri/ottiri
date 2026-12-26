//! Shows a folder as an Artifact, without a Host: `cargo run --example show FOLDER`. Prints the
//! address, then what the page sends. Used by `tests/browser.mjs`. A line on standard input
//! changes the Host: `version N`, `refuse WHY`, `accept`, `away WHY`.
use ottiri_artifact_view::{Server, Source};
use ottiri_protocol::artifact::{ArtifactInfo, Bundle};
use ottiri_protocol::msg::ReplyState;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Default)]
struct Folder {
    root: std::path::PathBuf,
    version: Mutex<u32>,
    refuses: Mutex<Option<String>>,
    away: Mutex<Option<String>>,
}

impl Folder {
    fn info(&self) -> ArtifactInfo {
        ArtifactInfo {
            id: Uuid::from_u128(7),
            title: "Test <b>page</b>".into(),
            version: *self.version.lock().unwrap(),
            changed_at_ms: 0,
            bytes: 1,
            unseen: false,
        }
    }
}

impl Source for Folder {
    fn call(&self, method: &str, _: Value) -> Result<Value, String> {
        use base64::Engine;
        if method == "artifact_open" {
            return Ok(serde_json::to_value(self.info()).unwrap());
        }
        let files = std::fs::read_dir(&self.root).unwrap().map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, std::fs::read(entry.path()).unwrap())
        });
        let bundle = Bundle {
            files: files.collect(),
        };
        let bytes = bundle.pack().map_err(|error| error.to_string())?;
        let text = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(json!({"bytesBase64": text, "size": bytes.len()}))
    }
    fn now(&self) -> Result<ArtifactInfo, String> {
        let away = self.away.lock().unwrap().clone();
        away.map_or_else(|| Ok(self.info()), Err)
    }
    fn send(&self, _: Uuid, text: String) -> Result<ReplyState, String> {
        if let Some(why) = self.refuses.lock().unwrap().clone() {
            return Err(why);
        }
        println!("{}", json!(text));
        Ok(ReplyState::Queued)
    }
    fn state(&self, _: Uuid) -> Result<ReplyState, String> {
        Ok(ReplyState::Sent)
    }
}

fn main() {
    let folder = Arc::new(Folder {
        root: std::env::args().nth(1).expect("a folder").into(),
        version: Mutex::new(1),
        ..Default::default()
    });
    let server = Server::start().unwrap();
    let id = folder.info().id;
    println!("{}", server.show("here", id, folder.clone()).unwrap());
    for line in std::io::stdin().lines().map_while(Result::ok) {
        let (what, rest) = line.split_once(' ').unwrap_or((&line, ""));
        match what {
            "version" => *folder.version.lock().unwrap() = rest.parse().unwrap(),
            "refuse" => *folder.refuses.lock().unwrap() = Some(rest.into()),
            "away" => *folder.away.lock().unwrap() = Some(rest.into()),
            _ => *folder.refuses.lock().unwrap() = None,
        }
    }
}

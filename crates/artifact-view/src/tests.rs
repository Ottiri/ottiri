use super::*;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU32, Ordering};

const ID: Uuid = Uuid::from_u128(7);

#[derive(Default)]
struct Fake {
    version: AtomicU32,
    reads: AtomicU32,
    sent: Mutex<Vec<String>>,
    refuses: Mutex<Option<String>>,
    unseen: std::sync::atomic::AtomicBool,
    ends: Mutex<Option<ReplyState>>,
}

impl Fake {
    fn info(&self) -> ArtifactInfo {
        ArtifactInfo {
            id: ID,
            title: "Report".into(),
            version: self.version.load(Ordering::SeqCst) + 1,
            changed_at_ms: 0,
            bytes: 10,
            unseen: self.unseen.load(Ordering::SeqCst),
        }
    }
}

impl Source for Fake {
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        if method == "artifact_open" {
            return Ok(serde_json::to_value(self.info()).unwrap());
        }
        if method == "artifact_seen" {
            assert_eq!(params["version"], self.info().version);
            self.unseen.store(false, Ordering::SeqCst);
            return Ok(Value::Null);
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        let version = params["version"].as_u64().unwrap();
        let bundle = Bundle {
            files: vec![
                (ENTRY.into(), format!("<!doctype html><p>{version}").into()),
                ("a b/x.js".into(), b"1".to_vec()),
            ],
        };
        let bytes = bundle.pack().unwrap();
        let at = params["offset"].as_u64().unwrap() as usize;
        let part = &bytes[at..bytes.len().min(at + 50)];
        let part = base64::engine::general_purpose::STANDARD.encode(part);
        Ok(json!({"bytesBase64": part, "size": bytes.len()}))
    }
    fn now(&self) -> Result<ArtifactInfo, String> {
        Ok(self.info())
    }
    fn send(&self, _: Uuid, text: String) -> Result<ReplyState, String> {
        if let Some(why) = self.refuses.lock().unwrap().clone() {
            return Err(why);
        }
        self.sent.lock().unwrap().push(text);
        Ok(ReplyState::Queued)
    }
    fn state(&self, _: Uuid) -> Result<ReplyState, String> {
        Ok(self
            .ends
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(ReplyState::Sent))
    }
}

struct Browser(u16);

impl Browser {
    fn ask(&self, method: &str, path: &str, headers: &str, body: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", self.0)).unwrap();
        let length = body.len();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\n{headers}Content-Length: {length}\r\n\r\n{body}"
        )
        .unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        out
    }
    fn get(&self, path: &str) -> String {
        self.ask("GET", path, &format!("Host: 127.0.0.1:{}\r\n", self.0), "")
    }
    fn post(&self, path: &str, body: &str) -> String {
        let port = self.0;
        let own = format!("Host: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n");
        self.ask("POST", path, &own, body)
    }
    /// Follow the address an app opens to the bar's own.
    fn follow(&self, url: &str) -> String {
        let path = &url[url.find("/open/").unwrap()..];
        let answer = self.get(path);
        assert!(answer.starts_with("HTTP/1.1 303"), "{answer}");
        let at = answer.find("Location: ").unwrap() + 10;
        answer[at..].lines().next().unwrap().to_owned()
    }
}

fn body(answer: &str) -> Value {
    serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn open() -> (Server, Arc<Fake>, Browser, String) {
    let server = Server::start().unwrap();
    let fake = Arc::new(Fake::default());
    let url = server.show("here", ID, fake.clone()).unwrap();
    let browser = Browser(server.0.port);
    let bar = browser.follow(&url);
    (server, fake, browser, bar)
}

#[test]
fn a_page_is_served_sandboxed_and_fetched_once_per_version() {
    let (server, fake, browser, bar) = open();
    let shell = browser.get(&bar);
    assert!(shell.contains("frame-ancestors 'none'") && !shell.contains("{nonce}"));
    let state = body(&browser.get(&format!("{bar}state")));
    let page = state["page"].as_str().unwrap().to_owned();
    assert!(!page.contains(bar.trim_matches('/').trim_start_matches("a/")));
    let html = browser.get(&page);
    assert!(html.contains("sandbox allow-scripts;") && html.contains("connect-src 'none'"));
    assert!(html.contains("<!doctype html><script>") && html.ends_with("<p>1"));
    let script = browser.get(&page.replace(ENTRY, "a%20b/x.js"));
    assert!(script.contains("text/javascript") && script.ends_with("\r\n\r\n1"));
    assert!(browser
        .get(&page.replace(ENTRY, "../x"))
        .starts_with("HTTP/1.1 404"));

    let reads = fake.reads.load(Ordering::SeqCst);
    // The Host hears of this opening too, though nothing is read.
    fake.unseen.store(true, Ordering::SeqCst);
    let again = server.show("here", ID, fake.clone()).unwrap();
    assert!(!fake.unseen.load(Ordering::SeqCst));
    let second = browser.follow(&again);
    assert_ne!(second, bar);
    assert_eq!(fake.reads.load(Ordering::SeqCst), reads);
    assert!(browser.get(&second).starts_with("HTTP/1.1 200"));
    // Somebody else had this address too: it opens nothing any more, for either.
    let path = &again[again.find("/open/").unwrap()..];
    assert!(browser.get(path).starts_with("HTTP/1.1 410"));
    assert!(browser.get(&second).starts_with("HTTP/1.1 410"));
    assert!(browser.get(&bar).starts_with("HTTP/1.1 200"));

    // The open page only hears of a new version.
    fake.version.store(1, Ordering::SeqCst);
    let state = body(&browser.get(&format!("{bar}state")));
    assert_eq!(
        (&state["version"], &state["newest"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(
        body(&browser.post(&format!("{bar}reload"), "{}")),
        json!({})
    );
    let state = body(&browser.get(&format!("{bar}state")));
    assert_eq!(state["version"], 2);
    assert!(browser.get(&page).starts_with("HTTP/1.1 404"));
    assert!(browser
        .get(state["page"].as_str().unwrap())
        .ends_with("<p>2"));
}

#[test]
fn only_the_bar_sends() {
    let (_server, fake, browser, bar) = open();
    let send = format!("{bar}send");
    let text = json!({"reply": Uuid::from_u128(1), "version": 1, "text": " /clear "}).to_string();
    let host = format!("Host: 127.0.0.1:{}\r\n", browser.0);
    let own = format!("Origin: http://127.0.0.1:{}\r\n", browser.0);
    for headers in [
        host.clone(),
        format!("{host}Origin: null\r\n"),
        format!("{host}Origin: https://evil.test\r\n"),
        format!("Host: evil.test:{}\r\n{own}", browser.0),
        own.clone(),
    ] {
        let answer = browser.ask("POST", &send, &headers, &text);
        assert!(answer.starts_with("HTTP/1.1 40"), "{headers}: {answer}");
    }
    assert!(browser.get(&send).starts_with("HTTP/1.1 404"));
    assert!(browser.post("/a/x/send", &text).starts_with("HTTP/1.1 410"));
    assert!(fake.sent.lock().unwrap().is_empty());

    assert_eq!(
        body(&browser.post(&send, &text)),
        json!({"state": "waiting"})
    );
    let want = format!(
        "From your Artifact \"Report\" (version 1, {}):\n\n/clear",
        link(ID)
    );
    assert_eq!(*fake.sent.lock().unwrap(), [want]);
    let state = format!("{bar}state?reply={}", Uuid::from_u128(1));
    assert_eq!(
        body(&browser.get(&state))["reply"],
        json!({"state": "sent"})
    );

    *fake.refuses.lock().unwrap() = Some(SUBMIT_NEEDS_YOU.into());
    assert_eq!(
        body(&browser.post(&send, &text)),
        json!({"error": NEEDS_YOU})
    );
}

/// "Sent" clears the text in the bar, so it is said only of a text that the agent got.
#[test]
fn only_a_text_that_arrived_is_called_sent() {
    let (_server, fake, browser, bar) = open();
    let state = format!("{bar}state?reply={}", Uuid::from_u128(1));
    for (ends, want) in [
        (ReplyState::Queued, "waiting"),
        (ReplyState::Typing, "waiting"),
        (ReplyState::Sent, "sent"),
        (ReplyState::Unconfirmed, "back"),
        (ReplyState::Unknown, "back"),
        (
            ReplyState::Returned {
                reason: ReturnReason::Stopping,
            },
            "back",
        ),
    ] {
        *fake.ends.lock().unwrap() = Some(ends.clone());
        let told = body(&browser.get(&state))["reply"].clone();
        assert_eq!(told["state"], want, "{ends:?}");
        let reason = told["text"].as_str().unwrap_or_default();
        assert_eq!(reason.is_empty(), want != "back", "{ends:?}: {told}");
    }
}

#[test]
fn the_api_comes_after_the_doctype() {
    let put = |html: &str| {
        let out = String::from_utf8(with_api(html.as_bytes())).unwrap();
        out.replace(PAGE_API, "|")
    };
    for (html, want) in [
        ("<p>", "|<p>"),
        ("", "|"),
        ("<!DOCTYPE html>\n<p>", "<!DOCTYPE html>|\n<p>"),
        (
            "\n<!-- a > b -->\n<!doctype html><p>",
            "\n<!-- a > b -->\n<!doctype html>|<p>",
        ),
        ("<!-- only -->", "|<!-- only -->"),
        ("<!-- open", "|<!-- open"),
        ("\u{feff}<!doctype html>", "\u{feff}<!doctype html>|"),
    ] {
        assert_eq!(put(html), want);
    }
}

#[test]
fn memory_has_a_limit() {
    let server = Server::start().unwrap();
    for n in 0..VIEWS_MAX + 3 {
        let fake = Arc::new(Fake::default());
        server.show(&n.to_string(), ID, fake).unwrap();
    }
    let state = server.0.state.lock().unwrap();
    assert_eq!(state.views.len(), VIEWS_MAX);
    assert_eq!(
        state.views.last().unwrap().key.0,
        (VIEWS_MAX + 2).to_string()
    );
}

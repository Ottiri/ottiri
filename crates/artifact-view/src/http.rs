//! As much HTTP as one browser on this device needs: one request per connection.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HEAD_MAX: u64 = 32 * 1024;
const BODY_MAX: usize = 128 * 1024;
const AT_ONCE: usize = 64;
const PATIENCE: Duration = Duration::from_secs(10);

pub(crate) struct Request {
    pub method: String,
    /// Decoded, without the query.
    pub path: String,
    query: String,
    pub origin: Option<String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn query(&self, name: &str) -> Option<&str> {
        let mut pairs = self
            .query
            .split('&')
            .filter_map(|pair| pair.split_once('='));
        pairs.find(|(key, _)| *key == name).map(|(_, value)| value)
    }
}

pub(crate) struct Answer {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn new(status: &'static str, kind: &str, body: impl Into<Vec<u8>>) -> Self {
        Answer {
            status,
            headers: vec![("Content-Type", kind.into())],
            body: body.into(),
        }
    }
    pub fn ok(kind: &str, body: impl Into<Vec<u8>>) -> Self {
        Self::new("200 OK", kind, body)
    }
    pub fn json(value: serde_json::Value) -> Self {
        Self::ok("application/json", value.to_string())
    }
    pub fn go(to: String) -> Self {
        Self::new("303 See Other", "text/plain", "").with("Location", to)
    }
    pub fn not_found() -> Self {
        Self::new("404 Not Found", "text/plain; charset=utf-8", "Not found.")
    }
    /// Ottiri was restarted, or let go of this Artifact.
    pub fn gone() -> Self {
        let text = "This page is no longer open in Ottiri. Open it again from its session.";
        Self::new("410 Gone", "text/plain; charset=utf-8", text)
    }
    pub fn with(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }
}

pub(crate) fn listen(
    mut listener: TcpListener,
    port: u16,
    answer: impl Fn(Request) -> Answer + Send + Sync + 'static,
) {
    let answer = Arc::new(answer);
    let open = Arc::new(AtomicUsize::new(0));
    let mut failed = 0;
    std::thread::spawn(move || loop {
        let Ok((stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            failed += 1;
            // A phone takes the socket of an app that slept: open it again at the same port,
            // which is free only once the old one is closed.
            if failed >= 3 {
                drop(listener);
                listener = loop {
                    match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                        Ok(again) => break again,
                        Err(_) => std::thread::sleep(Duration::from_millis(500)),
                    }
                };
                failed = 0;
            }
            continue;
        };
        failed = 0;
        if open.fetch_add(1, Ordering::SeqCst) >= AT_ONCE {
            open.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (answer, done) = (answer.clone(), open.clone());
        std::thread::spawn(move || {
            let _ = serve(&stream, port, &*answer);
            done.fetch_sub(1, Ordering::SeqCst);
        });
    });
}

fn serve(stream: &TcpStream, port: u16, answer: &dyn Fn(Request) -> Answer) -> std::io::Result<()> {
    stream.set_write_timeout(Some(PATIENCE))?;
    let Some(request) = read(stream, port)? else {
        return write(stream, &Answer::new("400 Bad Request", "text/plain", ""));
    };
    write(stream, &answer(request))
}

/// A stream that must be read by `until`, however slowly it comes.
struct Until<'a>(&'a TcpStream, Instant);

impl Read for Until<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.0.set_read_timeout(Some(left))?;
        self.0.read(bytes)
    }
}

/// `None`: not a request this server answers.
fn read(stream: &TcpStream, port: u16) -> std::io::Result<Option<Request>> {
    let mut lines = BufReader::new(Until(stream, Instant::now() + PATIENCE));
    let mut head = (&mut lines).take(HEAD_MAX);
    let mut line = String::new();
    head.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let (Some(method), Some(target)) = (words.next(), words.next()) else {
        return Ok(None);
    };
    let (method, target) = (method.to_owned(), target.to_owned());
    let (mut hosts, mut origin, mut length) = (Vec::new(), None, 0);
    loop {
        line.clear();
        if head.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Ok(None);
        };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "host" => hosts.push(value.to_owned()),
            "origin" => origin = Some(value.to_owned()),
            "content-length" => length = value.parse().unwrap_or(usize::MAX),
            "transfer-encoding" => return Ok(None),
            _ => {}
        }
    }
    if length > BODY_MAX {
        return Ok(None);
    }
    let mut body = vec![0; length];
    lines.read_exact(&mut body)?;
    // Under another name this address can belong to a web site (DNS rebinding).
    if hosts != [format!("127.0.0.1:{port}")] {
        return Ok(None);
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    Ok(decoded(path).map(|path| Request {
        method,
        path,
        query: query.to_owned(),
        origin,
        body,
    }))
}

fn decoded(path: &str) -> Option<String> {
    let mut bytes = path.bytes();
    let mut out = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'%' => {
                let mut digit = || char::from(bytes.next()?).to_digit(16);
                (digit()? * 16 + digit()?) as u8
            }
            byte => byte,
        });
    }
    String::from_utf8(out).ok()
}

fn write(mut stream: &TcpStream, answer: &Answer) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {}\r\n", answer.status);
    for (name, value) in &answer.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        answer.body.len()
    ));
    stream.write_all(head.as_bytes())?;
    stream.write_all(&answer.body)?;
    stream.flush()
}

/// What a file is, from its name.
pub(crate) fn kind(path: &str) -> &'static str {
    let end = path.rsplit_once('.').map_or("", |(_, end)| end);
    match end.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "txt" | "md" | "csv" | "log" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

//! Artifacts: interactive HTML pages an agent makes for the user (capability `artifact`).
//! The Daemon keeps each as one compressed [`Bundle`]; a device fetches it whole when the user
//! opens it and serves it on its own. [`ArtifactInfo`] travels with the Terminal it belongs to.

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};
use uuid::Uuid;

/// The files of one Artifact together, before compression.
pub const BYTES_MAX: usize = 25 * 1024 * 1024;
pub const FILES_MAX: usize = 500;
pub const PATH_MAX: usize = 300;
pub const TITLE_MAX_CHARS: usize = 100;
/// Artifacts one agent session may hold.
pub const PER_SESSION_MAX: usize = 30;
/// The page that opens.
pub const ENTRY: &str = "index.html";
/// How the start of an Artifact's link looks; its id follows.
pub const LINK_PREFIX: &str = "ottiri://artifact/";
const MAGIC: &[u8; 8] = b"OTTIART1";
const HEADER_MAX: usize = FILES_MAX * (PATH_MAX * 6 + 64) + 64;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactInfo {
    pub id: Uuid,
    pub title: String,
    /// Starts at 1 and grows with every change.
    pub version: u32,
    pub changed_at_ms: u64,
    /// The size of its files, before compression.
    pub bytes: u64,
}

/// A list this side cannot read is no list: it never hides the Terminal.
pub fn lenient_list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<ArtifactInfo>, D::Error> {
    let list = match Value::deserialize(d)? {
        Value::Array(list) => list,
        _ => Vec::new(),
    };
    let known = list.into_iter().take(PER_SESSION_MAX);
    Ok(known
        .filter_map(|one| serde_json::from_value(one).ok())
        .collect())
}

pub fn link(id: Uuid) -> String {
    format!("{LINK_PREFIX}{id}")
}

/// The Artifact that `text` links to, when it is exactly such a link.
pub fn parse_link(text: &str) -> Option<Uuid> {
    let id = text.strip_prefix(LINK_PREFIX)?;
    let id = id.strip_suffix('/').unwrap_or(id);
    // Only the form that `link` writes.
    (id.len() == 36).then(|| Uuid::try_parse(id).ok()).flatten()
}

/// A path inside a bundle: relative, `/` between its parts, and nothing that leaves the folder.
pub fn valid_path(path: &str) -> bool {
    path.len() <= PATH_MAX
        && !path.chars().any(|c| c.is_control() || c == '\\')
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'))
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Bundle {
    /// Path and content, one of them [`ENTRY`].
    pub files: Vec<(String, Vec<u8>)>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    len: u64,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

impl Bundle {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|(_, bytes)| bytes.len() as u64).sum()
    }

    pub fn file(&self, path: &str) -> Option<&[u8]> {
        let found = self.files.iter().find(|(name, _)| name == path);
        found.map(|(_, bytes)| bytes.as_slice())
    }

    fn check<'a>(files: impl Iterator<Item = (&'a str, u64)>) -> io::Result<()> {
        let (mut seen, mut total) = (std::collections::HashSet::new(), 0u64);
        for (path, len) in files {
            if !valid_path(path) {
                return Err(bad("a path in the Artifact is not allowed"));
            }
            if !seen.insert(path) {
                return Err(bad("the Artifact names a file twice"));
            }
            total = total.saturating_add(len);
        }
        if seen.len() > FILES_MAX {
            return Err(bad("the Artifact has more than 500 files"));
        }
        if total > BYTES_MAX as u64 {
            return Err(bad("the Artifact is larger than 25 MB"));
        }
        if !seen.contains(ENTRY) {
            return Err(bad("the Artifact has no index.html"));
        }
        Ok(())
    }

    pub fn pack(&self) -> io::Result<Vec<u8>> {
        Self::check(self.files.iter().map(|(p, b)| (p.as_str(), b.len() as u64)))?;
        let entries: Vec<Entry> = self
            .files
            .iter()
            .map(|(path, bytes)| Entry {
                path: path.clone(),
                len: bytes.len() as u64,
            })
            .collect();
        let header = serde_json::to_vec(&entries)?;
        let mut out = GzEncoder::new(Vec::new(), Compression::default());
        out.write_all(MAGIC)?;
        out.write_all(&(header.len() as u32).to_be_bytes())?;
        out.write_all(&header)?;
        for (_, bytes) in &self.files {
            out.write_all(bytes)?;
        }
        out.finish()
    }

    /// Never takes more memory than the largest allowed Artifact, whatever `packed` holds.
    pub fn unpack(packed: &[u8]) -> io::Result<Self> {
        let mut from = GzDecoder::new(packed);
        let mut start = [0u8; 12];
        from.read_exact(&mut start)?;
        if &start[..8] != MAGIC {
            return Err(bad("this is no Artifact, or one of a newer Ottiri"));
        }
        let len = u32::from_be_bytes(start[8..].try_into().expect("four bytes")) as usize;
        if len > HEADER_MAX {
            return Err(bad("the Artifact's list of files is too long"));
        }
        let mut header = vec![0u8; len];
        from.read_exact(&mut header)?;
        let entries: Vec<Entry> = serde_json::from_slice(&header)?;
        Self::check(entries.iter().map(|e| (e.path.as_str(), e.len)))?;
        let mut files = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut bytes = vec![0u8; entry.len as usize];
            from.read_exact(&mut bytes)?;
            files.push((entry.path, bytes));
        }
        if from.read(&mut [0u8; 1])? != 0 {
            return Err(bad("the Artifact holds more than it lists"));
        }
        Ok(Self { files })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(files: &[(&str, &[u8])]) -> Bundle {
        let files = files.iter().map(|(p, b)| (p.to_string(), b.to_vec()));
        Bundle {
            files: files.collect(),
        }
    }

    #[test]
    fn a_bundle_survives_the_way_and_gets_smaller() {
        let page = "<p>the same line</p>\n".repeat(5000);
        let b = bundle(&[("index.html", page.as_bytes()), ("img/a b.png", &[0, 255])]);
        let packed = b.pack().unwrap();
        assert!(packed.len() < page.len() / 10);
        let back = Bundle::unpack(&packed).unwrap();
        assert_eq!(back, b);
        assert_eq!(back.file("img/a b.png"), Some(&[0, 255][..]));
        assert_eq!(back.file("img"), None);
    }

    #[test]
    fn bad_bundles_are_refused() {
        assert!(bundle(&[("page.html", b"x")]).pack().is_err());
        for path in [
            "../x", "/x", "a//b", "a/./b", ".env", "a/.git/x", "a\\b", "a\nb", "",
        ] {
            assert!(!valid_path(path), "{path:?}");
            assert!(bundle(&[("index.html", b""), (path, b"")]).pack().is_err());
        }
        let twice = bundle(&[("index.html", b"1"), ("index.html", b"2")]);
        assert!(twice.pack().is_err());
        let big = Bundle {
            files: vec![("index.html".into(), vec![0; BYTES_MAX + 1])],
        };
        assert!(big.pack().is_err());
        assert!(Bundle::unpack(b"nothing").is_err());
        let mut cut = bundle(&[("index.html", b"hello")]).pack().unwrap();
        cut.truncate(cut.len() / 2);
        assert!(Bundle::unpack(&cut).is_err());
    }

    /// The sizes in the list are checked before anything is reserved for them.
    #[test]
    fn a_lying_list_reserves_nothing() {
        let header = br#"[{"path":"index.html","len":99999999999}]"#;
        let mut z = GzEncoder::new(Vec::new(), Compression::default());
        z.write_all(MAGIC).unwrap();
        z.write_all(&(header.len() as u32).to_be_bytes()).unwrap();
        z.write_all(header).unwrap();
        let error = Bundle::unpack(&z.finish().unwrap()).unwrap_err();
        assert!(error.to_string().contains("25 MB"), "{error}");
    }

    #[test]
    fn only_an_exact_link_names_an_artifact() {
        let id = Uuid::new_v4();
        assert_eq!(parse_link(&link(id)), Some(id));
        for text in [
            format!("{} ", link(id)),
            format!("{}?x", link(id)),
            format!("https://artifact/{id}"),
            format!("{LINK_PREFIX}{}", id.simple()),
            LINK_PREFIX.to_string(),
        ] {
            assert_eq!(parse_link(&text), None, "{text}");
        }
    }

    #[test]
    fn a_list_of_a_newer_version_does_not_break() {
        #[derive(Deserialize)]
        struct Holder {
            #[serde(default, deserialize_with = "lenient_list")]
            a: Vec<ArtifactInfo>,
        }
        let id = Uuid::new_v4();
        let one = format!(
            r#"{{"id":"{id}","title":"T","version":2,"changedAtMs":5,"bytes":9,"new":true}}"#
        );
        let read = |json: String| serde_json::from_str::<Holder>(&json).unwrap().a;
        assert_eq!(read(format!(r#"{{"a":[{one},{{"id":7}}]}}"#)).len(), 1);
        assert!(read(r#"{"a":"later"}"#.into()).is_empty());
        assert!(read("{}".into()).is_empty());
    }
}

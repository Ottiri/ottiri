//! The Artifacts of this Host: one private folder with, for each, a record (`<id>.json`) and
//! its newest version as a compressed bundle (`<id>.<version>.bundle`). They belong to an
//! agent session, so they return when it is resumed. Before an agent named its session (Codex
//! does so after its first turn), they belong to the Terminal and follow it into the session.

use crate::paths::ensure_private_dir;
use ottiri_protocol::artifact::{
    valid_path, ArtifactInfo, Bundle, BYTES_MAX, ENTRY, FILES_MAX, PER_SESSION_MAX, TITLE_MAX_CHARS,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// An Artifact nobody opened or changed for this long is deleted.
pub const KEEP_MS: u64 = 30 * DAY_MS;
/// An opening is written down at most this often.
const OPENED_STEP_MS: u64 = 60 * 60 * 1000;
/// All Artifacts of this Host together. Beyond it the one that was not used for the longest goes.
const HOST_BYTES_MAX: u64 = 2 * 1024 * 1024 * 1024;
pub const UNKNOWN: &str = "this Artifact was deleted";

/// Whose Artifacts: an agent Terminal and the session it is in, when it is known.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Owner {
    pub terminal: Uuid,
    pub agent: String,
    pub session: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct Record {
    #[serde(flatten)]
    info: ArtifactInfo,
    terminal: Uuid,
    agent: String,
    session: Option<String>,
    created_at_ms: u64,
    opened_at_ms: u64,
}

impl Record {
    fn of(&self, owner: &Owner) -> bool {
        self.agent == owner.agent
            && match &self.session {
                Some(session) => owner.session.as_ref() == Some(session),
                None => self.terminal == owner.terminal,
            }
    }

    fn old(&self, now: u64) -> bool {
        let used = self.info.changed_at_ms.max(self.opened_at_ms);
        now.saturating_sub(used) > KEEP_MS
    }
}

pub struct Store {
    dir: PathBuf,
    records: Mutex<HashMap<Uuid, Record>>,
}

/// Write `bytes` to `path` so that it holds either the old or the new content.
fn put(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = stage(path, bytes)?;
    fs::rename(&tmp, path).inspect_err(|_| drop(fs::remove_file(&tmp)))
}

/// The bytes, safe on the disk in a file beside `path`.
fn stage(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let tmp = path.with_extension(format!("{}.tmp", Uuid::new_v4().simple()));
    let mut options = fs::OpenOptions::new();
    let written = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.map(|()| tmp)
}

fn title(text: &str) -> Result<String, String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    // Marks that nobody sees, some of which turn the direction of the text around.
    let hidden = |c: char| matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() && !hidden(*c))
        .collect();
    if text.is_empty() {
        return Err("the title is empty".into());
    }
    if text.chars().count() > TITLE_MAX_CHARS {
        return Err(format!(
            "the title is longer than {TITLE_MAX_CHARS} characters"
        ));
    }
    Ok(text)
}

impl Store {
    /// The store in `dir`. What cannot be read is left alone and not shown.
    pub fn open(dir: PathBuf) -> Self {
        let mut records = HashMap::new();
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|end| end != "json") {
                continue;
            }
            let read = fs::read(&path).ok();
            let record = read.and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok());
            if let Some(record) = record {
                records.insert(record.info.id, record);
            }
        }
        let store = Self {
            dir,
            records: Mutex::new(records),
        };
        store.tidy();
        store
    }

    fn bundle(&self, id: Uuid, version: u32) -> PathBuf {
        self.dir.join(format!("{id}.{version}.bundle"))
    }

    fn record(&self, id: Uuid) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn save(&self, record: &Record) -> io::Result<()> {
        put(&self.record(record.info.id), &serde_json::to_vec(record)?)
    }

    /// Remove what a crash left: half-written files and bundles that no record names.
    fn tidy(&self) {
        let records = self.records.lock().unwrap();
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let mut parts = name.split('.');
            let id = parts.next().and_then(|id| Uuid::try_parse(id).ok());
            let version = parts.next().and_then(|v| v.parse::<u32>().ok());
            let current = id.and_then(|id| records.get(&id)).map(|r| r.info.version);
            let stale = name.ends_with(".bundle") && id.is_some() && version != current;
            // A record that cannot be read may be of a newer Ottiri: keep its bundle.
            let unread = id.is_some_and(|id| current.is_none() && self.record(id).exists());
            if name.ends_with(".tmp") || stale && !unread {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// The Artifacts of `owner`, the last changed first.
    pub fn list(&self, owner: &Owner) -> Vec<ArtifactInfo> {
        let records = self.records.lock().unwrap();
        let mine = records.values().filter(|record| record.of(owner));
        let mut list: Vec<_> = mine.map(|record| record.info.clone()).collect();
        list.sort_by_key(|one| std::cmp::Reverse((one.changed_at_ms, one.id)));
        list
    }

    /// The Terminal's agent named its session: what it made before belongs there now.
    pub fn follow(&self, owner: &Owner) {
        if owner.session.is_none() {
            return;
        }
        let mut records = self.records.lock().unwrap();
        for record in records.values_mut() {
            let mine = record.terminal == owner.terminal && record.agent == owner.agent;
            if mine && record.session.is_none() {
                record.session.clone_from(&owner.session);
                // Not saved: it follows again after the next start.
                let _ = self.save(record);
            }
        }
    }

    /// Make a new Artifact, or with `id` the next version of one of `owner`'s. A change
    /// without a title keeps the title.
    pub fn publish(
        &self,
        owner: &Owner,
        id: Option<Uuid>,
        name: Option<&str>,
        bundle: &Bundle,
        now: u64,
    ) -> Result<ArtifactInfo, String> {
        let name = name.map(title).transpose()?;
        let packed = bundle.pack().map_err(|error| error.to_string())?;
        // The slow part comes before the lock: every list of Terminals waits for that.
        let staged = ensure_private_dir(&self.dir)
            .and_then(|()| stage(&self.dir.join("new"), &packed))
            .map_err(|error| format!("cannot keep the Artifact: {error}"))?;
        let done = self.place(owner, id, name, bundle.bytes(), &staged, now);
        if done.is_err() {
            let _ = fs::remove_file(&staged);
        }
        done
    }

    fn place(
        &self,
        owner: &Owner,
        id: Option<Uuid>,
        name: Option<String>,
        bytes: u64,
        staged: &Path,
        now: u64,
    ) -> Result<ArtifactInfo, String> {
        let mut records = self.records.lock().unwrap();
        let before = match id {
            Some(id) => {
                let found = records.get(&id).filter(|record| record.of(owner));
                Some(found.ok_or("this session has no such Artifact")?.clone())
            }
            None => None,
        };
        if before.is_none() && records.values().filter(|r| r.of(owner)).count() >= PER_SESSION_MAX {
            return Err(format!(
                "this session has {PER_SESSION_MAX} Artifacts: change or delete one"
            ));
        }
        let info = ArtifactInfo {
            id: before.as_ref().map_or_else(Uuid::new_v4, |r| r.info.id),
            title: name
                .or_else(|| before.as_ref().map(|r| r.info.title.clone()))
                .ok_or("a new Artifact needs a title")?,
            version: before.as_ref().map_or(1, |r| r.info.version + 1),
            changed_at_ms: now,
            bytes,
            unseen: true,
        };
        let record = Record {
            info: info.clone(),
            terminal: owner.terminal,
            agent: owner.agent.clone(),
            session: owner.session.clone(),
            created_at_ms: before.as_ref().map_or(now, |r| r.created_at_ms),
            opened_at_ms: before.as_ref().map_or(0, |r| r.opened_at_ms),
        };
        let file = self.bundle(info.id, info.version);
        let saved = fs::rename(staged, &file).and_then(|()| self.save(&record));
        if let Err(error) = saved {
            let _ = fs::remove_file(&file);
            return Err(format!("cannot keep the Artifact: {error}"));
        }
        if let Some(before) = before {
            let _ = fs::remove_file(self.bundle(info.id, before.info.version));
        }
        records.insert(info.id, record);
        drop(records);
        self.make_room(info.id, HOST_BYTES_MAX);
        Ok(info)
    }

    fn make_room(&self, keep: Uuid, most: u64) {
        loop {
            let oldest = {
                let records = self.records.lock().unwrap();
                if records.values().map(|r| r.info.bytes).sum::<u64>() <= most {
                    return;
                }
                let others = records.values().filter(|r| r.info.id != keep);
                let used = |r: &&Record| r.info.changed_at_ms.max(r.opened_at_ms);
                others.min_by_key(used).map(|r| r.info.id)
            };
            if oldest.is_none_or(|id| self.delete(id, None).is_err()) {
                return;
            }
        }
    }

    /// Part of the bundle of version `version`: its bytes from `offset`, at most `len`, and the
    /// size of the whole. The first part counts as an opening.
    pub fn read(
        &self,
        id: Uuid,
        version: u32,
        offset: u64,
        len: u64,
        now: u64,
    ) -> Result<(Vec<u8>, u64), String> {
        use std::os::unix::fs::FileExt;
        let mut records = self.records.lock().unwrap();
        let record = records.get_mut(&id).ok_or(UNKNOWN)?;
        if record.info.version != version {
            return Err("this Artifact changed: open it again".into());
        }
        // Opened under the lock: a change removes the file, never what is open.
        let file = fs::File::open(self.bundle(id, version)).map_err(|error| error.to_string())?;
        if offset == 0 && now.saturating_sub(record.opened_at_ms) > OPENED_STEP_MS {
            record.opened_at_ms = now;
            let _ = self.save(record);
        }
        drop(records);
        let size = file.metadata().map_err(|error| error.to_string())?.len();
        let mut bytes = vec![0; len.min(size.saturating_sub(offset)) as usize];
        file.read_exact_at(&mut bytes, offset)
            .map_err(|error| error.to_string())?;
        Ok((bytes, size))
    }

    /// An opening that needed no reading: the device still had this version.
    pub fn opened(&self, id: Uuid, now: u64) -> Result<ArtifactInfo, String> {
        let mut records = self.records.lock().unwrap();
        let record = records.get_mut(&id).ok_or(UNKNOWN)?;
        if now.saturating_sub(record.opened_at_ms) > OPENED_STEP_MS {
            record.opened_at_ms = now;
            let _ = self.save(record);
        }
        Ok(record.info.clone())
    }

    /// The user opened or dismissed this version. Whether it was new to them.
    pub fn seen(&self, id: Uuid, version: u32) -> Result<bool, String> {
        let mut records = self.records.lock().unwrap();
        let record = records.get_mut(&id).ok_or(UNKNOWN)?;
        let new = version == record.info.version && std::mem::take(&mut record.info.unseen);
        if new {
            // Not saved: it is new again after the next start.
            let _ = self.save(record);
        }
        Ok(new)
    }

    /// Delete one; `owner`: only when it is theirs.
    pub fn delete(&self, id: Uuid, owner: Option<&Owner>) -> Result<(), String> {
        let mut records = self.records.lock().unwrap();
        let found = records.get(&id);
        let mine = found.filter(|record| owner.is_none_or(|owner| record.of(owner)));
        let version = mine.ok_or(UNKNOWN)?.info.version;
        // Without its record it is gone, also after a crash here.
        match fs::remove_file(self.record(id)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(format!("cannot delete the Artifact: {error}"));
            }
            _ => {}
        }
        let _ = fs::remove_file(self.bundle(id, version));
        records.remove(&id);
        Ok(())
    }

    /// Delete what nobody used for [`KEEP_MS`]. Whether anything went.
    pub fn sweep(&self, now: u64) -> bool {
        let records = self.records.lock().unwrap();
        let old = records.values().filter(|record| record.old(now));
        let old: Vec<_> = old.map(|record| record.info.id).collect();
        drop(records);
        old.into_iter()
            .filter(|id| self.delete(*id, None).is_ok())
            .count()
            > 0
    }

    /// The Artifact, whoever made it.
    pub fn info(&self, id: Uuid) -> Option<ArtifactInfo> {
        let records = self.records.lock().unwrap();
        records.get(&id).map(|record| record.info.clone())
    }

    /// Whether `id` is one of `owner`'s.
    pub fn holds(&self, owner: &Owner, id: Uuid) -> bool {
        let records = self.records.lock().unwrap();
        records.get(&id).is_some_and(|record| record.of(owner))
    }
}

/// Where an open file really is.
fn place_of(file: &fs::File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "linux")]
    return fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()));
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut path = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes, with the end mark.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        path.truncate(path.iter().position(|b| *b == 0).unwrap_or(0));
        Ok(std::ffi::OsString::from_vec(path).into())
    }
}

/// `path` has no links in it. Also not since then: a folder above can be replaced meanwhile.
fn read_file(path: &Path, left: &mut usize) -> Result<Vec<u8>, String> {
    let said = |error: io::Error| format!("{}: {error}", path.display());
    let mut options = fs::OpenOptions::new();
    // Neither a pipe that never answers nor a link that was put there meanwhile.
    let options = options
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    let file = options.open(path).map_err(said)?;
    if !file.metadata().map_err(said)?.is_file() {
        return Err(format!("{} is no regular file", path.display()));
    }
    if place_of(&file).map_err(said)? != path {
        return Err(format!("{} changed while it was read", path.display()));
    }
    let mut bytes = Vec::new();
    file.take(*left as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(said)?;
    if bytes.len() > *left {
        return Err(format!(
            "an Artifact is at most {} MB",
            BYTES_MAX / 1024 / 1024
        ));
    }
    *left -= bytes.len();
    Ok(bytes)
}

/// The page at `path`: one HTML file, or a folder with an `index.html`. Also what was left out
/// of a folder: hidden files, links and names that an Artifact cannot have.
pub fn collect(path: &Path) -> Result<(Bundle, Vec<String>), String> {
    if !path.is_absolute() {
        return Err("path must be absolute".into());
    }
    let real = fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut left = BYTES_MAX;
    let (mut bundle, mut out) = (Bundle::default(), Vec::new());
    if !real.is_dir() {
        let html = real
            .extension()
            .is_some_and(|end| end.eq_ignore_ascii_case("html") || end.eq_ignore_ascii_case("htm"));
        if !html {
            return Err("path must be an .html file or a folder with an index.html".into());
        }
        bundle
            .files
            .push((ENTRY.into(), read_file(&real, &mut left)?));
        return Ok((bundle, out));
    }
    if !real.join(ENTRY).is_file() {
        return Err(format!("the folder has no {ENTRY}"));
    }
    let mut folders = vec![(real, String::new())];
    while let Some((folder, prefix)) = folders.pop() {
        let entries = fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let mut entries = entries.flatten().collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            let kind = entry.file_type().map_err(|e| format!("{name}: {e}"))?;
            if !valid_path(&name) || entry.file_name().to_str().is_none() || kind.is_symlink() {
                if out.len() < 20 {
                    out.push(name);
                }
            } else if kind.is_dir() {
                folders.push((entry.path(), format!("{name}/")));
            } else {
                if bundle.files.len() == FILES_MAX {
                    return Err(format!("an Artifact has at most {FILES_MAX} files"));
                }
                bundle
                    .files
                    .push((name, read_file(&entry.path(), &mut left)?));
            }
        }
    }
    Ok((bundle, out))
}

#[cfg(test)]
#[path = "artifacts_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(session: Option<&str>) -> Owner {
        Owner {
            terminal: Uuid::from_u128(1),
            agent: "claude".into(),
            session: session.map(str::to_owned),
        }
    }

    fn page(text: &str) -> Bundle {
        Bundle {
            files: vec![(ENTRY.into(), text.as_bytes().to_vec())],
        }
    }

    fn whole(store: &Store, info: &ArtifactInfo, now: u64) -> Bundle {
        let (mut all, mut size) = (Vec::new(), 1);
        while (all.len() as u64) < size {
            let part = store.read(info.id, info.version, all.len() as u64, 7, now);
            let (bytes, full) = part.unwrap();
            all.extend(bytes);
            size = full;
        }
        Bundle::unpack(&all).unwrap()
    }

    #[test]
    fn a_change_keeps_the_id_and_only_the_newest_version() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("a"));
        let me = owner(Some("s"));
        let one = store.publish(&me, None, Some(" A \n title "), &page("1"), 10);
        let one = one.unwrap();
        assert_eq!((one.title.as_str(), one.version), ("A title", 1));
        let two = store
            .publish(&me, Some(one.id), None, &page("2"), 20)
            .unwrap();
        assert_eq!(
            (two.id, two.title.as_str(), two.version),
            (one.id, "A title", 2)
        );
        assert_eq!(whole(&store, &two, 30), page("2"));
        assert!(store.read(one.id, 1, 0, 9, 30).is_err());
        // One record and one bundle.
        assert_eq!(fs::read_dir(dir.path().join("a")).unwrap().count(), 2);
        // The same after a new start.
        let store = Store::open(dir.path().join("a"));
        assert_eq!(store.list(&me), vec![two.clone()]);
        assert_eq!(whole(&store, &two, 30), page("2"));
    }

    /// A change that cannot be kept leaves the version before as it was, also after a new start,
    /// whichever of its files could not be written.
    #[test]
    fn a_change_that_fails_keeps_the_version_before() {
        for end in ["json", "2.bundle"] {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().join("a");
            let store = Store::open(at.clone());
            let me = owner(Some("s"));
            let one = store.publish(&me, None, Some("x"), &page("1"), 10).unwrap();
            // Something that no file can replace, whoever runs this test.
            let blocked = at.join(format!("{}.{end}", one.id));
            let aside = dir.path().join("aside");
            let _ = fs::rename(&blocked, &aside);
            fs::create_dir_all(blocked.join("in-the-way")).unwrap();
            let failed = store.publish(&me, Some(one.id), None, &page("2"), 20);
            assert!(failed.is_err(), "{end}: {failed:?}");
            assert_eq!(store.list(&me), vec![one.clone()], "{end}");
            assert_eq!(whole(&store, &one, 30), page("1"), "{end}");
            fs::remove_dir_all(&blocked).unwrap();
            let _ = fs::rename(&aside, &blocked);
            let store = Store::open(at.clone());
            assert_eq!(store.list(&me).len(), 1, "{end}");
            assert_eq!(whole(&store, &one, 30), page("1"), "{end}");
            let left = fs::read_dir(&at).unwrap().count();
            assert_eq!(left, 2, "{end}: nothing of the other stays");
        }
    }

    #[test]
    fn a_full_host_lets_go_of_the_oldest() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("a"));
        let mut made = Vec::new();
        for n in 1..=3 {
            let me = owner(Some(&n.to_string()));
            made.push(store.publish(&me, None, Some("x"), &page("1"), n).unwrap());
        }
        store.opened(made[0].id, OPENED_STEP_MS * 2).unwrap();
        store.make_room(made[2].id, made[0].bytes * 2);
        assert!(store.info(made[1].id).is_none());
        assert!(store.info(made[0].id).is_some() && store.info(made[2].id).is_some());
        store.make_room(made[2].id, 0);
        assert_eq!(fs::read_dir(dir.path().join("a")).unwrap().count(), 2);
    }

    #[test]
    fn a_folder_that_became_a_link_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(dir.join("secret")).unwrap();
        fs::write(dir.join("secret/x.txt"), "x").unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), dir.join("sub")).unwrap();
        assert!(read_file(&dir.join("sub/x.txt"), &mut 100).is_err());
        assert!(read_file(&dir.join("secret/x.txt"), &mut 100).is_ok());
    }

    #[test]
    fn a_session_sees_and_changes_only_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("a"));
        let (me, other) = (owner(Some("s")), owner(Some("t")));
        let mine = store.publish(&me, None, Some("x"), &page("1"), 1).unwrap();
        assert!(store.list(&other).is_empty());
        let changed = store.publish(&other, Some(mine.id), None, &page("2"), 2);
        assert!(changed.is_err());
        assert!(store.delete(mine.id, Some(&other)).is_err());
        // The same session in another Terminal, after a resume.
        let resumed = Owner {
            terminal: Uuid::from_u128(2),
            ..me.clone()
        };
        assert_eq!(store.list(&resumed).len(), 1);
        store.delete(mine.id, Some(&resumed)).unwrap();
        assert_eq!(fs::read_dir(dir.path().join("a")).unwrap().count(), 0);
        assert_eq!(store.read(mine.id, 1, 0, 9, 3).unwrap_err(), UNKNOWN);
    }

    #[test]
    fn what_was_made_before_the_session_had_a_name_follows_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("a"));
        store
            .publish(&owner(None), None, Some("x"), &page("1"), 1)
            .unwrap();
        assert_eq!(store.list(&owner(None)).len(), 1);
        store.follow(&owner(Some("s")));
        assert_eq!(store.list(&owner(Some("s"))).len(), 1);
        // The Terminal goes on to another session.
        store.follow(&owner(Some("t")));
        assert!(store.list(&owner(Some("t"))).is_empty());
    }

    #[test]
    fn thirty_days_without_use_delete_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("a"));
        let me = owner(Some("s"));
        let made = store
            .publish(&me, None, Some("x"), &page("1"), DAY_MS)
            .unwrap();
        assert!(!store.sweep(31 * DAY_MS));
        store.opened(made.id, 31 * DAY_MS).unwrap();
        let store = Store::open(dir.path().join("a"));
        assert!(!store.sweep(61 * DAY_MS));
        assert!(store.sweep(61 * DAY_MS + 1));
        assert!(store.list(&me).is_empty());
        // A change is a use too, also of one that nobody opens.
        let made = store
            .publish(&me, None, Some("x"), &page("1"), DAY_MS)
            .unwrap();
        store
            .publish(&me, Some(made.id), None, &page("2"), 20 * DAY_MS)
            .unwrap();
        assert!(!store.sweep(50 * DAY_MS));
        assert!(store.sweep(50 * DAY_MS + 1));
    }

    #[test]
    fn a_session_holds_a_limited_number() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("a"));
        let me = owner(Some("s"));
        for n in 0..PER_SESSION_MAX {
            store
                .publish(&me, None, Some("x"), &page("1"), n as u64)
                .unwrap();
        }
        assert!(store.publish(&me, None, Some("x"), &page("1"), 99).is_err());
    }

    #[test]
    fn a_crash_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("a");
        let me = owner(Some("s"));
        let made = Store::open(at.clone())
            .publish(&me, None, Some("x"), &page("1"), 1)
            .unwrap();
        for name in [
            format!("{}.2.bundle", made.id),
            format!("{}.1.bundle", Uuid::new_v4()),
            "x.tmp".into(),
        ] {
            fs::write(at.join(name), b"half").unwrap();
        }
        // A record of a newer Ottiri keeps its bundle.
        let newer = Uuid::new_v4();
        fs::write(at.join(format!("{newer}.json")), b"{}").unwrap();
        fs::write(at.join(format!("{newer}.1.bundle")), b"x").unwrap();
        let store = Store::open(at.clone());
        assert_eq!(whole(&store, &made, 2), page("1"));
        assert_eq!(fs::read_dir(&at).unwrap().count(), 4);
    }

    #[test]
    fn a_folder_is_taken_without_hidden_files_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        assert!(collect(at).is_err());
        fs::create_dir_all(at.join("img")).unwrap();
        fs::write(at.join("index.html"), "<p>").unwrap();
        fs::write(at.join("img/a.svg"), "<svg/>").unwrap();
        fs::write(at.join(".env"), "SECRET").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", at.join("link")).unwrap();
        let (bundle, out) = collect(at).unwrap();
        let mut names: Vec<_> = bundle.files.iter().map(|(name, _)| name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["img/a.svg", "index.html"]);
        assert_eq!(out, [".env", "link"]);
        bundle.pack().unwrap();
        // One file, whatever its name.
        fs::write(at.join("Report.HTML"), "<b>").unwrap();
        let (one, _) = collect(&at.join("Report.HTML")).unwrap();
        assert_eq!(one, page("<b>"));
        assert!(collect(&at.join("img/a.svg")).is_err());
        assert!(collect(Path::new("index.html")).is_err());
    }
}

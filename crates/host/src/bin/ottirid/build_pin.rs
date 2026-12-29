//! Prevent an experimental Host from implicitly upgrading another build's state, and
//! move a stopped profile between builds when the owner asks for it explicitly.
//! This is an accident guard, not authentication against another same-user process.
//!
//! Every function here requires the caller to hold PreparedProfile's exclusive lifetime
//! lease, so no Host serves the profile meanwhile.
//!
//! [`upgrade`] and [`rollback`] change only which build the profile is pinned to. Host
//! records are never rewound: they hold rights, ended sessions and Permission Prompt id
//! floors, so putting an old copy back could restore revoked Control, restart ended work or
//! reuse a prompt id. The copy taken by [`upgrade`] is for the owner to inspect.
//! A build that changes the record format must raise `STATE_VERSION` and bring its own
//! tested conversion: until then both commands refuse records of another version.
use ottiri_core::terminal::state::{StateFile, STATE_VERSION};
use ottiri_platform::files::{self, Open as _};
use ottiri_profile::ProfilePaths;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

const PIN: &str = "host.build";
/// The format of a profile whose Host never saved any record. The lowest one, so a later
/// format is refused rather than guessed.
const FIRST_FORMAT: u32 = 1;

/// One upgrade, stored under the name of its target build. An interrupted later upgrade
/// therefore never replaces the record the current build needs for its own rollback.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Journal {
    v: u32,
    from: String,
    to: String,
    record_version: u32,
    /// The Host records before the upgrade, verbatim, for inspection only.
    records: Option<String>,
}

fn journal_name(to: &str) -> String {
    format!("host.upgrade.{to}")
}

fn digest(mut image: File) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut image, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// Hash the running image rather than a path that may already have been replaced.
fn running_digest() -> io::Result<String> {
    digest(File::open(ottiri_platform::process::program(
        std::process::id() as i32,
    )?)?)
}

fn pin_for(paths: &ProfilePaths, digest: &str) -> io::Result<Vec<u8>> {
    let mut pin = format!("ottiri-host-v1\n{digest}\n").into_bytes();
    pin.extend_from_slice(
        files::canonical(&paths.root)?
            .as_os_str()
            .as_encoded_bytes(),
    );
    Ok(pin)
}

/// A private state file, or `None` when it does not exist. Never follows a symlink.
fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut file = match OpenOptions::new().read(true).no_follow().open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    file.read_to_end(&mut found)?;
    Ok(Some(found))
}

/// Replace `name` in the profile's state directory durably.
fn write(paths: &ProfilePaths, name: &str, bytes: &[u8]) -> io::Result<()> {
    // Test hook (debug builds): die as a crash would, just before this file is replaced.
    if cfg!(debug_assertions)
        && std::env::var("OTTIRID_TEST_DIE_BEFORE").is_ok_and(|stop| name.starts_with(&stop))
    {
        std::process::exit(86);
    }
    let temp = paths
        .xdg_state
        .join(format!(".{name}.{}", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .private()
        .open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, paths.xdg_state.join(name))?;
        files::sync_dir(&paths.xdg_state)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

/// Whether the running build is the one this profile is pinned to. Changes nothing.
pub(super) fn is_pinned(paths: &ProfilePaths) -> io::Result<bool> {
    let expected = pin_for(paths, &running_digest()?)?;
    Ok(read(&paths.xdg_state.join(PIN))? == Some(expected))
}

pub(super) fn check(paths: &ProfilePaths) -> io::Result<()> {
    let digest = running_digest()?;
    let expected = pin_for(paths, &digest)?;
    if let Some(found) = read(&paths.xdg_state.join(PIN))? {
        if found == expected {
            return Ok(());
        }
        let previous = found
            .split(|&b| b == b'\n')
            .nth(1)
            .filter(|s| is_digest(s))
            .and_then(|s| std::str::from_utf8(s).ok())
            .unwrap_or("invalid");
        return Err(io::Error::other(format!("profile path or Host build differs (recorded {previous}, running {digest}); use the original Host and path, a fresh profile, or an explicit `upgrade --from ORIGINAL_OTTIRID`")));
    }
    if paths.host_state().try_exists()? {
        return Err(io::Error::other(
            "existing Host state has no build pin; use the original Host or a fresh profile",
        ));
    }
    write(paths, PIN, &expected)
}

fn is_digest(s: &[u8]) -> bool {
    s.len() == 64 && s.iter().all(u8::is_ascii_hexdigit)
}

/// Whether everything in `raw` survived a round trip through this build's types. The
/// record types skip what they cannot read, rights included, and the next save would erase
/// it.
fn preserved(raw: &Value, typed: &Value) -> bool {
    match (raw, typed) {
        (Value::Object(raw), Value::Object(typed)) => raw.iter().all(|(key, value)| {
            value.is_null() || typed.get(key).is_some_and(|kept| preserved(value, kept))
        }),
        (Value::Array(raw), Value::Array(typed)) => {
            raw.len() == typed.len() && raw.iter().zip(typed).all(|(a, b)| preserved(a, b))
        }
        _ => raw == typed,
    }
}

fn parse_records(text: &str) -> io::Result<StateFile> {
    let unreadable = |e| io::Error::other(format!("unreadable Host records: {e}"));
    let raw: Value = serde_json::from_str(text).map_err(unreadable)?;
    let records: StateFile = serde_json::from_str(text).map_err(unreadable)?;
    if records.version != STATE_VERSION {
        return Err(io::Error::other(format!(
            "Host records have format {}, this build knows {STATE_VERSION}",
            records.version
        )));
    }
    if !preserved(&raw, &serde_json::to_value(&records)?) {
        return Err(io::Error::other(
            "Host records contain rights or settings this build would drop",
        ));
    }
    Ok(records)
}

/// The profile's current Host records, `None` before the Host saved any. The Host itself
/// would move an unreadable file aside and start empty; a build change must refuse instead.
fn current_records(paths: &ProfilePaths) -> io::Result<Option<(String, StateFile)>> {
    let Some(bytes) = read(&paths.host_state().join("daemon/terminals.json"))? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes)
        .map_err(|e| io::Error::other(format!("unreadable Host records: {e}")))?;
    let records = parse_records(&text)?;
    Ok(Some((text, records)))
}

/// Sessions the next Host start brings back; one being ended is not.
fn sessions(records: &StateFile) -> HashSet<uuid::Uuid> {
    let open = records.terminals.iter().filter(|t| !t.closing);
    open.map(|t| t.terminal).collect()
}

/// Pin a stopped profile of the build at `original` to the running build. The pin is
/// written last: an interruption before it leaves the profile with the original build.
pub(super) fn upgrade(paths: &ProfilePaths, original: &Path) -> io::Result<String> {
    let from = digest(File::open(original)?)?;
    let to = running_digest()?;
    if from == to {
        return Err(io::Error::other(
            "--from names this same build; nothing to upgrade",
        ));
    }
    let pin = read(&paths.xdg_state.join(PIN))?;
    if pin == Some(pin_for(paths, &to)?) {
        return Err(io::Error::other("the profile already uses this build"));
    }
    if pin != Some(pin_for(paths, &from)?) {
        return Err(io::Error::other(
            "the profile is not pinned to the --from build at this path",
        ));
    }
    let current = current_records(paths)?;
    let count = current.as_ref().map_or(0, |(_, r)| sessions(r).len());
    let journal = Journal {
        v: 1,
        record_version: current.as_ref().map_or(FIRST_FORMAT, |(_, r)| r.version),
        records: current.map(|(text, _)| text),
        from,
        to,
    };
    write(
        paths,
        &journal_name(&journal.to),
        &serde_json::to_vec(&journal)?,
    )?;
    write(paths, PIN, &pin_for(paths, &journal.to)?)?;
    Ok(format!(
        "upgraded {} -> {}; {count} session record(s) kept. The next Host start creates new processes for them.\nTo go back, stop the Host and run `rollback --to` with {}. Keep that file.",
        &journal.from[..12],
        &journal.to[..12],
        original.display()
    ))
}

/// Pin a stopped profile back to the build at `original`, which its current build was
/// upgraded from. Current records stay. `original` must still exist, or no build could
/// serve the profile afterwards.
pub(super) fn rollback(paths: &ProfilePaths, original: &Path) -> io::Result<String> {
    let from = digest(File::open(original)?)?;
    let running = running_digest()?;
    let pin = read(&paths.xdg_state.join(PIN))?;
    if pin == Some(pin_for(paths, &from)?) {
        return Err(io::Error::other("the profile already uses the --to build"));
    }
    if pin != Some(pin_for(paths, &running)?) {
        return Err(io::Error::other(
            "run rollback with the build the profile uses now",
        ));
    }
    let name = journal_name(&running);
    let journal = read(&paths.xdg_state.join(&name))?
        .ok_or_else(|| io::Error::other("no upgrade to roll back"))?;
    let journal: Journal = serde_json::from_slice(&journal)
        .map_err(|e| io::Error::other(format!("malformed upgrade record: {e}")))?;
    if journal.v != 1 || journal.to != running || journal.from != from {
        return Err(io::Error::other(
            "the profile was not upgraded from the --to build",
        ));
    }
    let current = current_records(paths)?;
    if let Some((_, records)) = &current {
        if records.version != journal.record_version {
            return Err(io::Error::other(format!(
                "Host records now have format {}, the --to build used {}",
                records.version, journal.record_version
            )));
        }
    }
    let kept = current.map_or_else(HashSet::new, |(_, r)| sessions(&r));
    write(paths, PIN, &pin_for(paths, &from)?)?;

    let mut report = format!(
        "rolled back {} -> {}; {} current session record(s) kept",
        &running[..12],
        &from[..12],
        kept.len()
    );
    match journal.records.as_deref().map(parse_records) {
        None => {}
        Some(Ok(before)) => {
            for missing in sessions(&before).difference(&kept) {
                report.push_str(&format!(
                    "\nnot restored: {missing} (ended or lost since the upgrade; see {})",
                    paths.xdg_state.join(&name).display()
                ));
            }
        }
        Some(Err(error)) => report.push_str(&format!(
            "\nwarning: cannot compare with the sessions before the upgrade: {error}"
        )),
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Another build takes over the Host's records only when it can keep all of them. It reads
    /// past a list entry that it does not know, wherever that stands, and would save the rest.
    #[test]
    fn records_with_an_entry_that_would_be_lost_are_refused() {
        let known = |session: &str| json!({"agent": "claude", "sessionId": session, "cwd": "/p", "startupParameters": ["--verbose"]});
        let newer = json!({"agent": "claude", "sessionId": 7, "cwd": "/p"});
        let parse = |settings: Value| {
            let file =
                json!({"version": STATE_VERSION, "terminals": [], "sessionSettings": settings});
            parse_records(&file.to_string())
        };
        let kept = parse(json!([known("a"), known("b")])).unwrap();
        assert_eq!(kept.session_settings.len(), 2);
        for settings in [
            json!([newer]),
            json!([newer, known("a")]),
            json!([known("a"), newer]),
            json!({"a": known("a")}),
        ] {
            let why = parse(settings.clone()).err().map(|error| error.to_string());
            assert!(
                why.as_ref().is_some_and(|why| why.contains("would drop")),
                "{settings}: {why:?}"
            );
        }
    }
}

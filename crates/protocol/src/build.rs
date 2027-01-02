//! Build identity: which build of a version a Desktop or Daemon is. The
//! `version` stays the plain release number; a [`BuildId`] names the commit, a digest of the
//! uncommitted changes (if any) and the commit time. Unknown (built without git): `None`.
//!
//! Each binary embeds its identity as a stamp string written by `ottiri-buildinfo`:
//! `@@OTTIRI-BUILD-V1:<display>:<time>@@`, or `@@OTTIRI-BUILD-V1:unknown@@`. [`scan_stamp`]
//! finds it in a binary's bytes, so a binary for another platform can be checked without
//! running it.

use serde::{Deserialize, Serialize};
use std::fmt;

/// The start of an embedded stamp (`@@OTTIRI-BUILD-V1:`), each byte plus one. The binary that
/// carries this scanner must never contain the prefix itself: the linker packs string
/// constants back to back, so the prefix, `unknown` and `@@` could line up into a stamp.
const PREFIX_SHIFTED: [u8; 18] = shift(b"@@OTTIRI-BUILD-V1:");
const STAMP_END: &str = "@@";
const UNKNOWN: &str = "unknown";

const fn shift<const N: usize>(s: &[u8; N]) -> [u8; N] {
    let mut out = [0; N];
    let mut i = 0;
    while i < N {
        out[i] = s[i] + 1;
        i += 1;
    }
    out
}

fn prefix_at(bytes: &[u8]) -> bool {
    bytes.len() >= PREFIX_SHIFTED.len()
        && bytes
            .iter()
            .zip(PREFIX_SHIFTED)
            .all(|(b, p)| b.wrapping_add(1) == p)
}

/// How far the search for the prefix goes on when the last byte it looked at is the index: to where
/// that byte comes last in the prefix, or past it.
const SKIPS: [usize; 256] = {
    let mut skips = [PREFIX_SHIFTED.len(); 256];
    let mut i = 0;
    while i + 1 < PREFIX_SHIFTED.len() {
        skips[(PREFIX_SHIFTED[i] - 1) as usize] = PREFIX_SHIFTED.len() - 1 - i;
        i += 1;
    }
    skips
};

/// Where the next prefix is, from `at` on. A program has many megabytes, and a debug build reads
/// each byte slowly: this looks only at every 18th when it can.
fn find_prefix(bytes: &[u8], mut at: usize) -> Option<usize> {
    while let Some(last) = bytes.get(at + PREFIX_SHIFTED.len() - 1) {
        if prefix_at(&bytes[at..]) {
            return Some(at);
        }
        at += SKIPS[*last as usize];
    }
    None
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BuildId {
    /// The first 12 lowercase hex digits of the commit.
    pub commit: String,
    /// 12 lowercase hex digits of the digest of the uncommitted changes; `None` when clean.
    pub dirty: Option<String>,
    /// The commit's time, unix seconds. Diagnostic only: [`BuildId::same`] ignores it.
    pub time: u64,
}

impl BuildId {
    /// `85ee920a1b2c`, or `85ee920a1b2c+d.3f9a01c2b4e5` with uncommitted changes.
    pub fn display(&self) -> String {
        self.to_string()
    }

    /// How Ottiri names a build to people: its day and its commit.
    pub fn name(&self) -> String {
        format!("{} · {self}", day(self.time))
    }

    /// The same build: commit and digest equal (the time is diagnostic only).
    pub fn same(&self, other: &BuildId) -> bool {
        self.commit == other.commit && self.dirty == other.dirty
    }

    /// Parses [`BuildId::display`]'s form plus a time.
    fn parse_display(display: &str, time: u64) -> Option<BuildId> {
        let (commit, dirty) = match display.split_once("+d.") {
            Some((c, d)) => (c, Some(d)),
            None => (display, None),
        };
        if !is_hex12(commit) || !dirty.is_none_or(is_hex12) {
            return None;
        }
        Some(BuildId {
            commit: commit.to_string(),
            dirty: dirty.map(str::to_string),
            time,
        })
    }
}

/// The day of a time in Unix seconds, in UTC.
pub fn day(time: u64) -> String {
    // Days since 1970 to a date, after Howard Hinnant's `civil_from_days`.
    let days = (time / 86_400) as i64 + 719_468;
    let era = days / 146_097;
    let of_era = days % 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year + era * 400 + i64::from(month <= 2);
    format!("{year}-{month:02}-{day:02}")
}

impl fmt::Display for BuildId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.dirty {
            Some(d) => write!(f, "{}+d.{d}", self.commit),
            None => f.write_str(&self.commit),
        }
    }
}

fn is_hex12(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The identity a stamp string names: `Ok(None)` for `unknown`, `Err` when `s` is not
/// exactly one stamp.
pub fn parse_stamp(s: &str) -> Result<Option<BuildId>, String> {
    match match_at(s.as_bytes(), 0) {
        Some((b, len)) if len == s.len() => Ok(b),
        _ => Err(format!("not a build stamp: {s:?}")),
    }
}

/// The identity stamped into a binary. Every full match must agree; no match is an error.
pub fn scan_stamp(bytes: &[u8]) -> Result<Option<BuildId>, String> {
    let mut found: Option<Option<BuildId>> = None;
    let mut i = 0;
    while let Some(at) = find_prefix(bytes, i) {
        match match_at(bytes, at) {
            Some((b, len)) => {
                match &found {
                    None => found = Some(b),
                    Some(f) if *f == b => {}
                    Some(f) => {
                        return Err(format!(
                            "ambiguous build stamps: {} and {}",
                            show(f.as_ref()),
                            show(b.as_ref())
                        ))
                    }
                }
                i = at + len;
            }
            None => i = at + 1,
        }
    }
    found.ok_or_else(|| "no build stamp".to_string())
}

fn show(b: Option<&BuildId>) -> String {
    b.map_or_else(|| UNKNOWN.to_string(), |b| b.to_string())
}

/// A full stamp starting at `at`: its identity and length.
fn match_at(bytes: &[u8], at: usize) -> Option<(Option<BuildId>, usize)> {
    let rest = bytes.get(at..)?;
    if !prefix_at(rest) {
        return None;
    }
    let head = PREFIX_SHIFTED.len();
    let rest = &rest[head..];
    let unknown = [UNKNOWN, STAMP_END].concat();
    if rest.starts_with(unknown.as_bytes()) {
        return Some((None, head + unknown.len()));
    }
    // `<display>:<time>@@`: display is at most 12 + 3 + 12 bytes, time at most 20 digits.
    let window = &rest[..rest.len().min(27 + 1 + 20 + STAMP_END.len())];
    let colon = window.iter().position(|b| *b == b':')?;
    let display = std::str::from_utf8(&window[..colon]).ok()?;
    let after = &window[colon + 1..];
    let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || !after[digits..].starts_with(STAMP_END.as_bytes()) {
        return None;
    }
    let time: u64 = std::str::from_utf8(&after[..digits]).ok()?.parse().ok()?;
    let b = BuildId::parse_display(display, time)?;
    Some((Some(b), head + colon + 1 + digits + STAMP_END.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(commit: &str, dirty: Option<&str>, time: u64) -> BuildId {
        BuildId {
            commit: commit.into(),
            dirty: dirty.map(Into::into),
            time,
        }
    }

    #[test]
    fn display_and_same() {
        let clean = id("85ee920a1b2c", None, 1);
        let dirty = id("85ee920a1b2c", Some("3f9a01c2b4e5"), 1);
        assert_eq!(clean.display(), "85ee920a1b2c");
        assert_eq!(dirty.display(), "85ee920a1b2c+d.3f9a01c2b4e5");
        assert!(clean.same(&id("85ee920a1b2c", None, 2)), "time is ignored");
        assert!(!clean.same(&dirty));
        assert!(!clean.same(&id("000000000000", None, 1)));
    }

    #[test]
    fn the_shifted_prefix_is_the_prefix() {
        assert!(prefix_at(b"@@OTTIRI-BUILD-V1:"));
        assert!(!prefix_at(b"@@OTTIRI-BUILD-V1"));
        assert!(!prefix_at(b"@@OTTIRI-BUILD-V2:"));
    }

    #[test]
    fn stamp_round_trip() {
        let dirty = id("85ee920a1b2c", Some("3f9a01c2b4e5"), 1760000000);
        let s = format!("@@OTTIRI-BUILD-V1:{}:{}@@", dirty.display(), dirty.time);
        assert_eq!(parse_stamp(&s), Ok(Some(dirty)));
        assert_eq!(parse_stamp("@@OTTIRI-BUILD-V1:unknown@@"), Ok(None));
        for bad in [
            "@@OTTIRI-BUILD-V1:85ee920a1b2c:1760000000@",
            "@@OTTIRI-BUILD-V1:85ee920a1b2c:1760000000@@x",
            "@@OTTIRI-BUILD-V1:85EE920A1B2C:1@@",
            "@@OTTIRI-BUILD-V1:85ee920a1b2c:@@",
            "@@OTTIRI-BUILD-V1:85ee920a1b2c+d.3f9a:1@@",
            "@@OTTIRI-BUILD-V1::1@@",
            "@@OTTIRI-BUILD-V1:",
            "",
        ] {
            assert!(parse_stamp(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn scan_finds_one_agreeing_stamp() {
        let one = b"\x00junk@@OTTIRI-BUILD-V1:85ee920a1b2c:1760000000@@\x00more";
        assert_eq!(
            scan_stamp(one),
            Ok(Some(id("85ee920a1b2c", None, 1760000000)))
        );
        // The bare prefix (a scanner's own constant) and junk after it are not stamps.
        let mut twice = b"@@OTTIRI-BUILD-V1:\x00@@OTTIRI-BUILD-V1:zzz@@".to_vec();
        twice.extend_from_slice(one);
        twice.extend_from_slice(one);
        assert_eq!(scan_stamp(&twice), scan_stamp(one));
        assert_eq!(
            scan_stamp(b"x@@OTTIRI-BUILD-V1:unknown@@y"),
            Ok(None),
            "unknown is a stamp too"
        );
        assert_eq!(scan_stamp(b"no stamp here"), Err("no build stamp".into()));
        assert_eq!(
            scan_stamp(b"@@OTTIRI-BUILD-V1:"),
            Err("no build stamp".into())
        );
        let two = [
            &one[..],
            b"@@OTTIRI-BUILD-V1:000000000000:1@@",
            b"@@OTTIRI-BUILD-V1:unknown@@",
        ]
        .concat();
        assert!(scan_stamp(&two).unwrap_err().contains("ambiguous"));
        // A stamp right at the end of the bytes.
        assert_eq!(
            scan_stamp(b"@@OTTIRI-BUILD-V1:85ee920a1b2c+d.3f9a01c2b4e5:5@@"),
            Ok(Some(id("85ee920a1b2c", Some("3f9a01c2b4e5"), 5)))
        );
    }

    /// A stamp is found wherever it lies, whatever part of a prefix comes before it.
    #[test]
    fn scan_finds_a_stamp_after_anything() {
        let stamp = b"@@OTTIRI-BUILD-V1:85ee920a1b2c:5@@";
        let found = Ok(Some(id("85ee920a1b2c", None, 5)));
        for from in 0..18 {
            for to in from..=18 {
                for more in 0..20 {
                    let junk = [&stamp[from..to], &vec![b'x'; more]].concat();
                    let bytes = [&junk[..], stamp].concat();
                    assert_eq!(scan_stamp(&bytes), found, "{from}..{to} and {more}");
                }
            }
        }
    }

    #[test]
    fn json_shape() {
        let b = id("85ee920a1b2c", None, 1760000000);
        assert_eq!(
            serde_json::to_string(&b).unwrap(),
            r#"{"commit":"85ee920a1b2c","dirty":null,"time":1760000000}"#
        );
        let back: BuildId =
            serde_json::from_str(r#"{"commit":"85ee920a1b2c","dirty":"3f9a01c2b4e5","time":1}"#)
                .unwrap();
        assert_eq!(back.display(), "85ee920a1b2c+d.3f9a01c2b4e5");
    }
}

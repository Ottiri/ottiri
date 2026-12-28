//! The lines Ottiri's programs log: `<rfc3339> <LEVEL> <message>`.

use std::fmt;

/// One log line, `<rfc3339> <LEVEL> <message>\n`. URLs in the message lose their user
/// info, query and fragment ([`redact_urls`]); control characters (a multi-line error from
/// another program, say) are escaped, so a line is always one entry.
pub fn line(level: &str, msg: fmt::Arguments<'_>) -> String {
    let now = crate::time::system_time_to_iso(std::time::SystemTime::now());
    let mut out = format!("{now} {level} ");
    for c in redact_urls(&msg.to_string()).chars() {
        if c.is_control() && c != '\t' {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out.push('\n');
    out
}

/// `text` with every URL (`scheme://…`) cut to `scheme://host[:port]/path`: user info
/// (`user:password@`) goes, and a query or fragment becomes `?…`. Signed download links,
/// login callbacks and credentials in a URL must not reach a log file.
pub fn redact_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let before = &rest[..at];
        let scheme_len = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
            .count();
        let after = &rest[at + 3..];
        let end = after
            .find(|c: char| c.is_whitespace() || "\"'<>()[]{}`".contains(c))
            .unwrap_or(after.len());
        out.push_str(before);
        out.push_str("://");
        if scheme_len == 0 {
            rest = after;
            continue;
        }
        let url = &after[..end];
        let auth_end = url.find(['/', '?', '#']).unwrap_or(url.len());
        let (auth, tail) = url.split_at(auth_end);
        out.push_str(auth.rsplit_once('@').map_or(auth, |(_, host)| host));
        match tail.find(['?', '#']) {
            Some(q) => {
                out.push_str(&tail[..q]);
                out.push_str("?…");
            }
            None => out.push_str(tail),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_timestamped_and_single() {
        let l = line("WARN", format_args!("a\nb\r{}", 1));
        assert!(l.ends_with(" WARN a\\nb\\r1\n"), "{l}");
        assert_eq!(l.matches('\n').count(), 1);
        // `2026-12-08T10:00:00Z`-like prefix.
        assert_eq!(&l[4..5], "-");
        assert_eq!(&l[10..11], "T");
    }

    #[test]
    fn urls_lose_credentials_query_and_fragment() {
        let r = redact_urls(
            "a: https://user:secret@get.example/v1/x.AppImage?sig=abc&exp=1 (for url \
             (http://127.0.0.1:9/latest#frag)) ftp://h/p, not://, :// ok",
        );
        assert_eq!(
            r,
            "a: https://get.example/v1/x.AppImage?… (for url (http://127.0.0.1:9/latest?…)) \
             ftp://h/p, not://, :// ok"
        );
        let l = line(
            "WARN",
            format_args!("open https://login.example/cb?code=1234&state=x failed"),
        );
        assert!(
            l.ends_with(" WARN open https://login.example/cb?… failed\n"),
            "{l}"
        );
        assert!(!l.contains("1234"));
        // Unchanged without a URL.
        assert_eq!(redact_urls("plain text: a@b ?q"), "plain text: a@b ?q");
    }
}

#[cfg(test)]
#[path = "log_file_properties.rs"]
mod properties;

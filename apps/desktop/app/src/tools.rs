//! What an agent gave a tool and got back, for people. Most of it is JSON: its fields are shown
//! as lines, and texts of several lines as they are.
use crate::markdown::{self, Block, Kind};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::Value;

/// A longer text gets lines of its own.
const SHORT: usize = 160;

/// The fields of an object in the order in which the agent wrote them: the old text of a change
/// comes before the new one.
struct Fields(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> Visitor<'de> for Read {
            type Value = Fields;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
                let mut fields = Vec::new();
                while let Some(field) = map.next_entry()? {
                    fields.push(field);
                }
                Ok(Fields(fields))
            }
        }
        from.deserialize_map(Read)
    }
}

/// `cut`: the Host left out the end.
pub fn readable(text: &str, cut: bool) -> Vec<Block> {
    let starts = text.trim_start();
    if starts.starts_with('{') {
        let whole = || cut.then(|| closed(starts)).flatten();
        let fields = serde_json::from_str(starts).ok().or_else(whole);
        if let Some(fields) = fields.filter(|fields: &Fields| !fields.0.is_empty()) {
            return shown(&fields);
        }
    }
    let list = starts
        .starts_with('[')
        .then(|| serde_json::from_str::<Value>(starts).ok());
    match list.flatten() {
        Some(list) => markdown::plain(&pretty(&list), Kind::Code),
        None => markdown::plain(text, Kind::Code),
    }
}

/// The command that a call runs, when it runs one.
pub fn command(text: &str, cut: bool) -> Option<String> {
    let text = text.trim_start();
    let whole = || cut.then(|| closed(text)).flatten();
    let fields: Fields = serde_json::from_str(text).ok().or_else(whole)?;
    let mut fields = fields.0.into_iter();
    let (_, value) = fields.find(|(key, _)| matches!(key.as_str(), "command" | "cmd"))?;
    match value {
        Value::String(text) => Some(text),
        Value::Array(words) => {
            let words: Vec<_> = words.iter().filter_map(Value::as_str).collect();
            Some(words.join(" "))
        }
        _ => None,
    }
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// `file_path` and `filePath` as "File path".
fn name(key: &str) -> String {
    let mut out = String::new();
    for c in key.chars() {
        match c {
            '_' | '-' => out.push(' '),
            c if out.is_empty() => out.extend(c.to_uppercase()),
            c if c.is_uppercase() && out.ends_with(char::is_lowercase) => {
                out.push(' ');
                out.extend(c.to_lowercase());
            }
            c => out.push(c),
        }
    }
    out
}

fn shown(Fields(fields): &Fields) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut lines = Vec::new();
    for (key, value) in fields {
        let code = matches!(key.as_str(), "command" | "cmd");
        let text = match value {
            Value::Null => continue,
            Value::String(text) => text.clone(),
            Value::Array(_) | Value::Object(_) => pretty(value),
            value => value.to_string(),
        };
        let nested = value.is_array() || value.is_object();
        if !code && !nested && !text.contains('\n') && text.chars().count() <= SHORT {
            lines.push(format!("{}: {text}", name(key)));
            continue;
        }
        if !code {
            lines.push(format!("{}:", name(key)));
        }
        if !lines.is_empty() {
            blocks.extend(markdown::prose(&std::mem::take(&mut lines).join("\n")));
        }
        blocks.extend(markdown::plain(text.trim_matches('\n'), Kind::Code));
    }
    if !lines.is_empty() {
        blocks.extend(markdown::prose(&lines.join("\n")));
    }
    blocks
}

/// JSON whose end is missing, closed where it stops.
fn closed(text: &str) -> Option<Fields> {
    let mut open = Vec::new();
    let (mut quoted, mut escaped) = (false, false);
    // The last place where an escape started, when it is not complete.
    let mut escape = None;
    for (at, c) in text.char_indices() {
        if quoted {
            match c {
                _ if escaped => {
                    escaped = false;
                    if c != 'u' {
                        escape = None;
                    }
                }
                '\\' => {
                    escaped = true;
                    escape = Some(at);
                }
                '"' => quoted = false,
                _ => {}
            }
            if escape.is_some_and(|from| at >= from + 5) {
                escape = None;
            }
            continue;
        }
        match c {
            '"' => (quoted, escape) = (true, None),
            '{' => open.push('}'),
            '[' => open.push(']'),
            '}' | ']' => drop(open.pop()),
            _ => {}
        }
    }
    let mut whole = match escape.filter(|_| quoted) {
        Some(at) => text[..at].to_owned(),
        None => text.to_owned(),
    };
    if quoted {
        whole.push('"');
    }
    whole.extend(open.iter().rev());
    serde_json::from_str(&whole).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::StyledText;

    fn seen(text: &str, cut: bool) -> Vec<(Kind, StyledText)> {
        let blocks = readable(text, cut).into_iter();
        blocks.map(|block| (block.kind, block.text)).collect()
    }
    fn code(text: &str) -> (Kind, StyledText) {
        (Kind::Code, StyledText::from_plain_text(text))
    }
    fn said(text: &str) -> (Kind, StyledText) {
        (Kind::Text, StyledText::from_plain_text(text))
    }

    #[test]
    fn a_call_reads_as_lines_and_texts() {
        assert_eq!(
            seen(
                r#"{"command":"a \\\n  b","description":"Do it","timeoutMs":5,"x":null}"#,
                false
            ),
            [code("a \\\n  b"), said("Description: Do it\nTimeout ms: 5")]
        );
        assert_eq!(
            seen(r#"{"note_text":"x","old_string":"a\nb","list":[1]}"#, false),
            [
                said("Note text: x\nOld string:"),
                code("a\nb"),
                said("List:"),
                code("[\n  1\n]")
            ]
        );
        // A path in it is a link.
        let file = format!("{:?}", seen(r#"{"file_path":"/tmp/a/b.rs"}"#, false));
        assert!(file.contains("file:/tmp/a/b.rs"), "{file}");
    }

    #[test]
    fn a_call_names_its_command() {
        let of = |text| command(text, false);
        assert_eq!(of(r#"{"command":"ls -l","x":1}"#).unwrap(), "ls -l");
        assert_eq!(of(r#"{"cmd":["ls","-l"]}"#).unwrap(), "ls -l");
        assert_eq!((of("{}"), of("ls"), of("[1]")), (None, None, None));
        assert_eq!(of(r#"{"command":"ls"#), None);
        assert_eq!(command(r#"{"command":"ls"#, true).unwrap(), "ls");
    }

    #[test]
    fn other_text_and_broken_json_stay_as_they_are() {
        for text in ["plain\n  text", "{not json}", "{}", "[1", "{\"a\":\"b"] {
            assert_eq!(seen(text, false), [code(text)], "{text}");
        }
    }

    #[test]
    fn a_call_that_was_cut_is_read_up_to_there() {
        for end in ["", "\\", "\\u00", "\\\""] {
            let text = format!("{{\"content\":\"one\\ntwo{end}");
            let blocks = seen(&text, true);
            assert_eq!(blocks[0], said("Content:"), "{text}");
            assert_eq!(blocks.len(), 2, "{text}");
        }
        let text = "{\"a\":";
        assert_eq!(seen(text, true), [code(text)]);
    }
}

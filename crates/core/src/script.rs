//! The scripts Codex runs its tools with (`exec`, since 0.174): JavaScript that calls
//! `tools.NAME({…})`. [`calls`] finds those calls with their arguments, so that the Chat View
//! shows the command and not the script around it. It reads literals, and constants that hold
//! one; it runs nothing. People decide by what they read here, so a script that could do
//! anything else than what was found gives nothing at all.

use serde_json::{Map, Value};
use std::collections::HashMap;

/// The most calls one script gives.
const MAX_CALLS: usize = 32;
/// The deepest object, list or template in an argument.
const MAX_DEPTH: usize = 16;
/// The most text that constants put into other values.
const MAX_FILLED: usize = 1 << 20;
/// The most characters that are looked at, again and again included.
const MAX_LOOKS: usize = 20_000_000;

/// A call of a tool. An argument that is no literal is `null`.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: String,
    pub args: Value,
}

/// The calls of `tools.NAME(…)` in `script`, in the order they are written. `None`: it can hold
/// others that cannot be read.
pub fn calls(script: &str) -> Option<Vec<Call>> {
    let mut r = Reader {
        s: script,
        at: 0,
        known: HashMap::new(),
        looks: (script.len().saturating_mul(64) + 65_536).min(MAX_LOOKS),
        filled: MAX_FILLED,
        nested: 0,
    };
    let named = r.named()?;
    r.at = 0;
    let mut found = Vec::new();
    let mut code = Code::default();
    while let Some(token) = r.token(&mut code)? {
        match token {
            Token::Name("const") => r.constant(&named),
            // Another way to the tools, or to code that is not here.
            Token::Name("eval" | "Function" | "globalThis" | "Reflect") => return None,
            Token::Name("tools") => {
                if !r.eat('.') {
                    return None;
                }
                let name = r.name().to_string();
                r.skip_space();
                if name.is_empty() || r.peek() != Some('(') || found.len() == MAX_CALLS {
                    return None;
                }
                // The argument may hold calls of its own: read on inside it.
                let inside = r.at + 1;
                r.at = inside;
                r.skip_space();
                let args = r.value(0);
                r.skip_space();
                let whole = matches!(r.peek(), Some(')' | ','));
                r.at = inside;
                code.operand = true;
                found.push(Call {
                    name,
                    args: args.filter(|_| whole).unwrap_or(Value::Null),
                });
            }
            _ => {}
        }
    }
    (r.looks > 0).then_some(found)
}

/// Where in the code a reader is.
struct Code {
    /// Whether a `/` starts a regular expression here, not a division.
    operand: bool,
    /// Braces that are open, in the code of the innermost `${…}`.
    braces: usize,
    /// The same of the code around each template that is open.
    templates: Vec<usize>,
}

impl Default for Code {
    fn default() -> Self {
        Code {
            operand: true,
            braces: 0,
            templates: Vec::new(),
        }
    }
}

enum Token<'a> {
    Name(&'a str),
    Mark(char),
    /// A text, a number or a regular expression.
    Literal,
}

fn name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '$'
}

struct Reader<'a> {
    s: &'a str,
    at: usize,
    known: HashMap<&'a str, Value>,
    looks: usize,
    filled: usize,
    nested: usize,
}

impl<'a> Reader<'a> {
    fn peek(&mut self) -> Option<char> {
        self.looks = self.looks.checked_sub(1)?;
        self.s[self.at..].chars().next()
    }

    /// The next piece of code. Texts are passed, and the code in a template is read like any
    /// other. The outer `None`: it cannot be read.
    fn token(&mut self, code: &mut Code) -> Option<Option<Token<'a>>> {
        self.skip_space();
        let Some(c) = self.peek() else {
            return (self.looks > 0 && code.templates.is_empty()).then_some(None);
        };
        let token = match c {
            '"' | '\'' => {
                self.string()?;
                Token::Literal
            }
            '`' => {
                self.at += 1;
                self.template(code)?
            }
            '}' if code.braces == 0 && !code.templates.is_empty() => {
                self.at += 1;
                code.braces = code.templates.pop()?;
                self.template(code)?
            }
            '/' if code.operand => {
                let from = self.at;
                self.regex();
                // Perhaps it was a division, and these are calls.
                if self.s[from..self.at].contains("tools") {
                    return None;
                }
                Token::Literal
            }
            // A name can be written with escapes.
            '\\' => return None,
            c if name_start(c) => Token::Name(self.name()),
            c => {
                match c {
                    '{' => code.braces += 1,
                    '}' => code.braces = code.braces.saturating_sub(1),
                    _ => {}
                }
                self.at += c.len_utf8();
                Token::Mark(c)
            }
        };
        code.operand = match token {
            Token::Name(word) => {
                matches!(word, "return" | "await" | "typeof" | "case" | "of" | "in")
            }
            Token::Mark(c) => !matches!(c, ')' | ']' | '}' | '0'..='9'),
            Token::Literal => false,
        };
        Some(Some(token))
    }

    /// The text of a template up to its end, or to the code in it.
    fn template(&mut self, code: &mut Code) -> Option<Token<'a>> {
        loop {
            let c = self.peek()?;
            self.at += c.len_utf8();
            match c {
                '`' => return Some(Token::Literal),
                '\\' => self.at += self.peek()?.len_utf8(),
                '$' if self.eat('{') => {
                    code.templates.push(code.braces);
                    code.braces = 0;
                    return Some(Token::Mark('{'));
                }
                _ => {}
            }
        }
    }

    /// How often each name gets a value: declared, assigned, or as a parameter. A constant is
    /// certain only when nothing else has its name.
    fn named(&mut self) -> Option<HashMap<&'a str, usize>> {
        let mut named: HashMap<&'a str, usize> = HashMap::new();
        let mut code = Code::default();
        // The names in each open bracket, and whether it is a pattern after `const`.
        let mut open: Vec<(Vec<&'a str>, bool)> = Vec::new();
        let mut declares = false;
        while let Some(token) = self.token(&mut code)? {
            let declared = std::mem::take(&mut declares);
            match token {
                Token::Name("const" | "let" | "var" | "function" | "class") => declares = true,
                Token::Name(name) => {
                    self.skip_space();
                    let rest = &self.s[self.at..];
                    let gets = rest.starts_with('=') && !rest.starts_with("==");
                    if declared || gets {
                        *named.entry(name).or_default() += 1;
                    }
                    if let Some((names, _)) = open.last_mut() {
                        names.push(name);
                    }
                }
                Token::Mark('(' | '[' | '{') => open.push((Vec::new(), declared)),
                Token::Mark(c @ (')' | ']' | '}')) => {
                    let Some((names, pattern)) = open.pop() else {
                        continue;
                    };
                    self.skip_space();
                    let rest = &self.s[self.at..];
                    // `(a, b) =>`, `function (a, b) {`
                    let takes = c == ')' && (rest.starts_with("=>") || rest.starts_with('{'));
                    if pattern || takes {
                        for name in names {
                            *named.entry(name).or_default() += 1;
                        }
                    } else if let Some((around, _)) = open.last_mut() {
                        // Patterns in patterns. Moved, so that the work stays in proportion.
                        match around.is_empty() {
                            true => *around = names,
                            false => around.extend(names),
                        }
                    }
                }
                _ => {}
            }
        }
        Some(named)
    }

    /// The value of a constant, for another value.
    fn known(&mut self, name: &str) -> Option<Value> {
        let v = self.known.get(name)?;
        let size = match v {
            Value::String(s) => s.len(),
            Value::Array(_) | Value::Object(_) => v.to_string().len(),
            _ => 1,
        };
        self.filled = self.filled.checked_sub(size)?;
        Some(v.clone())
    }

    fn eat(&mut self, c: char) -> bool {
        let is = self.peek() == Some(c);
        if is {
            self.at += c.len_utf8();
        }
        is
    }

    /// Skip one stretch of space, or one comment.
    fn space(&mut self) -> bool {
        let rest = &self.s[self.at..];
        let n = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            rest.find("*/").map_or(rest.len(), |n| n + 2)
        } else {
            rest.len() - rest.trim_start().len()
        };
        self.at += n;
        n > 0
    }

    fn skip_space(&mut self) {
        while self.space() {}
    }

    fn name(&mut self) -> &'a str {
        let rest = &self.s[self.at..];
        let end = rest
            .find(|c: char| !(name_start(c) || c.is_ascii_digit()))
            .unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }

    /// Past a regular expression, or past the `/` alone when its line has no end of one.
    fn regex(&mut self) {
        let (mut escaped, mut set) = (false, false);
        let rest = &self.s[self.at + 1..];
        for (i, c) in rest.char_indices() {
            self.looks = self.looks.saturating_sub(1);
            match c {
                _ if self.looks == 0 => break,
                '\n' => break,
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '[' => set = true,
                ']' => set = false,
                '/' if !set => {
                    self.at += i + 2;
                    return;
                }
                _ => {}
            }
        }
        self.at += 1;
    }

    /// After `const`: `NAME = literal`.
    fn constant(&mut self, named: &HashMap<&str, usize>) {
        self.skip_space();
        let name = self.name();
        self.skip_space();
        if name.is_empty() || !self.eat('=') {
            return;
        }
        let from = self.at;
        self.skip_space();
        if named.get(name) == Some(&1) {
            if let Some(v) = self.value(0) {
                self.known.insert(name, v);
            }
        }
        // It may be a call: that is read again as one.
        self.at = from;
    }

    /// A literal, a constant, or several of them joined with `+`. `None`: anything else.
    fn value(&mut self, depth: usize) -> Option<Value> {
        let mut v = self.term(depth)?;
        loop {
            self.skip_space();
            if !self.eat('+') {
                break;
            }
            self.skip_space();
            let (Value::String(a), Value::String(b)) = (&mut v, self.term(depth)?) else {
                return None;
            };
            a.push_str(&b);
        }
        // `"a".repeat(3)`, `cond ? …`: not the literal alone.
        match self.peek() {
            None | Some(',' | ')' | ']' | '}' | ';') => Some(v),
            // The next statement, without a semicolon before it.
            Some(c) if name_start(c) && self.s[..self.at].ends_with(['\n', '\r', ' ', '\t']) => {
                let from = self.s[..self.at].trim_end_matches([' ', '\t']);
                from.ends_with(['\n', '\r']).then_some(v)
            }
            Some(_) => None,
        }
    }

    fn term(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            '"' | '\'' | '`' => self.string().map(Value::String),
            '{' => self.object(depth),
            '[' => self.list(depth),
            c if c == '-' || c.is_ascii_digit() => {
                let rest = &self.s[self.at..];
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')))
                    .unwrap_or(rest.len());
                self.at += end;
                serde_json::from_str(&rest[..end].replace('_', "")).ok()
            }
            c if name_start(c) => match self.name() {
                "true" => Some(Value::Bool(true)),
                "false" => Some(Value::Bool(false)),
                "null" | "undefined" => Some(Value::Null),
                "String" if self.s[self.at..].starts_with(".raw`") => {
                    self.at += 4;
                    self.quoted(true).map(Value::String)
                }
                name => self.known(name),
            },
            _ => None,
        }
    }

    fn object(&mut self, depth: usize) -> Option<Value> {
        self.eat('{');
        let mut out = Map::new();
        loop {
            self.skip_space();
            if self.eat('}') {
                return Some(Value::Object(out));
            }
            let key = match self.peek()? {
                '"' | '\'' => self.string()?,
                c if name_start(c) => self.name().to_string(),
                _ => return None,
            };
            self.skip_space();
            let v = if self.eat(':') {
                self.skip_space();
                self.part(depth)?
            } else {
                // `{cmd}`
                self.known(&key).unwrap_or(Value::Null)
            };
            out.insert(key, v);
            self.skip_space();
            if !self.eat(',') && self.peek() != Some('}') {
                return None;
            }
        }
    }

    fn list(&mut self, depth: usize) -> Option<Value> {
        self.eat('[');
        let mut out = Vec::new();
        loop {
            self.skip_space();
            if self.eat(']') {
                return Some(Value::Array(out));
            }
            out.push(self.part(depth)?);
            self.skip_space();
            if !self.eat(',') && self.peek() != Some(']') {
                return None;
            }
        }
    }

    /// A value in an object or list; one that is no literal is skipped, and is `null`.
    fn part(&mut self, depth: usize) -> Option<Value> {
        let from = self.at;
        if let Some(v) = self.value(depth + 1) {
            if matches!(self.peek(), Some(',' | '}' | ']')) {
                return Some(v);
            }
        }
        self.at = from;
        let mut open = 0;
        loop {
            match self.peek()? {
                '"' | '\'' | '`' => {
                    self.string()?;
                    continue;
                }
                '(' | '[' | '{' => open += 1,
                ',' | ']' | '}' if open == 0 => return Some(Value::Null),
                ')' | ']' | '}' => open -= 1,
                _ => {}
            }
            self.at += self.peek()?.len_utf8();
        }
    }

    fn string(&mut self) -> Option<String> {
        self.quoted(false)
    }

    /// A string from its opening quote on. A `${NAME}` of a constant is filled in; any other
    /// stays as it is written.
    fn quoted(&mut self, raw: bool) -> Option<String> {
        // Templates in templates.
        if self.nested > MAX_DEPTH {
            return None;
        }
        self.nested += 1;
        let text = self.quoted_text(raw);
        self.nested -= 1;
        text
    }

    fn quoted_text(&mut self, raw: bool) -> Option<String> {
        let quote = self.peek()?;
        self.at += 1;
        let mut out = String::new();
        loop {
            let c = self.peek()?;
            self.at += c.len_utf8();
            match c {
                c if c == quote => return Some(out),
                '\n' if quote != '`' => return None,
                '$' if quote == '`' && self.peek() == Some('{') => self.filled(&mut out)?,
                '\\' if raw => {
                    out.push('\\');
                    let next = self.peek()?;
                    self.at += next.len_utf8();
                    out.push(next);
                }
                '\\' => self.escape(&mut out)?,
                c => out.push(c),
            }
        }
    }

    /// `{…}` after the `$` of a template.
    fn filled(&mut self, out: &mut String) -> Option<()> {
        let from = self.at;
        self.at += 1;
        let mut open = 1;
        while open > 0 {
            match self.peek()? {
                '"' | '\'' | '`' => {
                    self.string()?;
                    continue;
                }
                '{' => open += 1,
                '}' => open -= 1,
                _ => {}
            }
            self.at += self.peek()?.len_utf8();
        }
        let written = &self.s[from..self.at];
        match self.known(written[1..written.len() - 1].trim()) {
            Some(Value::String(s)) => out.push_str(&s),
            Some(v @ (Value::Number(_) | Value::Bool(_))) => out.push_str(&v.to_string()),
            _ => {
                out.push('$');
                out.push_str(written);
            }
        }
        Some(())
    }

    fn escape(&mut self, out: &mut String) -> Option<()> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        match c {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'v' => out.push('\u{b}'),
            '0' => out.push('\0'),
            '\n' => {}
            'x' => out.push(char::from_u32(self.hex(2)?)?),
            'u' if self.eat('{') => {
                let end = self.s[self.at..].find('}')?;
                let code = u32::from_str_radix(self.s.get(self.at..self.at + end)?, 16).ok()?;
                self.at += end + 1;
                out.push(char::from_u32(code)?);
            }
            'u' => {
                let high = self.hex(4)?;
                let code = if (0xd800..0xdc00).contains(&high) {
                    if !(self.eat('\\') && self.eat('u')) {
                        return None;
                    }
                    let low = self.hex(4)?.checked_sub(0xdc00).filter(|l| *l < 0x400)?;
                    0x10000 + ((high - 0xd800) << 10) + low
                } else {
                    high
                };
                out.push(char::from_u32(code)?);
            }
            c => out.push(c),
        }
        Some(())
    }

    fn hex(&mut self, n: usize) -> Option<u32> {
        let v = u32::from_str_radix(self.s.get(self.at..self.at + n)?, 16).ok()?;
        self.at += n;
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(script: &str) -> Value {
        let mut found = calls(script).unwrap_or_default();
        assert_eq!(found.len(), 1, "{script}: {found:?}");
        found.remove(0).args
    }

    #[test]
    fn the_forms_codex_writes() {
        // As recorded from Codex 0.174 and 0.175.
        let r = "const r = await tools.exec_command({cmd:\"pwd && rg --files -g '*read*' | head -80\",yield_time_ms:10000,max_output_tokens:2000}); text(r.output);\n";
        assert_eq!(
            one(r),
            json!({"cmd": "pwd && rg --files -g '*read*' | head -80", "yield_time_ms": 10000, "max_output_tokens": 2000})
        );
        assert_eq!(
            one("text(await tools.exec_command({cmd:\"sleep 14 && echo finished\",yield_time_ms:1,tty:true}))"),
            json!({"cmd": "sleep 14 && echo finished", "yield_time_ms": 1, "tty": true})
        );
        let two = calls(
            "const r = await tools.exec_command({cmd:\"./busy.sh 25\"}); text(r.output); if (r.session_id) text((await tools.write_stdin({session_id:r.session_id,yield_time_ms:30000})).output);",
        )
        .unwrap();
        assert_eq!(two.len(), 2);
        assert_eq!(
            two[1].args,
            json!({"session_id": null, "yield_time_ms": 30000})
        );
        let both = calls("const [a,b] = await Promise.all([tools.exec_command({cmd:\"rg -n zzz src\"}),tools.exec_command({cmd:`sed -n '1,20p' src/a.txt`})]); text(a.output+b.output);").unwrap();
        let cmds: Vec<_> = both
            .iter()
            .map(|c| c.args["cmd"].as_str().unwrap())
            .collect();
        assert_eq!(cmds, ["rg -n zzz src", "sed -n '1,20p' src/a.txt"]);
        // A patch in a constant.
        assert_eq!(
            one("const p = \"*** Begin Patch\\n+a\\n*** End Patch\";\ntext(await tools.apply_patch(p));"),
            json!("*** Begin Patch\n+a\n*** End Patch")
        );
        assert!(calls("const xs = ALL_TOOLS.filter(x => /send.*\"mail/i.test(x.name+\" \"+x.description));\ntext(xs);") == Some(vec![]));
    }

    #[test]
    fn strings_constants_and_what_is_no_literal() {
        assert_eq!(
            one("const f = 'a.rs'\nconst n = 3\nawait tools.exec_command({cmd: `head -${n} ${f} ${r.x} \\`y\\``, workdir: dir(\"a,b\"), \"tty\": !1})"),
            json!({"cmd": "head -3 a.rs ${r.x} `y`", "workdir": null, "tty": null})
        );
        assert_eq!(
            one("const cmd='ls';tools.exec_command({cmd})"),
            json!({"cmd": "ls"})
        );
        assert_eq!(
            one("tools.exec_command({cmd:'a'+\" b\" + ' c', // why, not\n/* x */ y:[1,-2.5,'z',],})"),
            json!({"cmd": "a b c", "y": [1, -2.5, "z"]})
        );
        assert_eq!(
            one(r#"tools.x({a:"\u00e9\u{1f600}\ud83d\ude00\x41\q\
b", b: String.raw`\d+ \``})"#),
            json!({"a": "é😀😀Aqb", "b": "\\d+ \\`"})
        );
        // The word in a text, a comment or another name is no call.
        assert_eq!(
            calls("text('tools.exec_command({cmd:1})'); // tools.x({})\nmytools.x({}); const a = b / c;"),
            Some(vec![])
        );
        // A quote inside a regular expression does not start a text.
        assert_eq!(
            one("s.replace(/[\"/]/g, ''); tools.x({a:1})"),
            json!({"a": 1})
        );
        assert_eq!(one("tools.x(await y)"), Value::Null);
    }

    #[test]
    fn broken_scripts_end_quietly() {
        let whole =
            "const a = `x${'}'}`; tools.exec_command({cmd:\"é\\u00e9\",b:[{c:'d'}]}); tools.y('z')";
        for (at, _) in whole.char_indices() {
            calls(&whole[..at]);
            calls(&whole[at..]);
        }
        calls(&"tools.x([".repeat(5000));
        assert_eq!(
            calls(&"tools.x({});".repeat(MAX_CALLS)).unwrap().len(),
            MAX_CALLS
        );
        assert_eq!(calls(&"tools.x({});".repeat(MAX_CALLS + 1)), None);
    }

    #[test]
    fn a_name_that_can_hold_something_else_is_not_read() {
        for script in [
            "let c='ls'; c='rm x'; tools.x({c})",
            "const c='a'; ['b'].map(c => tools.x({c}))",
            "const c='a'; ['b'].map((n, c) => { tools.x({c}) })",
            "const c='a'; l.map(({c}) => tools.x({c}))",
            "const c='a'; function f(c) { tools.x({c}) }",
            "const c='a'; { const {c} = r; tools.x({c}) }",
            "const c='a'; for (const c of l) tools.x({c})",
            "const c='a'\n.concat('b'); tools.x({c})",
            "const c='a'\n  [0]; tools.x({c})",
        ] {
            assert_eq!(one(script), json!({"c": null}), "{script}");
        }
        assert_eq!(
            one("const c='a'; ['b'].map(c => tools.x(`rm ${c}`))"),
            json!("rm ${c}")
        );
        assert_eq!(one("tools.x('a'\n.concat('b'))"), Value::Null);
        assert_eq!(one("const c='a'\n  tools.x({c})"), json!({"c": "a"}));
    }

    #[test]
    fn a_script_with_another_way_to_a_tool_gives_nothing() {
        for more in [
            "tools['x']({})",
            "tools?.x({})",
            "const t = tools; t.x({})",
            "const {x} = tools; x({})",
            "l.map(tools.x)",
            "eval(s)",
            "t\\u006fols.x({})",
            "n++ / tools.x({}) / 2",
            "text('open",
        ] {
            assert_eq!(calls(&format!("tools.y({{a:1}}); {more}")), None, "{more}");
        }
        let names = |s: &str| -> Vec<_> { calls(s).unwrap().into_iter().map(|c| c.name).collect() };
        assert_eq!(
            names("tools.a({}); text(`x ${(await tools.b({c:`${tools.d({})}`})).o} } ${{a:{}}} y`); tools.e({})"),
            ["a", "b", "d", "e"]
        );
    }

    #[test]
    fn hostile_scripts_take_little() {
        let from = std::time::Instant::now();
        for script in [
            "`${".repeat(200_000),
            "tools.x(`${".repeat(100_000),
            "const a=[\n".repeat(100_000),
            "/[".repeat(200_000),
            "(".repeat(400_000),
            "((a)".repeat(100_000),
            "(a".repeat(100_000) + &")".repeat(100_000),
            "tools.x({a:".repeat(50_000),
        ] {
            calls(&script);
        }
        let mut twice = String::from("const a0='xxxxxxxx';const l0=[a0];");
        for n in 1..60 {
            let m = n - 1;
            twice += &format!(
                "const a{n}=a{m}+a{m};const b{n}=`${{a{m}}}${{a{m}}}`;const l{n}=[l{m},l{m}];"
            );
        }
        calls(&(twice + "tools.x({a:a59,l:l59})"));
        assert!(from.elapsed().as_secs() < 20, "{:?}", from.elapsed());
    }
}

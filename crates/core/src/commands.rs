//! The skills and own commands a person can call in an agent's input, for the completion in the
//! Conversation. The rules are what Claude Code 2.1.358 and Codex 0.175 were seen to offer.
use crate::agent_status::HookAgent;
use crate::ctx::HostCtx;
use crate::paths::find_git_root;
use ottiri_protocol::msg::AgentCommand;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// More than anybody reads through, and small on the wire.
const MOST: usize = 500;
/// Characters of a name.
const NAME: usize = 100;
/// Files and folders looked at, and the time for it: a project can link to anything.
const LOOKS: usize = 5000;
const TIME: Duration = Duration::from_secs(3);
/// Characters of a description.
const ABOUT: usize = 160;
/// The header of a skill is at its start.
const HEAD: u64 = 16 * 1024;
/// Folders below a folder of skills or commands.
const DEPTH: usize = 5;

/// What `agent` offers in `cwd`: the nearest first, each name once.
pub fn commands(ctx: &HostCtx, agent: HookAgent, cwd: &str) -> Vec<AgentCommand> {
    let home = ctx.home.as_deref();
    let mut found = Found::default();
    match agent {
        HookAgent::Claude => {
            // Claude Code prefers the person's own skill to the project's of the same name.
            for dir in home.into_iter().map(Path::to_path_buf).chain(above(cwd)) {
                found.skills(&dir.join(".claude/skills"), "/", 1);
                found.files(&dir.join(".claude/commands"), "/", "", DEPTH);
            }
            for plugin in crate::skills::installed_plugins(ctx, cwd) {
                if plugin.enabled {
                    let (dir, name) = (Path::new(&plugin.path), format!("/{}:", plugin.name));
                    found.skills(&dir.join("skills"), &name, 1);
                    found.files(&dir.join("commands"), &name, "", DEPTH);
                }
            }
        }
        HookAgent::Codex => {
            for dir in above(cwd).into_iter().chain(home.map(Path::to_path_buf)) {
                found.skills(&dir.join(".agents/skills"), "$", DEPTH);
                found.skills(&dir.join(".codex/skills"), "$", DEPTH);
            }
        }
        HookAgent::Pi => {}
    }
    found.list.sort_by_key(|it| it.name.to_lowercase());
    found.list
}

/// `cwd` and the folders above it, up to the top of its repository.
fn above(cwd: &str) -> Vec<PathBuf> {
    let cwd = Path::new(cwd);
    if !cwd.is_absolute() {
        return Vec::new();
    }
    let root = find_git_root(cwd);
    let mut dirs = Vec::new();
    for dir in cwd.ancestors() {
        dirs.push(dir.to_path_buf());
        if root.as_deref().is_none_or(|root| root == dir) {
            break;
        }
    }
    dirs
}

struct Found {
    list: Vec<AgentCommand>,
    names: HashSet<String>,
    /// The folders that were read, by what their commands start with: links can go in circles.
    seen: HashSet<(String, PathBuf)>,
    looks: usize,
    until: Instant,
}

impl Default for Found {
    fn default() -> Self {
        Found {
            list: Vec::new(),
            names: HashSet::new(),
            seen: HashSet::new(),
            looks: LOOKS,
            until: Instant::now() + TIME,
        }
    }
}

impl Found {
    fn add(&mut self, text: String, about: String) {
        let plain = |c: char| !c.is_whitespace() && !c.is_control();
        let short = text.chars().count() <= NAME;
        if self.list.len() < MOST
            && short
            && text.chars().all(plain)
            && self.names.insert(text.clone())
        {
            let name = text.trim_start_matches(['/', '$']).to_string();
            self.list.push(AgentCommand {
                name,
                text,
                about,
                in_terminal: false,
            });
        }
    }

    /// What is in `dir`, unless it was read before.
    fn entries(&mut self, dir: &Path, start: &str) -> Vec<PathBuf> {
        let Ok(real) = ottiri_platform::files::canonical(dir) else {
            return Vec::new();
        };
        if self.over() || !self.seen.insert((start.into(), real)) {
            return Vec::new();
        }
        let list = fs::read_dir(dir).into_iter().flatten().flatten();
        let mut list: Vec<_> = list.map(|it| it.path()).take(self.looks).collect();
        self.looks -= list.len();
        list.sort();
        list
    }

    fn over(&self) -> bool {
        self.list.len() >= MOST || Instant::now() > self.until
    }

    /// The folders in `dir` that hold a `SKILL.md`, also behind links. A folder can group others.
    fn skills(&mut self, dir: &Path, start: &str, depth: usize) {
        for path in self.entries(dir, start) {
            if self.over() {
                return;
            }
            if let Some(head) = head(&path.join("SKILL.md")) {
                let folder = path.file_name().unwrap_or_default().to_string_lossy();
                let name = field(&head, "name").unwrap_or_else(|| folder.into_owned());
                self.add(format!("{start}{name}"), about(&head));
            } else if depth > 1 && path.is_dir() {
                self.skills(&path, start, depth - 1);
            }
        }
    }

    /// Commands are files; a folder is a part of their name.
    fn files(&mut self, dir: &Path, start: &str, within: &str, depth: usize) {
        for path in self.entries(dir, start) {
            if self.over() {
                return;
            }
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            if path.extension().is_some_and(|it| it == "md") {
                if let Some(head) = head(&path) {
                    self.add(format!("{start}{within}{stem}"), about(&head));
                }
            } else if depth > 1 && path.is_dir() {
                self.files(&path, start, &format!("{within}{stem}:"), depth - 1);
            }
        }
    }
}

/// The start of a regular file.
fn head(path: &Path) -> Option<String> {
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut start = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(HEAD).read_to_end(&mut start).ok()?;
    Some(String::from_utf8_lossy(&start).replace("\r\n", "\n"))
}

/// One value of the header between `---` lines, also one that is written over several lines.
fn field(head: &str, key: &str) -> Option<String> {
    let rest = head.trim_start_matches('\u{feff}').strip_prefix("---\n")?;
    let header = &rest[..rest.find("\n---")?];
    let mut lines = header.lines();
    let first = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))?;
    let first = first.trim();
    let more = lines.take_while(|line| line.is_empty() || line.starts_with([' ', '\t']));
    let mut words: Vec<&str> = match first.trim_end_matches(['-', '+']) {
        "|" | ">" => Vec::new(),
        _ => vec![first],
    };
    words.extend(more.map(str::trim));
    let value = words.join(" ");
    let value = value.trim();
    let bare = ['"', '\'']
        .iter()
        .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote));
    Some(bare.unwrap_or(value).to_string()).filter(|value| !value.is_empty())
}

fn about(head: &str) -> String {
    let text = field(head, "description").unwrap_or_default();
    let mut words = String::new();
    for word in text.split_whitespace() {
        if !words.is_empty() {
            words.push(' ');
        }
        words.extend(word.chars().filter(|c| !c.is_control()));
    }
    match words.char_indices().nth(ABOUT) {
        Some((end, _)) => format!("{}…", words[..end].trim_end()),
        None => words,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn skill(dir: PathBuf, name: &str) {
        let text = format!("---\nname: {name}\ndescription: about {name}\n---\nDo it.\n");
        write(dir.join("SKILL.md"), &text);
    }

    fn texts(ctx: &HostCtx, agent: HookAgent, cwd: &Path) -> Vec<String> {
        let list = commands(ctx, agent, cwd.to_str().unwrap());
        list.into_iter().map(|it| it.text).collect()
    }

    #[test]
    fn each_agent_offers_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, repo) = (tmp.path().join("home"), tmp.path().join("repo"));
        let cwd = repo.join("part");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        skill(home.join(".claude/skills/folder"), "named");
        skill(home.join(".claude/skills/group/within"), "grouped");
        skill(repo.join(".claude/skills/root"), "root");
        skill(cwd.join(".claude/skills/here"), "here");
        skill(tmp.path().join(".claude/skills/outside"), "outside");
        write(repo.join(".claude/commands/git/commit.md"), "Commit.\n");
        write(home.join(".claude/commands/named.md"), "Twice.\n");
        skill(home.join(".codex/skills/group/within"), "grouped");
        skill(cwd.join(".agents/skills/here"), "here");
        #[cfg(unix)]
        {
            skill(tmp.path().join("elsewhere"), "linked");
            let link = home.join(".claude/skills/link");
            std::os::unix::fs::symlink(tmp.path().join("elsewhere"), link).unwrap();
        }
        let plugin = tmp.path().join("plugin");
        skill(plugin.join("skills/tidy"), "tidy");
        let installed = |scope: &str| serde_json::json!([{ "scope": scope, "installPath": plugin.to_str().unwrap() }]);
        let plugins = serde_json::json!({ "plugins": {
            "tools@market": installed("user"), "off@market": installed("user") } });
        let known = home.join(".claude/plugins/installed_plugins.json");
        write(known, &plugins.to_string());
        let enabled = r#"{"enabledPlugins":{"tools@market":true,"off@market":false}}"#;
        write(home.join(".claude/settings.json"), enabled);

        let ctx = HostCtx::with_home(home, tmp.path());
        let mut want = vec!["/git:commit", "/here", "/named", "/root", "/tools:tidy"];
        if cfg!(unix) {
            want.insert(2, "/linked");
        }
        assert_eq!(texts(&ctx, HookAgent::Claude, &cwd), want);
        assert_eq!(texts(&ctx, HookAgent::Codex, &cwd), ["$grouped", "$here"]);
        assert!(texts(&ctx, HookAgent::Pi, &cwd).is_empty());
    }

    #[test]
    fn a_header_is_read() {
        let folded = "---\nname: \"a\"\ndescription: >-\n  one\n  two\nmodel: x\n---\nthree";
        assert_eq!(field(folded, "name").as_deref(), Some("a"));
        assert_eq!(about(folded), "one two");
        assert_eq!(about("---\ndescription: it's\n---\n"), "it's");
        assert_eq!(about("no header\ndescription: x\n---\n"), "");
        let long = format!("---\ndescription: {}\n---\n", "é".repeat(400));
        assert_eq!(about(&long).chars().count(), ABOUT + 1);
        // A name with a space cannot be typed as one word.
        let mut found = Found::default();
        found.add("/two words".into(), String::new());
        assert!(found.list.is_empty());
    }

    /// A project can link to anything. Neither a circle nor a device keeps the Host busy.
    #[cfg(unix)]
    #[test]
    fn links_of_a_project_end() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let (home, project) = (dir.path().join("home"), dir.path().join("project"));
        let within = project.join(".claude/commands");
        fs::create_dir_all(&within).unwrap();
        fs::create_dir_all(&home).unwrap();
        for n in 0..12 {
            symlink(&within, within.join(format!("again-{n}"))).unwrap();
        }
        symlink("/dev/zero", project.join(".claude/settings.json")).unwrap();
        symlink("/dev/zero", within.join("endless.md")).unwrap();
        fs::write(within.join("tidy.md"), "Tidy.").unwrap();
        let ctx = HostCtx::with_home(home, dir.path());
        let begun = Instant::now();
        let list = commands(&ctx, HookAgent::Claude, project.to_str().unwrap());
        assert_eq!(
            list.iter().map(|it| it.name.as_str()).collect::<Vec<_>>(),
            ["tidy"]
        );
        assert!(begun.elapsed() < TIME);
    }
}

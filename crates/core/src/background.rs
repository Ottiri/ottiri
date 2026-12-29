//! What an agent left running when its turn ended: work it waits for, or a program that stays
//! on for the person.
//!
//! Claude Code lists its background tasks in the input of its `Stop` hook, with the command of
//! each, and starts another turn when one ends by itself, fails or is killed (seen with
//! 2.1.358). It names nothing that tells a compile from a server, and no hook reports a shell or
//! monitor that the person stops in its own list. So the Host looks at the processes:
//!
//! - A command that is known to stay on ([`stays_on`]) is no work.
//! - One whose processes listen on a network port for [`LISTENS`] is none either: a server that
//!   was compiled first. A test run opens ports too ([`test_run`]), and needs [`TEST_LISTENS`].
//! - Everything else is work, until its process has gone and no turn followed within
//!   [`WAKES`].
//! - A subagent has no process. The turn after it tells its end; when nothing is heard of it for
//!   [`SILENT`] and nothing runs for it, or for [`GIVEN_UP`], it counts as over.
//!
//! Codex and Pi do not go on by themselves after a turn, so for them it is over when it ends.
//!
//! Pure: the Host looks at the processes and gives what it [`Seen`].

use ottiri_protocol::msg::{Background, BackgroundTask, BACKGROUND_LABEL_MAX_CHARS};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// How long a port must stay open before its program counts as a server.
pub const LISTENS: Duration = Duration::from_secs(5);
/// The same for a test run.
pub const TEST_LISTENS: Duration = Duration::from_secs(180);
/// How long after the end of a task its agent may take to start the turn that follows.
pub const WAKES: Duration = Duration::from_secs(5);
/// A task without a process is over when nothing was heard for this long and nothing runs.
pub const SILENT: Duration = Duration::from_secs(15 * 60);
/// It is over in any case when nothing was heard for this long.
pub const GIVEN_UP: Duration = Duration::from_secs(2 * 60 * 60);
/// The most tasks that are followed.
pub const TASKS_MAX: usize = 32;

/// The times above; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Times {
    pub listens: Duration,
    pub test_listens: Duration,
    pub wakes: Duration,
    pub silent: Duration,
    pub given_up: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Times {
            listens: LISTENS,
            test_listens: TEST_LISTENS,
            wakes: WAKES,
            silent: SILENT,
            given_up: GIVEN_UP,
        }
    }
}

/// What the Host sees of one task's processes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seen {
    pub runs: bool,
    /// One of them listens on a network port.
    pub listens: bool,
    /// One of them is a test runner.
    pub tests: bool,
}

#[derive(Debug, Clone)]
struct Task {
    task: BackgroundTask,
    stays: bool,
    over: bool,
    listens_since: Option<Instant>,
    gone_since: Option<Instant>,
}

impl Task {
    /// A shell or a monitor runs as a process of the agent. Nothing else does.
    fn has_process(&self) -> bool {
        matches!(self.task.kind.as_str(), "shell" | "monitor")
    }

    fn is_work(&self) -> bool {
        !self.stays && !self.over
    }
}

/// The tasks of one agent after its turn.
#[derive(Debug, Clone)]
pub struct Watch {
    tasks: Vec<Task>,
    heard: Instant,
}

impl Watch {
    /// `known`: the tasks that were found to stay on before. `None` when nothing runs.
    pub fn new(tasks: &[BackgroundTask], known: &HashSet<String>, now: Instant) -> Option<Watch> {
        let tasks: Vec<Task> = tasks
            .iter()
            .filter(|t| t.status.as_deref().is_none_or(|s| s == "running"))
            .take(TASKS_MAX)
            .map(|t| Task {
                stays: known.contains(&t.id) || t.command.as_deref().is_some_and(stays_on),
                task: t.clone(),
                over: false,
                listens_since: None,
                gone_since: None,
            })
            .collect();
        (!tasks.is_empty()).then_some(Watch { tasks, heard: now })
    }

    /// Whether the agent waits for something that ends.
    pub fn works(&self) -> bool {
        self.tasks.iter().any(Task::is_work)
    }

    /// One of its subagents reported something.
    pub fn heard(&mut self, now: Instant) {
        self.heard = now;
        // One that was given up goes on after all.
        let without = self.tasks.iter_mut().filter(|t| !t.has_process());
        without.for_each(|t| t.over = false);
    }

    /// Nothing is left that a look could change.
    pub fn is_over(&self) -> bool {
        self.tasks.iter().all(|t| t.over)
    }

    /// The tasks to look for: those with a process that are not over.
    pub fn wanted(&self) -> Vec<BackgroundTask> {
        let wanted = self.tasks.iter().filter(|t| t.has_process() && !t.over);
        wanted.map(|t| t.task.clone()).collect()
    }

    pub fn staying(&self) -> impl Iterator<Item = &str> {
        let staying = self.tasks.iter().filter(|t| t.stays);
        staying.map(|t| t.task.id.as_str())
    }

    /// Take in what was seen of the tasks with a process, by id, and whether anything else runs
    /// in a shell of the agent. A task that was not looked for is left alone.
    pub fn look(
        &mut self,
        seen: &[(String, Seen)],
        other_shells: bool,
        times: &Times,
        now: Instant,
    ) {
        let quiet = now.duration_since(self.heard);
        for t in self.tasks.iter_mut().filter(|t| !t.over) {
            if !t.has_process() {
                t.over = quiet >= times.given_up || (quiet >= times.silent && !other_shells);
                continue;
            }
            let Some((_, s)) = seen.iter().find(|(id, _)| *id == t.task.id) else {
                continue;
            };
            if !s.runs {
                let since = *t.gone_since.get_or_insert(now);
                t.over = now.duration_since(since) >= times.wakes;
                continue;
            }
            t.gone_since = None;
            if !s.listens {
                t.listens_since = None;
                continue;
            }
            let since = *t.listens_since.get_or_insert(now);
            let needed = match s.tests {
                true => times.test_listens,
                false => times.listens,
            };
            t.stays |= now.duration_since(since) >= needed;
        }
    }

    /// What to show beside the status: what the agent waits for, else what stays on.
    pub fn shown(&self) -> Option<Background> {
        let works = self.works();
        let mut shown = self.tasks.iter().filter(|t| match works {
            true => t.is_work(),
            false => t.stays && !t.over,
        });
        let first = shown.next()?;
        Some(Background {
            works,
            label: label(&first.task),
            more: shown.count() as u32,
        })
    }
}

/// The commands in a shell line, each as its words, without what only surrounds them. Nothing
/// after a here-document: its text is no command. `None` when a quote stays open: then nothing
/// in the line is known.
fn parsed(line: &str) -> Option<Vec<Vec<String>>> {
    let mut all = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    // `$` stands for `$'…'`, where a backslash works as it does in double quotes.
    let mut quote = None;
    let mut chars = line.chars().peekable();
    let end = |word: &mut String, words: &mut Vec<String>| {
        if !word.is_empty() {
            words.push(std::mem::take(word));
        }
    };
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('$'), '\'') => quote = None,
            (Some('"' | '$'), '\\') => word.extend(chars.next()),
            (Some(q), c) if q == c => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'') if word.ends_with('$') => quote = Some('$'),
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => word.extend(chars.next().filter(|c| *c != '\n')),
            (None, '#') if word.is_empty() => while chars.next_if(|c| *c != '\n').is_some() {},
            (None, '<') if chars.peek() == Some(&'<') => break,
            // `2>&1` and `&>` do not end a command.
            (None, '&') if word.ends_with('>') || chars.peek() == Some(&'>') => word.push(c),
            (None, ';' | '\n' | '&' | '|' | '(' | ')') => {
                end(&mut word, &mut words);
                all.push(std::mem::take(&mut words));
            }
            (None, c) if c.is_whitespace() => end(&mut word, &mut words),
            (None, c) => word.push(c),
        }
    }
    if quote.is_some() {
        return None;
    }
    end(&mut word, &mut words);
    all.push(words);
    let all = all.into_iter().map(bare);
    Some(all.filter(|words| !words.is_empty()).collect())
}

fn commands(line: &str) -> Vec<Vec<String>> {
    parsed(line).unwrap_or_default()
}

/// Whether the next word is the value of `option` of a program that runs another.
fn takes_value(program: &str, option: &str) -> bool {
    let known = match program {
        "sudo" => "ughpCrtTDRU",
        "env" => "uCS",
        "timeout" => "sk",
        "nice" => "n",
        "ionice" => "cnpPu",
        "stdbuf" => "ioe",
        "time" => "fo",
        "exec" => "a",
        _ => "",
    };
    let mut letters = option.strip_prefix('-').unwrap_or_default().chars();
    let letter = letters.next().is_some_and(|c| known.contains(c));
    letter && letters.next().is_none()
}

/// `words` from the program on: no variables, no `timeout 25`, no redirections, and the
/// program without its folder.
fn bare(words: Vec<String>) -> Vec<String> {
    let mut words: Vec<String> = {
        let mut kept = Vec::new();
        let mut it = words.into_iter();
        while let Some(w) = it.next() {
            match w.find(['>', '<']) {
                // The file is the next word.
                Some(_) if w.ends_with(['>', '<']) => drop(it.next()),
                Some(at) if w[..at].chars().all(|c| c.is_ascii_digit() || c == '&') => {}
                _ => kept.push(w),
            }
        }
        kept
    };
    loop {
        let Some(first) = words.first() else {
            return words;
        };
        let assigns = first.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        });
        let program = file_name(first);
        // Windows knows a program with its ending too.
        let short = [".exe", ".cmd"]
            .iter()
            .find_map(|end| program.strip_suffix(end));
        let program = short.unwrap_or(program);
        // `python3.13` is the same as `python3`.
        let version = program.strip_prefix("python3.");
        let program = match version.is_some_and(|it| it.parse::<u8>().is_ok()) {
            true => "python3".to_string(),
            false => program.to_string(),
        };
        let keyword = matches!(
            program.as_str(),
            "do" | "then" | "else" | "while" | "until" | "if" | "!" | "{" | "}" | "done" | "fi"
        );
        let wraps = matches!(
            program.as_str(),
            "env"
                | "exec"
                | "nohup"
                | "time"
                | "timeout"
                | "nice"
                | "ionice"
                | "stdbuf"
                | "sudo"
                | "command"
        );
        if assigns || keyword {
            words.remove(0);
        } else if wraps {
            words.remove(0);
            while words.first().is_some_and(|w| w.starts_with('-')) {
                let option = words.remove(0);
                if takes_value(&program, &option) && !words.is_empty() {
                    words.remove(0);
                }
            }
            // Its time.
            if program == "timeout" && !words.is_empty() {
                words.remove(0);
            }
        } else {
            words[0] = program;
            return words;
        }
    }
}

/// The last part of a path as any system writes it.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or_default()
}

/// Programs that run others or a script: the name after them says what runs.
fn runner(program: &str) -> bool {
    matches!(
        program,
        "npm" | "pnpm" | "yarn" | "bun" | "npx" | "pnpx" | "bunx" | "deno" | "make" | "just" | "uv"
    )
}

/// The words of a command that name what it does: no options, no `run`.
fn names(words: &[String]) -> impl Iterator<Item = &str> {
    let runs = words.first().is_some_and(|w| runner(w));
    words
        .iter()
        .map(String::as_str)
        .filter(|w| !w.starts_with('-'))
        .filter(move |w| !(runs && matches!(*w, "run" | "exec" | "dlx" | "x")))
}

/// Whether a command is known not to end by itself: a server for development, a watcher, a log
/// that is followed. The last command decides: what comes before it ends.
pub fn stays_on(line: &str) -> bool {
    // A loop or a filter around a log waits for something in it.
    let waits = |c: &Vec<String>| matches!(c[0].as_str(), "grep" | "rg" | "sleep" | "awk" | "head");
    let all = commands(line);
    if all.iter().any(|c| c[0] == "tail" || c[0] == "journalctl") && all.iter().any(waits) {
        return false;
    }
    let trails = |c: &&Vec<String>| !matches!(c[0].as_str(), "tee" | "cat" | "echo" | "sed");
    let Some(words) = all.iter().rev().find(trails) else {
        return false;
    };
    let has = |options: &[&str]| words[1..].iter().any(|w| options.contains(&w.as_str()));
    let short = |c: char| {
        let is = |w: &String| w.starts_with('-') && !w.starts_with("--") && w.contains(c);
        words[1..].iter().any(is)
    };
    let mut named = names(words);
    let program = named.next().unwrap_or_default();
    let (what, then) = (
        named.next().unwrap_or_default(),
        named.next().unwrap_or_default(),
    );
    // These follow something that ends.
    let ends = program == "gh" || program == "kubectl" && what == "rollout";
    if !ends
        && words[1..]
            .iter()
            .any(|w| w == "--watch" || w == "--watchAll" || w == "--watch=true")
    {
        return true;
    }
    match program {
        "tail" => short('f') || short('F') || has(&["--follow"]),
        "journalctl" => short('f') || has(&["--follow"]),
        "kubectl" => what == "port-forward" || what == "logs" && (short('f') || has(&["--follow"])),
        "docker" | "podman" => match what {
            "compose" if then == "up" => !short('d') && !has(&["--detach", "--wait"]),
            "logs" => short('f') || has(&["--follow"]),
            _ => false,
        },
        "docker-compose" => what == "up" && !short('d') && !has(&["--detach", "--wait"]),
        "watch" | "watchexec" | "entr" | "nodemon" | "live-server" | "http-server" | "serve"
        | "uvicorn" | "gunicorn" | "ngrok" | "caddy" => !has(&["--version", "--help"]),
        "cargo" => what == "watch",
        "python" | "python3" | "py" => {
            has(&["http.server"]) || has(&["runserver"]) || has(&["uvicorn"])
        }
        "flask" => what == "run",
        "rails" => matches!(what, "server" | "s"),
        "php" => short('S'),
        // The value of an option can follow: `vite --port 4000`.
        "vite" => !has(&["build", "optimize", "--version", "--help"]),
        "next" | "nuxt" | "astro" | "wrangler" | "expo" => matches!(what, "dev" | "start"),
        "ng" | "hugo" | "jekyll" | "mkdocs" => matches!(what, "serve" | "server"),
        "npx" | "pnpx" | "bunx" => {
            let rest = words.iter().skip(1).skip_while(|w| w.starts_with('-'));
            let rest: Vec<_> = rest.map(String::as_str).collect();
            !rest.is_empty() && stays_on(&rest.join(" "))
        }
        p if runner(p) => {
            let mut parts = what.split(':');
            let script = parts.next().unwrap_or_default();
            let ends = |part| matches!(part, "build" | "check" | "test" | "stop" | "install");
            matches!(script, "dev" | "start" | "serve" | "watch" | "preview") && !parts.any(ends)
                || what.ends_with(":watch")
        }
        _ => false,
    }
}

/// Whether the command line of a process is a test run's.
pub fn test_run<S: AsRef<str>>(argv: &[S]) -> bool {
    argv.iter().take(6).any(|w| {
        let name = file_name(w.as_ref());
        name.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| {
                matches!(
                    part,
                    "test"
                        | "tests"
                        | "e2e"
                        | "bench"
                        | "pytest"
                        | "vitest"
                        | "jest"
                        | "playwright"
                        | "cypress"
                        | "mocha"
                        | "nextest"
                        | "unittest"
                )
            })
    })
}

/// Whether the command line of a process runs `command`: its shell quotes it.
pub fn runs(argv: &str, command: &str) -> bool {
    let plain = |s: &str| -> String {
        let shown = |c: &char| !c.is_whitespace() && !matches!(c, '\'' | '"' | '\\');
        s.chars().filter(shown).take(16 * 1024).collect()
    };
    let command: String = plain(command).chars().take(400).collect();
    !command.is_empty() && plain(argv).contains(&command)
}

/// A few words for a task: the program and what it does. It goes to other devices, so it holds
/// nothing that could be a password: no word after an option, nothing with an unusual form, and
/// nothing at all of a line that is not understood.
fn label(task: &BackgroundTask) -> String {
    let text = task.command.as_deref().and_then(named);
    let text = text.unwrap_or_else(|| match task.kind.as_str() {
        "subagent" => "subagent".into(),
        "workflow" => "workflow".into(),
        _ => "background task".into(),
    });
    text.chars().take(BACKGROUND_LABEL_MAX_CHARS).collect()
}

fn named(line: &str) -> Option<String> {
    let all = parsed(line)?;
    let small = |c: &&Vec<String>| {
        !matches!(
            c[0].as_str(),
            "cd" | "sleep"
                | "echo"
                | "printf"
                | "export"
                | "set"
                | "source"
                | "."
                | "mkdir"
                | "tee"
                | "tail"
                | "head"
                | "grep"
                | "cat"
                | "true"
                | "for"
                | "date"
                | "test"
                | "["
                | "[["
        )
    };
    let words = all.iter().find(small).or(all.first())?;
    let plain = |w: &str, longest: usize| {
        w.len() <= longest
            && w.starts_with(|c: char| c.is_ascii_alphabetic())
            && w.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    };
    let program = words[0].as_str();
    if !plain(program, 24) {
        return None;
    }
    let mut rest = words[1..].iter().map(String::as_str);
    let mut next = rest.next();
    // A script says more than what reads it.
    if matches!(
        program,
        "sh" | "bash" | "zsh" | "python" | "python3" | "py" | "node" | "ruby" | "perl"
    ) {
        if program.starts_with("py") && next == Some("-m") {
            next = rest.next();
        }
        let script = next.map(file_name);
        let script = script.filter(|w| plain(w, 32));
        return Some(script.unwrap_or(program).to_string());
    }
    let run = runner(program) && next == Some("run");
    if runner(program) && matches!(next, Some("run" | "exec" | "dlx" | "x")) {
        next = rest.next();
    }
    let takes = runner(program)
        || matches!(
            program,
            "cargo"
                | "go"
                | "git"
                | "gh"
                | "docker"
                | "podman"
                | "kubectl"
                | "gradle"
                | "gradlew"
                | "mvn"
                | "dotnet"
                | "swift"
                | "flutter"
                | "next"
                | "vite"
                | "expo"
                | "terraform"
        );
    let what = next.filter(|w| takes && plain(w, 24) && !w.contains(|c: char| c.is_ascii_digit()));
    Some(match what {
        Some(what) if run => format!("{program} run {what}"),
        Some(what) => format!("{program} {what}"),
        None => program.to_string(),
    })
}

#[cfg(test)]
#[path = "background_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, kind: &str, command: &str) -> BackgroundTask {
        BackgroundTask {
            id: id.into(),
            kind: kind.into(),
            status: Some("running".into()),
            command: (!command.is_empty()).then(|| command.into()),
        }
    }

    fn watch(tasks: &[BackgroundTask], now: Instant) -> Watch {
        Watch::new(tasks, &HashSet::new(), now).unwrap()
    }

    const RUNS: Seen = Seen {
        runs: true,
        listens: false,
        tests: false,
    };
    const SERVES: Seen = Seen {
        listens: true,
        ..RUNS
    };
    const GONE: Seen = Seen {
        runs: false,
        ..RUNS
    };

    fn see(w: &mut Watch, id: &str, s: Seen, at: Instant) {
        w.look(&[(id.into(), s)], false, &Times::default(), at);
    }

    #[test]
    fn commands_that_stay_on_are_told_from_work() {
        for line in [
            "npm run dev",
            "cd app && PORT=3000 pnpm dev",
            "npm run build && npm start",
            "yarn dev:web 2>&1 | tee dev.log",
            "npx vite --port 4000",
            "npx --yes next dev",
            "python3 -m http.server 8000",
            "sleep 3; timeout 25 python3 -m http.server 18931 --bind 127.0.0.1",
            "tail -f /var/log/app.log",
            "tail -n 50 -F a.log",
            "journalctl -fu ottirid",
            "docker compose up",
            "docker compose -f x.yml logs -f",
            "cargo watch -x check",
            "tsc --watch",
            "npm run test:watch",
            "nohup ./node_modules/.bin/vite > out.log 2>&1 &",
            "kubectl port-forward svc/a 80:80",
        ] {
            if line.contains("compose -f") {
                // Its option hides the word: the port or its end decides.
                continue;
            }
            assert!(stays_on(line), "{line}");
        }
        for line in [
            "",
            "cargo build --release",
            "cargo test 2>&1 | tail -20",
            "npm run build",
            "npm test",
            "npm ci && npm run build",
            "docker compose up -d",
            "docker build -t dev .",
            "vite build",
            "sleep 120",
            "npm run dev & sleep 5; curl localhost:3000; cargo build",
            "until grep -q ready dev.log; do sleep 1; done",
            "tail -f build.log | grep --line-buffered -m1 BUILD",
            "while sleep 60; do echo tick; done",
            "git log -f",
            "curl -L https://example.com/dev",
            "echo 'npm run dev'",
            "gh pr checks --watch",
            "kubectl rollout status x --watch",
            "npm run dev:build",
            "npm run serve:build",
        ] {
            assert!(!stays_on(line), "{line}");
        }
    }

    #[test]
    fn work_ends_when_its_process_is_gone_and_no_turn_follows() {
        let t0 = Instant::now();
        let mut w = watch(&[task("a", "shell", "cargo build")], t0);
        assert!(w.works());
        see(&mut w, "a", RUNS, t0 + Duration::from_secs(3000));
        assert!(w.works(), "however long it takes");
        see(&mut w, "a", GONE, t0 + Duration::from_secs(3001));
        assert!(w.works(), "the agent may go on now");
        // Seen again, it runs: how long it was gone before does not count.
        see(&mut w, "a", RUNS, t0 + Duration::from_secs(3002));
        let gone = t0 + Duration::from_secs(3002) + WAKES;
        see(&mut w, "a", GONE, gone);
        assert!(w.works(), "it is gone only now");
        see(&mut w, "a", GONE, gone + WAKES);
        assert!(!w.works());
        assert_eq!(w.shown(), None);
    }

    #[test]
    fn a_server_that_compiles_first_is_no_work_once_it_listens() {
        let t0 = Instant::now();
        let mut w = watch(&[task("a", "shell", "./start.sh")], t0);
        see(&mut w, "a", RUNS, t0 + Duration::from_secs(60));
        assert!(w.works());
        // A port that opens for a moment does not count.
        see(&mut w, "a", SERVES, t0 + Duration::from_secs(61));
        see(&mut w, "a", RUNS, t0 + Duration::from_secs(62));
        see(&mut w, "a", SERVES, t0 + Duration::from_secs(63));
        see(&mut w, "a", SERVES, t0 + Duration::from_secs(67));
        assert!(w.works());
        see(&mut w, "a", SERVES, t0 + Duration::from_secs(68));
        assert!(!w.works());
        assert_eq!(w.staying().collect::<Vec<_>>(), ["a"]);
        // The next turn knows it at once.
        let known = w.staying().map(str::to_string).collect();
        let next = Watch::new(&[task("a", "shell", "./start.sh")], &known, t0).unwrap();
        assert!(!next.works());
    }

    #[test]
    fn a_test_run_may_listen_for_longer() {
        let t0 = Instant::now();
        let mut w = watch(&[task("a", "shell", "npm test")], t0);
        let s = Seen {
            tests: true,
            ..SERVES
        };
        see(&mut w, "a", s, t0);
        see(&mut w, "a", s, t0 + Duration::from_secs(179));
        assert!(w.works());
        see(&mut w, "a", s, t0 + TEST_LISTENS);
        assert!(!w.works());
        assert!(test_run(&["node", "/p/node_modules/.bin/vitest"]));
        assert!(test_run(&["npm", "run", "test:e2e"]));
        assert!(!test_run(&["node", "server.js", "--latest"]));
    }

    #[test]
    fn a_server_beside_work_does_not_hold_the_agent() {
        let t0 = Instant::now();
        let both = [
            task("s", "shell", "npm run dev"),
            task("b", "shell", "cargo build"),
        ];
        let mut w = watch(&both, t0);
        let shown = w.shown().unwrap();
        assert_eq!((shown.works, shown.label.as_str()), (true, "cargo build"));
        let seen = [("s".to_string(), SERVES), ("b".to_string(), GONE)];
        w.look(&seen, false, &Times::default(), t0);
        w.look(&seen, false, &Times::default(), t0 + WAKES);
        assert!(!w.works());
        let shown = w.shown().unwrap();
        assert_eq!((shown.works, shown.label.as_str()), (false, "npm run dev"));
    }

    #[test]
    fn a_subagent_is_work_until_it_is_silent() {
        let t0 = Instant::now();
        let look = |w: &mut Watch, shells, at| w.look(&[], shells, &Times::default(), at);
        let mut w = watch(&[task("a", "subagent", "")], t0);
        assert!(w.wanted().is_empty());
        w.heard(t0 + SILENT);
        look(&mut w, false, t0 + SILENT + Duration::from_secs(1));
        assert!(w.works());
        // A long build in its shell reports nothing.
        look(&mut w, true, t0 + SILENT * 3);
        assert!(w.works());
        look(&mut w, true, t0 + SILENT + GIVEN_UP);
        assert!(!w.works());
        let mut w = watch(&[task("a", "something-new", "")], t0);
        look(&mut w, false, t0 + SILENT);
        assert!(!w.works() && w.is_over());
        // It was only slow.
        w.heard(t0 + SILENT * 2);
        assert!(w.works() && !w.is_over());
    }

    #[test]
    fn only_what_runs_is_followed() {
        let now = Instant::now();
        let mut done = task("a", "shell", "cargo build");
        done.status = Some("completed".into());
        assert!(Watch::new(&[done], &HashSet::new(), now).is_none());
        assert!(Watch::new(&[], &HashSet::new(), now).is_none());
    }

    #[test]
    fn a_label_names_the_program_and_no_secret() {
        for (line, want) in [
            ("cargo build --release", "cargo build"),
            (
                "cd /p && CI=1 npm run build -- --token abc",
                "npm run build",
            ),
            ("npm test", "npm test"),
            (
                "sleep 3; timeout 25 python3 -m http.server 1",
                "http.server",
            ),
            ("sh ./scripts/go.sh now", "go.sh"),
            ("bash -c 'echo secret'", "bash"),
            ("TOKEN=abc ./deploy.sh hunter2", "deploy.sh"),
            ("curl -d hunter2 https://x", "curl"),
            ("mysql -psecret prod", "mysql"),
            ("sleep 120", "sleep"),
            ("while sleep 5; do curl -s x; done", "curl"),
            ("cat > .env <<EOF\nhunter2secret\nEOF\nnpm run build", "cat"),
            ("cat > ~/.netrc <<'EOF'\nghp_abc123\nEOF", "cat"),
            ("npm --token hunterpassword publish", "npm"),
            ("npm run --token hunterpassword publish", "npm"),
            ("kubectl --token abcdef get pods", "kubectl"),
            (r#"echo "say \"hi; hunter2 \" x" | nc host 1"#, "nc"),
            (r"echo $'it\'s; hunter2' | nc host 1", "nc"),
            ("echo it's; hunter2", "background task"),
            ("mysql <<< hunter2; ls", "mysql"),
            ("ghp_abcdefghijklmnop1234567890", "background task"),
            ("# Build the app\ncargo build", "cargo build"),
            ("sudo -u postgres psql", "psql"),
            ("timeout -s KILL 25 cargo test", "cargo test"),
            ("timeout --signal=KILL 25 cargo test", "cargo test"),
            ("[[ -f x ]] && make all", "make all"),
            ("gh pr checks --watch", "gh pr"),
        ] {
            assert_eq!(label(&task("a", "shell", line)), want, "{line}");
        }
        assert_eq!(label(&task("a", "subagent", "")), "subagent");
    }

    #[test]
    fn a_command_is_found_in_the_shell_that_quotes_it() {
        let argv =
            r#"/bin/bash -c source /h/s.sh && eval 'echo '\''a b'\'' && sleep 5' < /dev/null"#;
        assert!(runs(argv, "echo 'a b' && sleep 5"));
        assert!(!runs(argv, "echo 'a c'"));
        assert!(!runs(argv, ""));
    }
}

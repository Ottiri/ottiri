use ottiri_core::background::{runs, test_run, Seen};
use ottiri_platform::process::{self, Listening};
use ottiri_protocol::msg::BackgroundTask;
use std::collections::{HashMap, HashSet};

/// The processes below `root`, each with its parent.
fn below(children: &HashMap<i32, Vec<i32>>, root: i32) -> Vec<(i32, i32)> {
    let of = |parent: i32| {
        let since = process::start(parent);
        let all = children.get(&parent).into_iter().flatten().copied();
        // An older process is the child of one that had this number before.
        all.filter(move |pid| process::start(*pid) >= since)
            .map(move |pid| (pid, parent))
    };
    let mut found: Vec<_> = of(root).collect();
    let mut at = 0;
    while at < found.len() && found.len() < 100_000 {
        let next: Vec<_> = of(found[at].0).collect();
        found.extend(next);
        at += 1;
    }
    found
}

fn argv(pid: i32) -> Vec<String> {
    let words = process::arguments(pid).unwrap_or_default().into_iter();
    words.map(|w| w.to_string_lossy().into_owned()).collect()
}

/// Whether `pid` is a shell that agents run commands in. `cmd` only starts their helpers.
fn is_shell(pid: i32) -> bool {
    let name = process::name(pid).unwrap_or_default();
    matches!(name.as_str(), "sh" | "bash" | "pwsh" | "powershell")
}

/// Claude Code writes `>nul` as `>/dev/null` for its shell.
fn for_bash(command: &str) -> String {
    let mut parts = command.split('>');
    let mut line = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let to = part.trim_start();
        let (word, rest) = to.split_at(to.find(|c: char| !c.is_alphanumeric()).unwrap_or(to.len()));
        line.push('>');
        match word.eq_ignore_ascii_case("nul") {
            true => line.extend(["/dev/null", rest]),
            false => line.push_str(part),
        }
    }
    line
}

/// What is seen of `tasks` below the agent's Terminal process `root`, and whether another shell
/// of the agent runs.
pub(in super::super) fn look(root: u32, tasks: &[BackgroundTask]) -> (Vec<(String, Seen)>, bool) {
    let root = root as i32;
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for (pid, parent) in process::snapshot().unwrap_or_default() {
        children.entry(parent).or_default().push(pid);
    }
    let all = below(&children, root);
    let shells: HashSet<i32> = all.iter().map(|p| p.0).filter(|p| is_shell(*p)).collect();
    // The first shell of each command: Git's one starts itself again.
    let first = |it: &&(i32, i32)| shells.contains(&it.0) && !shells.contains(&it.1);
    let leaders = all.iter().filter(first).map(|it| (it.0, argv(it.0)));
    let leaders: Vec<_> = leaders.collect();
    let listening = (!tasks.is_empty()).then(Listening::now);
    let mut taken = HashSet::new();
    let mut seen = Vec::new();
    for task in tasks {
        let command = task.command.as_deref().unwrap_or_default();
        let bash = for_bash(command);
        let is_task = |line: &str| runs(line, command) || runs(line, &bash);
        let mut free = leaders.iter().filter(|it| !taken.contains(&it.0));
        let Some((leader, line)) = free.find(|it| is_task(&it.1.join(" "))) else {
            seen.push((task.id.clone(), Seen::default()));
            continue;
        };
        taken.insert(*leader);
        let own = below(&children, *leader);
        let listens = |pid: i32| listening.as_ref().is_some_and(|it| it.held_by(pid));
        let listens = listens(*leader) || own.iter().any(|it| listens(it.0));
        // A shell with the whole line says nothing about the server that it started.
        let mut others = own.iter().map(|it| argv(it.0));
        let tests = listens && others.any(|it| it.get(1..) != line.get(1..) && test_run(&it));
        let it = Seen {
            runs: true,
            listens,
            tests,
        };
        seen.push((task.id.clone(), it));
    }
    let shells = leaders.iter().any(|it| !taken.contains(&it.0));
    (seen, shells)
}

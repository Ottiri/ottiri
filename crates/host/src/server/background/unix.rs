use ottiri_core::background::{runs, test_run, Seen};
use ottiri_platform::process::{self, Listening};
use ottiri_protocol::msg::BackgroundTask;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
struct Process {
    pid: i32,
    session: i32,
}

/// The live processes of this computer, by their parent.
fn processes() -> HashMap<i32, Vec<Process>> {
    let mut children: HashMap<i32, Vec<Process>> = HashMap::new();
    for pid in process::all() {
        if let Some(it) = process::facts(pid).filter(|it| !it.ended) {
            let session = it.session;
            let process = Process { pid, session };
            children.entry(it.parent).or_default().push(process);
        }
    }
    children
}

/// Those below `root`.
fn below(children: &HashMap<i32, Vec<Process>>, root: i32) -> Vec<Process> {
    let of = |parent: i32| children.get(&parent).into_iter().flatten().copied();
    let mut found: Vec<Process> = of(root).collect();
    let mut at = 0;
    // The table is read piece by piece: a number that was used again could close a circle.
    while at < found.len() && found.len() < 100_000 {
        let next = of(found[at].pid);
        found.extend(next);
        at += 1;
    }
    found
}

fn argv(pid: i32) -> Vec<String> {
    let words = process::arguments(pid).unwrap_or_default().into_iter();
    words
        .map(|w| w.to_string_lossy().into_owned())
        .filter(|w| !w.is_empty())
        .collect()
}

fn is_shell(pid: i32) -> bool {
    let name = process::name(pid).unwrap_or_default();
    matches!(name.as_str(), "sh" | "bash" | "zsh" | "dash" | "fish")
}

/// Whether `pid` is the process of `task`.
fn is_task(pid: i32, task: &BackgroundTask) -> bool {
    let output = process::output(pid);
    let name = format!("{}.output", task.id);
    if output.is_some_and(|to| to.file_name().is_some_and(|n| *n == *name)) {
        return true;
    }
    let command = task.command.as_deref().unwrap_or_default();
    task.kind == "monitor" && runs(&argv(pid).join(" "), command)
}

/// What is seen of `tasks` below the agent's Terminal process `root`, and whether another shell
/// of the agent runs.
pub(in super::super) fn look(root: u32, tasks: &[BackgroundTask]) -> (Vec<(String, Seen)>, bool) {
    let children = processes();
    let all = below(&children, root as i32);
    let leaders: Vec<i32> = all
        .iter()
        .filter(|p| p.pid == p.session)
        .map(|p| p.pid)
        .collect();
    let listening = (!tasks.is_empty()).then(Listening::now);
    let mut taken = HashSet::new();
    let mut seen = Vec::new();
    for task in tasks {
        let leader = leaders.iter().find(|p| is_task(**p, task));
        let Some(&leader) = leader.filter(|p| taken.insert(**p)) else {
            seen.push((task.id.clone(), Seen::default()));
            continue;
        };
        let own = below(&children, leader);
        // A process that was left by its parent still belongs to the session.
        let left = all.iter().filter(|p| p.session == leader).map(|p| p.pid);
        let members: HashSet<i32> = own.iter().map(|p| p.pid).chain(left).collect();
        // Not a helper in a session of its own: the daemon of a build tool listens too.
        let mut serves = all.iter().filter(|p| p.session == leader);
        let listens = serves.any(|p| listening.as_ref().is_some_and(|it| it.held_by(p.pid)));
        // The shell holds the whole line: a build before a server says nothing about the server.
        let mut others = members.iter().filter(|p| **p != leader);
        let tests = listens && others.any(|p| test_run(&argv(*p)));
        let it = Seen {
            runs: true,
            listens,
            tests,
        };
        seen.push((task.id.clone(), it));
    }
    let mut others = leaders.iter().filter(|p| !taken.contains(p));
    let shells = others.any(|p| is_shell(*p));
    (seen, shells)
}

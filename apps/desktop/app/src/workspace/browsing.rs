//! The panel beside the terminal: the Git changes and the files of the session's project. It
//! only reads. A look asks the Host for whatever is on the screen; what a person does starts
//! a new one, and the answers of an older one are dropped.
use super::*;
use crate::{
    hosts::{FileStat, Reader},
    project::{self, Change, Folders, Kind as LineKind, Page, Status},
    sessions,
};
use ottiri_hostlink::HostErrorCode;
use ottiri_platform::files::{self, Open as _};
use ottiri_protocol::artifact::ArtifactInfo;
use std::{collections::BTreeSet, fs, io::Write, sync::atomic::AtomicU64, thread};

/// How long after an answer the Host is asked again.
const AGAIN: Duration = Duration::from_secs(3);
/// And while only the number of changes is on the screen.
const COUNT: Duration = Duration::from_secs(20);
/// Opening a file that takes longer says so.
pub(super) const SLOW: Duration = Duration::from_millis(400);
/// More of a file is not shown.
const TEXT: u64 = 1024 * 1024;
/// A larger file on another computer is not copied here.
const COPY: u64 = 100 * 1024 * 1024;
/// Copies of files from other computers, below the profile.
const COPIES: &str = "xdg/cache/opened";

pub(super) const CHANGES: i32 = 0;
const FILES: i32 = 1;
const ARTIFACTS: i32 = 2;

/// What one page shows.
#[derive(Clone, PartialEq)]
enum Of {
    Change(Change),
    File(String),
}

#[derive(Clone)]
struct Shown {
    of: Of,
    text: Option<Result<Page, String>>,
    /// The file `text` was read from.
    stat: Option<FileStat>,
    /// Why `text` is not what the Host has now.
    old: Option<String>,
}

#[derive(Default)]
pub(super) struct Panel {
    key: Option<Key>,
    host: Option<String>,
    cwd: String,
    status: Option<Result<Status, String>>,
    /// Why `status` is not what the Host has now.
    old: Option<String>,
    folders: Folders,
    open: BTreeSet<String>,
    query: String,
    found: Option<Result<Vec<project::Entry>, String>>,
    page: Option<Shown>,
    artifacts: Vec<ArtifactInfo>,
    /// The latest look. An older one stops.
    turn: Arc<AtomicU64>,
}

/// One answer of a look.
enum Seen {
    /// The file did not change.
    Same(Of),
    Page(Of, Result<Page, String>, Option<FileStat>),
    Folder(String, Result<Vec<project::Entry>, String>),
    Found(String, Result<Vec<project::Entry>, String>),
    Status(Result<Status, String>),
}

/// The text of `of`, or `None` when it is still what `known` says.
fn read(
    host: &Reader,
    cwd: &str,
    of: &Of,
    known: Option<FileStat>,
) -> Result<Option<(Page, Option<FileStat>)>, String> {
    match of {
        Of::Change(change) => {
            let text = host.diff(cwd, &change.path, change.mode)?;
            Ok(Some((project::diff(&text), None)))
        }
        Of::File(path) => {
            let stat = host.stat(path)?;
            if known == Some(stat) {
                return Ok(None);
            }
            let mut bytes = Vec::new();
            host.read(path, TEXT, |more| {
                bytes.extend_from_slice(more);
                Ok(())
            })?;
            let size = stat.size.max(bytes.len() as u64);
            Ok(Some((project::file(&bytes, size), Some(stat))))
        }
    }
}

/// The repository's top folder: Git names changed files from there.
fn top(host: &Reader, cwd: &str) -> Result<String, String> {
    Path::new(cwd)
        .ancestors()
        .filter_map(Path::to_str)
        .find(|folder| host.stat(&format!("{folder}/.git")).is_ok())
        .map(str::to_owned)
        .ok_or_else(|| "its repository was not found".into())
}

fn row_id(change: &Change) -> String {
    format!("{} {}", change.mode.word(), change.path)
}

fn join(folder: &str, path: &str) -> String {
    format!("{}/{path}", folder.trim_end_matches('/'))
}

/// Copy a file here so that a program can show it. Nobody can change the copy by mistake and
/// believe the original changed, and it cannot be started as a program.
fn copy(host: &Reader, path: &str, root: &Path) -> Result<PathBuf, String> {
    let name = project::split(path).1;
    if outside::is_starter(Path::new(name)) {
        return Err("this file starts a program; look at its text here".into());
    }
    let stat = host.stat(path)?;
    if stat.is_dir {
        return Err("this is a folder on another computer".into());
    }
    if stat.size > COPY {
        return Err("it is larger than 100 MB".into());
    }
    let copies = root.join(COPIES);
    let folder = copies.join(Uuid::new_v4().simple().to_string());
    let made = |error: std::io::Error| error.to_string();
    match files::create_private_dir(&copies) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(made(error)),
        _ => files::create_private_dir(&folder).map_err(made)?,
    }
    let target = folder.join(name);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .private()
        .open(&target)
        .map_err(made)?;
    host.read(path, COPY, |bytes| file.write_all(bytes).map_err(made))?;
    let mut permissions = file.metadata().map_err(made)?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions).map_err(made)?;
    Ok(target)
}

/// Open a file in the program this desktop has for it, and say what is special about that. One
/// from another computer, or one that is a program itself, is opened as a copy.
fn open(host: &Reader, path: &str, local: bool, root: &Path) -> Result<&'static str, String> {
    let here = Path::new(path);
    let copied = match local {
        true => {
            let meta = fs::metadata(here).map_err(|error| error.to_string())?;
            // Reading a device or a pipe may never end.
            if !meta.is_file() && !meta.is_dir() {
                return Err("it is no regular file".into());
            }
            files::is_program(here)
        }
        false => true,
    };
    let target = match copied {
        true => copy(host, path, root)?,
        false => here.to_owned(),
    };
    outside::open_file(&target).map_err(|error| format!("{error:#}"))?;
    Ok(match (local, copied) {
        (_, false) => "",
        (false, _) => "Opened a copy. Changes to it do not reach the Host.",
        (true, _) => "This file is a program. A copy was opened to read.",
    })
}

/// The first of `paths` that is a file on the Host.
fn find(host: &Reader, cwd: Option<&str>, paths: &[String]) -> Result<String, String> {
    let mut home = None;
    let mut why = "there is no such file".to_owned();
    for path in paths {
        let path = if let Some(rest) = path.strip_prefix("~/") {
            if home.is_none() {
                home = Some(host.ask::<String>("get_home_dir", serde_json::json!({}))?);
            }
            join(home.as_deref().unwrap_or_default(), rest)
        } else if path.starts_with('/') {
            path.clone()
        } else if let Some(cwd) = cwd {
            join(cwd, path)
        } else {
            continue;
        };
        match host.command("file_stat", serde_json::json!({ "path": path })) {
            Ok(stat) if stat["is_dir"] == true => {
                why = "it is a folder".into();
            }
            Ok(_) => return Ok(path),
            Err(error) if matches!(error.code, HostErrorCode::Offline | HostErrorCode::Timeout) => {
                return Err("its Host is offline".into());
            }
            Err(error) if error.message.contains("ermission denied") => {
                why = "its Host may not read it".into();
            }
            Err(_) => {}
        }
    }
    Err(why)
}

/// Forget the copies of the last run. A program that still has one open keeps it.
pub(super) fn sweep(root: &Path) {
    let old = |entry: &fs::DirEntry| {
        let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
        modified
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(24 * 60 * 60))
    };
    for entry in fs::read_dir(root.join(COPIES))
        .into_iter()
        .flatten()
        .flatten()
    {
        if old(&entry) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

impl App {
    /// The panel follows the session on the screen.
    pub(super) fn follow_files(&self, hosts: &[HostSnapshot]) {
        let ui = &self.ui;
        let active = self.state.borrow().active.clone();
        let active = active.filter(|_| ui.get_view() == TERMINALS);
        let mut panel = self.panel.borrow_mut();
        let cwd = active.as_ref().and_then(|key| {
            let host = hosts.iter().find(|host| host.status.host == key.0)?;
            let mut list = host.terminals.iter().flatten();
            let info = list.find(|info| info.terminal == key.1)?;
            Some((info.spec.cwd.clone(), info.artifacts.clone()))
        });
        let new = cwd.as_ref().and_then(|(_, all)| presenting::newest(all));
        let made = active.as_ref().zip(new);
        self.made
            .replace(made.map(|(key, (one, _))| (key.0.clone(), one.id, one.version)));
        ui.set_new_artifact(
            new.map(|(one, _)| label(&one.title))
                .unwrap_or_default()
                .into(),
        );
        ui.set_new_artifacts_more(new.map_or(0, |(_, more)| more as i32));
        let Some((cwd, artifacts)) = cwd else {
            // Nothing is asked while nobody sees it. What it showed is kept.
            panel.turn.fetch_add(1, Ordering::Relaxed);
            panel.key = None;
            if ui.get_view() == TERMINALS {
                ui.set_files_changed(0);
            }
            return;
        };
        ui.set_artifacts(artifacts.len() as i32);
        let new = panel.artifacts != artifacts;
        panel.artifacts = artifacts;
        if panel.key == active {
            drop(panel);
            if new && ui.get_files_tab() == ARTIFACTS {
                self.show_files();
            }
            return;
        }
        panel.key = active;
        // Two sessions can work in one folder of one Host, or on two Hosts.
        let host = panel.key.as_ref().map(|key| key.0.clone());
        if (&panel.host, &panel.cwd) != (&host, &cwd) {
            ui.set_files_query(Default::default());
            ui.set_files_note(Default::default());
            *panel = Panel {
                key: panel.key.take(),
                host,
                cwd,
                turn: panel.turn.clone(),
                artifacts: std::mem::take(&mut panel.artifacts),
                ..Default::default()
            };
        }
        drop(panel);
        self.look_at_files();
    }

    /// Ask the Host for what the panel shows now, and again a little later. Closed, it only
    /// counts the changes, and only for a person who uses the window.
    pub(super) fn look_at_files(&self) {
        self.show_files();
        let panel = self.panel.borrow();
        let Some(key) = panel.key.clone() else { return };
        let turn = panel.turn.fetch_add(1, Ordering::Relaxed) + 1;
        let latest = panel.turn.clone();
        let host = self.hosts.reader(&key.0);
        let cwd = panel.cwd.clone();
        let open = self.ui.get_files_open();
        let counts = self.state.borrow().attended.present(Instant::now());
        let page = panel.page.as_ref().filter(|_| open);
        let page = page.map(|page| (page.of.clone(), page.stat));
        let files = open && self.ui.get_files_tab() == FILES && page.is_none();
        let query = panel.query.clone();
        let folders: Vec<_> = match files && query.is_empty() {
            true => std::iter::once(cwd.clone())
                .chain(panel.open.iter().cloned())
                .collect(),
            false => Vec::new(),
        };
        thread::spawn(move || {
            let started = Instant::now();
            let current = || latest.load(Ordering::Relaxed) == turn;
            let tell = {
                let latest = latest.clone();
                move |seen| {
                    let latest = latest.clone();
                    post(move |app| {
                        if latest.load(Ordering::Relaxed) == turn {
                            app.saw(seen);
                        }
                    });
                }
            };
            match host {
                _ if !open && !counts => {}
                Err(error) => {
                    if let Some((of, _)) = page {
                        tell(Seen::Page(of, Err(error.clone()), None));
                    }
                    tell(Seen::Status(Err(error)));
                }
                Ok(host) => {
                    if let Some((of, known)) = page {
                        match read(&host, &cwd, &of, known) {
                            Ok(None) => tell(Seen::Same(of)),
                            Ok(Some((page, stat))) => tell(Seen::Page(of, Ok(page), stat)),
                            Err(error) => tell(Seen::Page(of, Err(error), None)),
                        }
                    }
                    if files && !query.is_empty() {
                        tell(Seen::Found(query.clone(), host.search(&cwd, &query)));
                    }
                    for folder in folders {
                        if !current() {
                            return;
                        }
                        let entries = host.folder(&folder);
                        tell(Seen::Folder(folder, entries));
                    }
                    if current() {
                        tell(Seen::Status(host.status(&cwd)));
                    }
                }
            }
            // A slow Host or a very large project is asked less often.
            let pause = if open { AGAIN } else { COUNT };
            thread::sleep(pause.max(started.elapsed() * 5));
            if current() {
                post(move |app| {
                    if app.panel.borrow().turn.load(Ordering::Relaxed) == turn {
                        app.look_at_files();
                    }
                });
            }
        });
    }

    fn saw(&self, seen: Seen) {
        {
            let mut panel = self.panel.borrow_mut();
            match seen {
                Seen::Same(of) => {
                    if let Some(page) = panel.page.as_mut().filter(|page| page.of == of) {
                        page.old = None;
                    }
                }
                // What was read stays readable when the Host is gone.
                Seen::Page(of, text, stat) => {
                    if let Some(page) = panel.page.as_mut().filter(|page| page.of == of) {
                        match text {
                            Err(error) if matches!(page.text, Some(Ok(_))) => {
                                page.old = Some(error)
                            }
                            text => (page.text, page.stat, page.old) = (Some(text), stat, None),
                        }
                    }
                }
                Seen::Folder(path, entries) => {
                    // A folder that is gone is not asked for again.
                    if entries.is_err()
                        && path != panel.cwd
                        && panel.folders.get(&path).is_some_and(Result::is_ok)
                    {
                        panel.open.remove(&path);
                        panel.folders.remove(&path);
                    } else {
                        panel.folders.insert(path, entries);
                    }
                }
                Seen::Found(query, entries) => {
                    if panel.query == query {
                        panel.found = Some(entries);
                    }
                }
                Seen::Status(Err(error)) if matches!(panel.status, Some(Ok(_))) => {
                    panel.old = Some(error);
                }
                Seen::Status(status) => (panel.status, panel.old) = (Some(status), None),
            }
        }
        self.show_files();
    }

    /// Draw the panel from the last answers.
    fn show_files(&self) {
        let panel = self.panel.borrow();
        let ui = &self.ui;
        let changes = match &panel.status {
            Some(Ok(status)) => project::changes(status),
            _ => Vec::new(),
        };
        ui.set_files_changed(changes.len() as i32);
        ui.set_files_branch(match (&panel.status, &panel.old) {
            (_, Some(error)) => label(&format!("Not up to date: {error}")).into(),
            (Some(Ok(status)), None) => status.summary().into(),
            _ => Default::default(),
        });
        let mut empty = "";
        let mut rows = Vec::new();
        if ui.get_files_tab() == CHANGES {
            empty = match &panel.status {
                None => "Looking…",
                Some(Err(error)) => error,
                Some(Ok(status)) if !status.is_repo => "This project has no Git repository",
                Some(Ok(_)) => "No changes",
            };
            let mut last = None;
            for change in &changes {
                if last.replace(change.mode) != Some(change.mode) {
                    rows.push(FileRow {
                        heading: change.mode.heading().into(),
                        ..Default::default()
                    });
                }
                let (folder, name) = project::split(&change.path);
                let detail = [label(folder), change.note.clone()];
                rows.push(FileRow {
                    id: row_id(change).into(),
                    name: label(name).into(),
                    detail: detail
                        .iter()
                        .filter(|text| !text.is_empty())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" · ")
                        .into(),
                    letter: change.letter.to_string().into(),
                    tone: match change.letter {
                        'A' | 'C' => Tone::Mint,
                        'D' | '!' => Tone::Amber,
                        'R' => Tone::Purple,
                        _ => Tone::Muted,
                    },
                    ..Default::default()
                });
            }
        } else if ui.get_files_tab() == ARTIFACTS {
            empty = "This session has no Artifacts. An agent makes one when you ask for a page.";
            rows = presenting::rows(&panel.artifacts, sessions::now());
        } else if panel.query.is_empty() {
            let tree = project::tree(&panel.cwd, &panel.folders);
            if tree.is_empty() {
                empty = match (&panel.status, panel.folders.is_empty()) {
                    (Some(Err(error)), true) => error,
                    (_, true) => "Looking…",
                    _ => "This folder is empty",
                };
            }
            rows.extend(tree.into_iter().map(|(depth, row)| match row {
                Ok(entry) => FileRow {
                    open: panel.open.contains(&entry.path),
                    id: entry.path.into(),
                    name: label(&entry.name).into(),
                    folder: entry.is_dir,
                    depth: depth as i32,
                    ..Default::default()
                },
                Err(error) => FileRow {
                    name: label(&error).into(),
                    tone: Tone::Amber,
                    depth: depth as i32,
                    ..Default::default()
                },
            }));
        } else {
            let start = join(&panel.cwd, "");
            match &panel.found {
                None => empty = "Looking…",
                Some(Err(error)) => empty = error,
                Some(Ok(entries)) => {
                    empty = "Nothing found";
                    // A folder is not a place to go to here; the files in it are found too.
                    rows.extend(entries.iter().filter(|entry| !entry.is_dir).map(|entry| {
                        let place = entry.path.strip_prefix(&start).unwrap_or(&entry.path);
                        FileRow {
                            id: entry.path.as_str().into(),
                            name: label(&entry.name).into(),
                            detail: label(project::split(place).0).into(),
                            ..Default::default()
                        }
                    }));
                }
            }
        }
        ui.set_files_empty(label(empty).into());
        sync(&self.file_rows, rows);
        ui.set_files_page(panel.page.is_some());
        let Some(page) = &panel.page else {
            sync(&self.file_lines, Vec::new());
            return;
        };
        ui.set_files_old(match &page.old {
            Some(error) => label(&format!("Not up to date: {error}")).into(),
            None => Default::default(),
        });
        let (path, deleted) = match &page.of {
            Of::Change(change) => (change.path.as_str(), change.deleted()),
            Of::File(path) => {
                let start = join(&panel.cwd, "");
                (path.strip_prefix(&start).unwrap_or(path), false)
            }
        };
        let (folder, name) = project::split(path);
        ui.set_files_name(label(name).into());
        ui.set_files_folder(label(folder).into());
        ui.set_files_can_open(!deleted);
        let place = match &page.of {
            Of::Change(shown) => changes.iter().position(|change| change.same(shown)),
            Of::File(_) => None,
        };
        if let Some(change) = place.map(|at| &changes[at]) {
            // Going back leads to the row of this file.
            let id = row_id(change);
            let row = self.file_rows.iter().position(|row| row.id == id.as_str());
            ui.set_files_at(row.map_or(-1, |row| row as i32));
        }
        ui.set_files_place(place.map_or(0, |at| at as i32 + 1));
        let lines = match &page.text {
            None => Vec::new(),
            Some(Ok(text)) => {
                ui.set_files_added(text.added as i32);
                ui.set_files_removed(text.removed as i32);
                let line = |line: &project::Line| FileLine {
                    kind: match line.kind {
                        LineKind::Same => 0,
                        LineKind::Added => 1,
                        LineKind::Removed => 2,
                        LineKind::Note => 3,
                    },
                    number: line
                        .number
                        .map(|n| n.to_string())
                        .unwrap_or_default()
                        .into(),
                    text: line.text.as_str().into(),
                };
                text.lines.iter().map(line).collect()
            }
            Some(Err(error)) => vec![FileLine {
                kind: 3,
                text: label(error).into(),
                ..Default::default()
            }],
        };
        sync(&self.file_lines, lines);
    }

    fn turn_page(&self, of: Option<Of>) {
        self.panel.borrow_mut().page = of.map(|of| Shown {
            of,
            text: None,
            stat: None,
            old: None,
        });
        self.ui.set_files_added(0);
        self.ui.set_files_removed(0);
        self.ui.set_files_note(Default::default());
        self.look_at_files();
    }

    pub(super) fn toggle_files(&self) {
        let ui = &self.ui;
        let open = !ui.get_files_open();
        if open && ui.get_access_docked() {
            self.close_access();
        }
        ui.set_files_open(open);
        self.refresh();
        self.look_at_files();
        match open {
            true => ui.invoke_focus_files(),
            false => ui.invoke_focus_terminal(),
        }
    }

    /// Open the panel with this tab, or close it when it shows it already.
    pub(super) fn toggle_panel(&self, tab: i32) {
        let ui = &self.ui;
        if ui.get_files_tab() != tab {
            ui.set_files_tab(tab);
            ui.set_files_at(-1);
            self.turn_page(None);
            if ui.get_files_open() {
                return ui.invoke_focus_files();
            }
        }
        self.toggle_files();
    }

    /// Show what changed in the project of a session.
    pub(super) fn review_changes(&self, key: Key) {
        if self.ui.get_access_docked() {
            self.close_access();
        }
        self.ui.set_files_open(true);
        self.ui.set_files_tab(CHANGES);
        self.select(key);
        self.show(TERMINALS);
        self.turn_page(None);
        self.ui.invoke_focus_files();
    }

    pub(super) fn choose_files_tab(&self) {
        self.turn_page(None);
    }

    pub(super) fn search_files(&self, query: &str) {
        {
            let mut panel = self.panel.borrow_mut();
            panel.query = query.trim().to_owned();
            panel.found = None;
        }
        self.look_at_files();
    }

    /// Open a row: a folder in the tree, a file, or the changes of one.
    pub(super) fn press_file(&self, id: &str) {
        if self.ui.get_files_tab() == CHANGES {
            let change = match &self.panel.borrow().status {
                Some(Ok(status)) => project::changes(status)
                    .into_iter()
                    .find(|change| id == row_id(change)),
                _ => None,
            };
            if let Some(change) = change {
                self.turn_page(Some(Of::Change(change)));
            }
            return;
        }
        if self.ui.get_files_tab() == ARTIFACTS {
            let host = self.panel.borrow().key.as_ref().map(|key| key.0.clone());
            if let (Some(host), Ok(id)) = (host, id.parse()) {
                self.open_artifact(&host, id);
            }
            return;
        }
        let row = self.file_rows.iter().find(|row| row.id == id);
        match row {
            Some(row) if row.folder => {
                {
                    let mut panel = self.panel.borrow_mut();
                    if !panel.open.remove(id) {
                        panel.open.insert(id.into());
                    }
                    let Panel {
                        folders, open, cwd, ..
                    } = &mut *panel;
                    folders.retain(|path, _| path == cwd || open.contains(path));
                }
                self.look_at_files();
            }
            Some(_) if !id.is_empty() => self.turn_page(Some(Of::File(id.into()))),
            _ => {}
        }
    }

    pub(super) fn files_back(&self) {
        self.turn_page(None);
    }

    /// The next or previous changed file.
    pub(super) fn step_change(&self, by: i32) {
        let next = {
            let panel = self.panel.borrow();
            let (Some(Ok(status)), Some(page)) = (&panel.status, &panel.page) else {
                return;
            };
            let Of::Change(shown) = &page.of else { return };
            let changes = project::changes(status);
            // A change that is gone meanwhile leaves its place to the first one.
            let at = changes.iter().position(|change| change.same(shown));
            let next = at.map_or(0, |at| at as i32 + by);
            usize::try_from(next)
                .ok()
                .and_then(|next| changes.get(next).cloned())
        };
        if let Some(change) = next {
            self.turn_page(Some(Of::Change(change)));
        }
    }

    /// What the open page is about, with the Host it is on.
    fn paged(&self) -> Option<(Key, String, Of)> {
        let panel = self.panel.borrow();
        let page = panel.page.as_ref()?;
        Some((panel.key.clone()?, panel.cwd.clone(), page.of.clone()))
    }

    /// The full path of the open page, found on another thread.
    fn with_path(
        &self,
        run: impl FnOnce(&Reader, String) -> Result<String, String> + Send + 'static,
    ) {
        let Some((key, cwd, of)) = self.paged() else {
            return;
        };
        let host = self.hosts.reader(&key.0);
        thread::spawn(move || {
            let note = host.and_then(|host| {
                let path = match &of {
                    Of::File(path) => path.clone(),
                    Of::Change(change) => join(&top(&host, &cwd)?, &change.path),
                };
                run(&host, path)
            });
            let note = note.unwrap_or_else(|error| format!("Not done: {error}"));
            post(move |app| {
                if app
                    .paged()
                    .is_some_and(|page| page.0 == key && page.2 == of)
                {
                    app.ui.set_files_note(label(&note).into());
                }
            });
        });
    }

    /// Open the file in the program this desktop has for it. One from another computer, or
    /// one that is a program itself, is opened as a copy.
    pub(super) fn open_file(&self) {
        let Some((key, ..)) = self.paged() else {
            return;
        };
        let (local, root) = (key.0 == LOCAL_HOST_ID, self.root.clone());
        self.ui.set_files_note("Opening…".into());
        self.with_path(move |host, path| open(host, &path, local, &root).map(str::to_owned));
    }

    /// Open a file that the text of a session names, after a click on it. The text is
    /// untrusted and can be read in several ways: the first that is a file counts.
    pub(super) fn open_named(&self, key: &Key, named: Named) {
        let list = self.hosts.host(&key.0).ok();
        let list = list.and_then(|host| host.snapshot().terminals);
        let info = list.and_then(|list| list.into_iter().find(|info| info.terminal == key.1));
        let cwd = info.map(|info| info.spec.cwd);
        let (local, root) = (key.0 == LOCAL_HOST_ID, self.root.clone());
        let host = self.hosts.reader(&key.0);
        let said = label(&named.said);
        let done = Arc::new(AtomicBool::new(false));
        let opening = format!("Opening {said}…");
        let (late, text) = (done.clone(), opening.clone());
        slint::Timer::single_shot(SLOW, move || {
            post(move |app| {
                if !late.load(Ordering::Acquire) {
                    app.tell(&text, false);
                }
            });
        });
        thread::spawn(move || {
            let note = host
                .and_then(|host| {
                    let path = find(&host, cwd.as_deref(), &named.paths)?;
                    let note = open(&host, &path, local, &root)?;
                    Ok(match local && !note.is_empty() {
                        true => note.to_owned(),
                        // The text can say less than what it leads to.
                        false if !named.printed || path != named.said => format!("Opened {path}"),
                        false => String::new(),
                    })
                })
                .unwrap_or_else(|error| format!("{said} not opened: {error}"));
            done.store(true, Ordering::Release);
            post(move |app| {
                // Another file can be on its way.
                if !note.is_empty() || app.ui.get_remark() == label(&opening).as_str() {
                    app.tell(&note, true);
                }
            });
        });
    }

    pub(super) fn copy_path(&self) {
        self.with_path(|_, path| {
            let copied = format!("Copied {path}");
            post(move |app| app.outside.copy(path));
            Ok(copied)
        });
    }
}

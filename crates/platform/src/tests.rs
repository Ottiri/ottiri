//! What every system must keep.

use crate::files::{self, rename_new, Open};
use crate::local::{self, Bounded, Stream};
use crate::process;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

fn soon() -> Instant {
    Instant::now() + Duration::from_millis(150)
}

fn bounded(stream: &Stream) -> Bounded<'_> {
    Bounded {
        stream,
        until: soon(),
    }
}

#[test]
fn a_connection_names_the_process_at_its_other_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let missing = local::connect(&path, soon()).unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    let listener = local::bind(&path).unwrap();
    assert_eq!(
        local::bind(&path).unwrap_err().kind(),
        io::ErrorKind::AddrInUse
    );
    let ours = local::connect(&path, soon()).unwrap();
    let theirs = local::accept(&listener).unwrap();
    for side in [&ours, &theirs] {
        let peer = local::peer(side).unwrap();
        assert_eq!(peer.pid, std::process::id());
        assert!(peer.is_us());
    }
    bounded(&ours).write_all(b"there").unwrap();
    bounded(&theirs).write_all(b"back").unwrap();
    let (mut there, mut back) = ([0; 5], [0; 4]);
    bounded(&theirs).read_exact(&mut there).unwrap();
    bounded(&ours).read_exact(&mut back).unwrap();
    assert_eq!((&there, &back), (b"there", b"back"));
    // An endpoint whose listener has ended can be served again.
    drop((ours, theirs, listener));
    local::remove(&path).unwrap();
    local::bind(&path).unwrap();
}

#[test]
fn what_the_other_side_wrote_before_it_closed_still_arrives() {
    let (ours, theirs) = local::pair().unwrap();
    bounded(&theirs).write_all(b"last words").unwrap();
    drop(theirs);
    let mut heard = String::new();
    bounded(&ours).read_to_string(&mut heard).unwrap();
    assert_eq!(heard, "last words");
    assert!(bounded(&ours).write_all(&[0; 1 << 20]).is_err());
}

#[test]
fn nothing_waits_longer_than_its_deadline() {
    let start = Instant::now();
    let (ours, _theirs) = local::pair().unwrap();
    let read = bounded(&ours).read(&mut [0; 8]).unwrap_err();
    assert_eq!(read.kind(), io::ErrorKind::TimedOut);
    let written = bounded(&ours).write_all(&vec![0; 8 << 20]).unwrap_err();
    assert_eq!(written.kind(), io::ErrorKind::TimedOut);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let _full = local::bind(&path).unwrap();
    let mut waiting = Vec::new();
    let error = loop {
        match local::connect(&path, soon()) {
            Ok(stream) => waiting.push(stream),
            Err(error) => break error.kind(),
        }
    };
    // macOS refuses at once when the queue is full.
    let expected = [io::ErrorKind::TimedOut, io::ErrorKind::ConnectionRefused];
    assert!(expected.contains(&error), "{error}");
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_stopped_connect_and_an_impossible_path_end_at_once() {
    let far = Instant::now() + Duration::from_secs(60);
    let stopped = local::connect_unless(Path::new("/nowhere"), far, &|| true).unwrap_err();
    assert_eq!(stopped.kind(), io::ErrorKind::ConnectionAborted);
    for path in ["".into(), "a\0b".into(), "x".repeat(local::PATH_MAX + 1)] {
        let refused = local::connect(Path::new(&path), far).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
    }
    local::check_path(Path::new(&"x".repeat(local::PATH_MAX))).unwrap();
}

#[test]
fn a_rename_never_replaces() {
    let dir = tempfile::tempdir().unwrap();
    let [a, b, c] = ["a", "b", "c"].map(|name| dir.path().join(name));
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    // A file system without this step says so and changes nothing.
    match rename_new(&a, &b) {
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::AlreadyExists),
        Ok(done) => assert!(!done),
    }
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "b");
    if rename_new(&a, &c).unwrap() {
        assert_eq!(std::fs::read_to_string(&c).unwrap(), "a");
    }
}

#[test]
fn a_running_process_has_a_start_and_a_program() {
    let me = std::process::id() as i32;
    assert!(process::all().contains(&me));
    assert_eq!(process::start(me), process::facts(me).map(|it| it.start));
    assert!(process::start(me).is_some());
    let program = process::program(me).unwrap().canonicalize().unwrap();
    let expected = std::env::current_exe().unwrap().canonicalize().unwrap();
    assert_eq!(program, expected);
    let handle = process::Handle::open(me).unwrap();
    assert!(!handle.ended(Duration::from_millis(20)));
    // No system gives out this number.
    let missing = process::Handle::open(0x7fff_fffe).map(drop);
    assert_eq!(missing.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn what_is_private_stays_private_and_links_are_not_followed() {
    use std::fs::OpenOptions;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    files::create_private_dir(&home).unwrap();
    let again = files::create_private_dir(&home).unwrap_err();
    assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
    let (a, b) = (home.join("a"), home.join("b"));
    let make = |path: &Path| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).private().no_follow();
        options.open(path).unwrap()
    };
    make(&a).write_all(b"secret").unwrap();
    let other = make(&b);
    for path in [&home, &a, &b] {
        let access = files::access(path).unwrap();
        assert!(access.ours && access.private, "{path:?} {access:?}");
    }
    files::sync_dir(&home).unwrap();
    std::fs::hard_link(&a, home.join("c")).unwrap();
    let number = |name: &str| {
        let file = std::fs::File::open(home.join(name)).unwrap();
        files::identity(&file).unwrap()
    };
    assert_eq!(number("a"), number("c"));
    assert_ne!(number("a"), files::identity(&other).unwrap());

    // Open to others until it is made private.
    for (path, wide) in [(home.join("folder"), true), (home.join("file"), false)] {
        match wide {
            true => std::fs::create_dir(&path).unwrap(),
            false => std::fs::write(&path, "x").unwrap(),
        }
        open_to_all(&path);
        assert!(!files::access(&path).unwrap().private);
        files::make_private(&path).unwrap();
        let access = files::access(&path).unwrap();
        assert!(access.ours && access.private);
        let inside = if wide { path.join("new") } else { path };
        std::fs::write(&inside, "y").unwrap();
        #[cfg(windows)]
        assert!(files::access(&inside).unwrap().private);
    }

    let link = home.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&a, &link).unwrap();
    // Windows lets only some users make links.
    #[cfg(windows)]
    if std::os::windows::fs::symlink_file(&a, &link).is_err() {
        return;
    }
    let opened = OpenOptions::new().read(true).no_follow().open(&link);
    assert!(!opened.is_ok_and(|file| file.metadata().unwrap().is_file()));
    assert!(files::make_private(&link).is_err());
}

#[cfg(unix)]
fn open_to_all(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(windows)]
fn open_to_all(path: &Path) {
    // S-1-1-0 is everybody.
    let mut command = std::process::Command::new("icacls");
    let done = command.arg(path).args(["/grant", "*S-1-1-0:R"]).output();
    assert!(done.unwrap().status.success());
}

/// Not a test: a program that starts another one, and both stay.
#[test]
#[ignore]
fn stay_with_another() {
    use std::process::{Command, Stdio};
    let mut other = Command::new(std::env::current_exe().unwrap());
    other.args(["--ignored", "only_stay"]).stdout(Stdio::null());
    let mut other = other.spawn().unwrap();
    println!("other {}", other.id());
    other.wait().unwrap();
}

#[test]
#[ignore]
fn only_stay() {
    std::thread::sleep(Duration::from_secs(60));
}

#[test]
fn a_tree_ends_as_a_whole() {
    use std::io::BufRead;
    use std::process::{Command, Stdio};
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--ignored", "--nocapture", "stay_with_another"]);
    command.stdout(Stdio::piped());
    process::Tree::prepare(&mut command);
    let mut child = command.spawn().unwrap();
    let mut tree = process::Tree::of(&child).unwrap();
    let mut lines = io::BufReader::new(child.stdout.take().unwrap()).lines();
    let other = lines
        .find_map(|line| Some(line.unwrap().rsplit_once("other ")?.1.parse().unwrap()))
        .unwrap();
    let other = process::Handle::open(other).unwrap();
    assert!(tree.kill());
    child.wait().unwrap();
    assert!(other.ended(Duration::from_secs(5)));
    let end = Instant::now() + Duration::from_secs(5);
    while tree.kill() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_shared_clock_keeps_pace() {
    let (clock, start) = (process::shared_clock().unwrap(), Instant::now());
    std::thread::sleep(Duration::from_millis(30));
    let (passed, most) = (process::shared_clock().unwrap() - clock, start.elapsed());
    assert!(passed >= 29_000_000, "{passed}");
    assert!(Duration::from_nanos(passed) <= most + Duration::from_millis(20));
}

/// Both sides wait for the other when one of them is shut down, at any moment of that wait.
#[test]
fn a_shutdown_ends_every_read_that_waits() {
    let (done, ended) = std::sync::mpsc::channel();
    for round in 0..20_000 {
        let (ours, theirs) = local::pair().unwrap();
        let readers = [&ours, &theirs].map(|side| {
            let (mut side, done) = (side.try_clone().unwrap(), done.clone());
            std::thread::spawn(move || {
                let read = side.read(&mut [0]);
                done.send(()).unwrap();
                read
            })
        });
        for _ in 0..round % 100 * 20 {
            std::hint::spin_loop();
        }
        ours.shutdown(std::net::Shutdown::Both).unwrap();
        for reader in readers {
            let waited = ended.recv_timeout(Duration::from_secs(10));
            waited.unwrap_or_else(|_| panic!("a read still waits in round {round}"));
            drop(reader);
        }
    }
}

/// A virus scanner opens each new file for a moment, and does not let others rename it.
#[cfg(windows)]
#[test]
fn a_file_is_replaced_when_another_program_closes_it() {
    use std::os::windows::fs::OpenOptionsExt;
    let folder = tempfile::tempdir().unwrap();
    let (old, new) = (folder.path().join("old"), folder.path().join("new"));
    std::fs::write(&old, "old").unwrap();
    std::fs::write(&new, "new").unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&old)
        .unwrap();
    assert!(std::fs::rename(&new, &old).is_err());
    let closing = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(held);
    });
    files::replace(&new, &old).unwrap();
    closing.join().unwrap();
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "new");
}

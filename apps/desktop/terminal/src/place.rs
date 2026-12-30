//! Paths as text. They belong to the computer of a session, which can run another system than
//! this one: how a path begins says how it is read.

/// `C:\` or `C:/`, and `\\computer\`.
pub fn is_windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    drive && matches!(bytes[2], b'\\' | b'/') || path.starts_with(r"\\")
}

/// Whether it says the whole way from the top.
pub fn is_whole(path: &str) -> bool {
    path.starts_with('/') || is_windows(path)
}

/// What stands between two names. Elsewhere than on Windows a name can hold a backslash.
fn cuts(path: &str) -> fn(char) -> bool {
    match is_windows(path) {
        true => |c| matches!(c, '/' | '\\'),
        false => |c| c == '/',
    }
}

/// Without what stands behind the last name.
pub fn trimmed(path: &str) -> &str {
    path.trim_end_matches(cuts(path))
}

/// The folder part of a path, and its last name.
pub fn split(path: &str) -> (&str, &str) {
    let path = trimmed(path);
    let at = path.rfind(cuts(path));
    at.map_or(("", path), |at| (&path[..at], &path[at + 1..]))
}

/// What is typed so far of the last name, and the folder before it with its slash.
pub fn typed(path: &str) -> (&str, &str) {
    path.split_at(path.rfind(cuts(path)).map_or(0, |at| at + 1))
}

/// The last name, or all of it when there is none.
pub fn name(path: &str) -> &str {
    Some(split(path).1)
        .filter(|it| !it.is_empty())
        .unwrap_or(path)
}

pub fn join(folder: &str, path: &str) -> String {
    match is_windows(folder) {
        true => format!(r"{}\{}", trimmed(folder), path.replace('/', r"\")),
        false => format!("{}/{path}", trimmed(folder)),
    }
}

/// The folder itself, then each one that it is in.
pub fn upwards(folder: &str) -> impl Iterator<Item = &str> {
    let folder = Some(trimmed(folder)).filter(|it| !it.is_empty());
    std::iter::successors(folder, |it| {
        Some(split(it).0).filter(|above| !above.is_empty())
    })
}

/// To compare what a person typed: Windows does not mind capitals, or which slash it is.
pub fn plain(path: &str) -> String {
    match is_windows(path) {
        true => path.replace('/', r"\").to_lowercase(),
        false => path.to_lowercase(),
    }
}

/// Whether both name the same folder.
pub fn same(one: &str, other: &str) -> bool {
    let (one, other) = (trimmed(one), trimmed(other));
    one == other || is_windows(one) && plain(one) == plain(other)
}

/// How the program `shell` reads this path. The Unix shells of Windows swallow a `\`, and Linux
/// there has the drives below `/mnt`.
pub fn read_by(path: &str, shell: &str) -> String {
    let shell = name(shell).to_ascii_lowercase();
    let linux = shell == "wsl.exe";
    if !is_windows(path) || !(linux || shell == "bash.exe") {
        return path.to_owned();
    }
    let path = path.replace('\\', "/");
    match path.split_once(':') {
        Some((drive, rest)) if linux => format!("/mnt/{}{rest}", drive.to_ascii_lowercase()),
        _ => path,
    }
}

#[test]
fn a_shell_gets_the_path_that_it_reads() {
    let (path, bash) = (r"C:\a b\c.png", r"C:\Program Files\Git\bin\bash.exe");
    assert_eq!(read_by(path, bash), "C:/a b/c.png");
    assert_eq!(
        read_by(path, r"C:\Windows\System32\wsl.exe"),
        "/mnt/c/a b/c.png"
    );
    for other in ["", "claude", r"C:\Windows\System32\cmd.exe"] {
        assert_eq!(read_by(path, other), path);
    }
    assert_eq!(read_by("/a/c.png", "bash.exe"), "/a/c.png");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_beginning_says_how_a_path_is_read() {
        for (path, folder, last) in [
            ("/home/a/work", "/home/a", "work"),
            ("/home/a/work/", "/home/a", "work"),
            (r"/home/a/odd\name", "/home/a", r"odd\name"),
            (r"C:\Users\a\work", r"C:\Users\a", "work"),
            (r"C:/Users/a\work\", r"C:/Users/a", "work"),
            (r"\\tower\files\work", r"\\tower\files", "work"),
            ("work", "", "work"),
        ] {
            assert_eq!(split(path), (folder, last), "{path}");
            assert_eq!(name(path), last);
        }
        assert_eq!((name("/"), name(r"C:\")), ("/", "C:"));
        assert!(is_whole("/a") && is_whole(r"C:\") && is_whole("c:/a"));
        assert!(!is_whole("a/b") && !is_whole("C:a") && !is_whole("a:42") && !is_whole(""));
    }

    #[test]
    fn a_path_grows_and_shrinks_in_its_own_way() {
        assert_eq!(join("/", "a/b"), "/a/b");
        assert_eq!(join(r"C:\", "a/b"), r"C:\a\b");
        assert_eq!(join("/home/a/", "b"), "/home/a/b");
        let up: Vec<_> = upwards(r"C:\Users\a").collect();
        assert_eq!(up, [r"C:\Users\a", r"C:\Users", "C:"]);
        assert_eq!(
            upwards("/home/a/").collect::<Vec<_>>(),
            ["/home/a", "/home"]
        );
        assert_eq!(typed(r"C:\Us"), (r"C:\", "Us"));
        assert_eq!(typed("/home/"), ("/home/", ""));
    }

    #[test]
    fn windows_does_not_mind_capitals_and_slashes() {
        assert!(same(r"C:\Work\", "c:/work"));
        assert!(!same("/Work", "/work") && same("/work/", "/work"));
    }
}

//! `node:path`, on text, for the platform this runs on.
use std::borrow::Cow;
use std::path::PathBuf;

pub const SEP: char = if cfg!(windows) { '\\' } else { '/' };

pub(crate) fn is_sep(ch: char) -> bool {
    ch == '/' || (cfg!(windows) && ch == '\\')
}

/// Drive or share prefix on Windows (`C:`, `\\server\share`), empty elsewhere.
fn root_len(path: &str) -> usize {
    if !cfg!(windows) {
        return 0;
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return 2;
    }
    if bytes.len() > 2 && is_sep(bytes[0] as char) && is_sep(bytes[1] as char) && !is_sep(bytes[2] as char) {
        let mut parts = path[2..].splitn(3, is_sep);
        if let (Some(server), Some(share)) = (parts.next(), parts.next())
            && !share.is_empty()
        {
            return 2 + server.len() + 1 + share.len();
        }
    }
    0
}

/// The root with the separators after it: `/`, `C:\`, `\\server\share\`.
pub(crate) fn root_with_separators(path: &str) -> usize {
    path.len() - path[root_len(path)..].trim_start_matches(is_sep).len()
}

pub fn is_absolute(path: &str) -> bool {
    path[root_len(path)..].starts_with(is_sep) || (root_len(path) > 2)
}

pub fn normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let root = root_len(path);
    let rest = &path[root..];
    let absolute = rest.starts_with(is_sep) || root > 2;
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(is_sep) {
        match part {
            "" | "." => {}
            ".." => match parts.last() {
                Some(last) if *last != ".." => {
                    parts.pop();
                }
                _ if !absolute => parts.push(".."),
                _ => {}
            },
            other => parts.push(other),
        }
    }
    let mut out = path[..root].replace(if cfg!(windows) { '/' } else { '\0' }, "\\");
    if absolute {
        out.push(SEP);
    }
    out.push_str(&parts.join(&SEP.to_string()));
    if parts.is_empty() && !absolute {
        out.push('.');
    }
    if rest.ends_with(is_sep) && (!parts.is_empty() || !absolute) {
        out.push(SEP);
    }
    out
}

pub fn join(parts: &[&str]) -> String {
    let joined: Vec<&str> = parts.iter().copied().filter(|part| !part.is_empty()).collect();
    if joined.is_empty() { ".".to_owned() } else { normalize(&joined.join(&SEP.to_string())) }
}

pub fn resolve(parts: &[&str]) -> String {
    let current = std::iter::once_with(|| std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default());
    let parts = parts.iter().rev().filter(|part| !part.is_empty()).map(|part| Cow::Borrowed(*part)).chain(current.map(Cow::Owned));
    let (mut drive, mut tail, mut absolute) = (String::new(), String::new(), false);
    for part in parts {
        let (root, rest) = part.split_at(root_len(&part));
        if drive.is_empty() {
            drive = root.to_owned();
        } else if !root.is_empty() && !root.eq_ignore_ascii_case(&drive) {
            continue;
        }
        if !absolute {
            tail = if tail.is_empty() { rest.to_owned() } else { format!("{rest}{SEP}{tail}") };
            absolute = is_absolute(&part);
        }
        // `\a` is on the drive of a part before it, or else on the current one.
        if absolute && !(cfg!(windows) && drive.is_empty()) {
            break;
        }
    }
    let normal = normalize(&if absolute { drive + &tail } else { format!("{drive}{SEP}{tail}") });
    let root = root_len(&normal);
    if normal.len() > root + 1 && normal.ends_with(SEP) { normal[..normal.len() - 1].to_owned() } else { normal }
}

pub fn dirname(path: &str) -> String {
    let root = root_len(path);
    let rest = path[root..].trim_end_matches(is_sep);
    match rest.rfind(is_sep) {
        Some(0) => path[..root + 1].to_owned(),
        // Node.js names the folder of `//b` as `//`.
        Some(1) if rest.starts_with(is_sep) => path[..root + if cfg!(windows) { 1 } else { 2 }].to_owned(),
        Some(index) => path[..root + index].to_owned(),
        None if path[root..].starts_with(is_sep) => path[..root + 1].to_owned(),
        None if root > 0 => path[..root].to_owned(),
        None => ".".to_owned(),
    }
}

pub fn basename(path: &str) -> &str {
    let rest = path[root_len(path)..].trim_end_matches(is_sep);
    rest.rfind(is_sep).map_or(rest, |index| &rest[index + 1..])
}

/// `path.extname`, including the dot; empty for dotfiles.
pub fn extname(path: &str) -> &str {
    let name = basename(path);
    match name.rfind('.') {
        Some(0) | None => "",
        _ if name == ".." => "",
        Some(index) => &name[index..],
    }
}

pub fn relative(from: &str, to: &str) -> String {
    let (from, to) = (resolve(&[from]), resolve(&[to]));
    let same = |a: &str, b: &str| if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b };
    if same(&from, &to) {
        return String::new();
    }
    if !same(&from[..root_len(&from)], &to[..root_len(&to)]) {
        return to;
    }
    let split = |path: &str| path.split(is_sep).filter(|part| !part.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    let (a, b) = (split(&from), split(&to));
    let shared = a.iter().zip(&b).take_while(|(x, y)| same(x, y)).count();
    let mut out = vec![".."; a.len() - shared];
    out.extend(b[shared..].iter().map(String::as_str));
    out.join(&SEP.to_string())
}

/// Drops the `\\?\` prefix Windows adds to canonical paths; Node never shows it.
pub fn plain(path: PathBuf) -> PathBuf {
    if cfg!(windows)
        && let Some(text) = path.to_str()
    {
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{share}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

/// `os.homedir()`
pub fn home() -> String {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(variable)
        .ok()
        .filter(|home| !home.is_empty())
        .unwrap_or_else(|| std::env::home_dir().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default())
}

/// `os.tmpdir()`
pub fn tmp() -> String {
    // Not `std::env::temp_dir`, which prefers other variables and has another
    // answer without one: locks lie here that the Node.js worker shares.
    let set = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    if cfg!(windows) {
        let text = set("TEMP").or_else(|| set("TMP")).unwrap_or_else(|| format!("{}\\temp", set("SystemRoot").or_else(|| set("windir")).unwrap_or_default()));
        return text.strip_suffix('\\').filter(|short| !short.is_empty() && !short.ends_with(':')).unwrap_or(&text).to_owned();
    }
    let text = ["TMPDIR", "TMP", "TEMP"].into_iter().find_map(set).unwrap_or_else(|| "/tmp".to_owned());
    text.strip_suffix('/').filter(|short| !short.is_empty()).unwrap_or(&text).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn an_empty_path_keeps_its_last_separator() {
        assert_eq!([normalize("./"), normalize("a/../"), normalize("."), normalize("//"), normalize("../")], ["./", "./", ".", "/", "../"]);
        assert_eq!(join(&["", "./"]), "./");
        assert_eq!(["a//b", "//b", "///b", "/a//b", "//", "/"].map(dirname), ["a/", "//", "//", "/a/", "/", "/"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_path_without_a_drive_gets_one() {
        assert_eq!(resolve(&["D:\\work", "\\a", "b"]), "D:\\a\\b");
        assert_eq!(resolve(&["/a/../b/"]), format!("{}\\b", &std::env::current_dir().unwrap().to_string_lossy()[..2]));
        assert_eq!(resolve(&["Q:a"]), "Q:\\a");
        assert_eq!(resolve(&["Q:"]), "Q:\\");
        assert_eq!(resolve(&["Q:\\b", "R:c"]), "R:\\c");
        assert_eq!([normalize("C:"), normalize("C:.\\"), normalize("C:a/../b")], ["C:.", "C:.\\", "C:b"]);
    }
}

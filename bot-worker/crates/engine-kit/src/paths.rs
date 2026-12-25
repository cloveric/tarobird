//! `path.posix` and `path.win32` of Node, chosen by a platform value. Several
//! ported functions take the platform as an argument and must give Windows
//! answers on any machine; `tb_js::path` knows only the machine it runs on.
use crate::env::Platform;

/// `path.posix` or `path.win32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paths {
    windows: bool,
}

pub const POSIX: Paths = Paths { windows: false };
pub const WIN32: Paths = Paths { windows: true };
/// Plain `path`.
pub const HOST: Paths = Paths { windows: cfg!(windows) };

pub const fn of(platform: Platform) -> Paths {
    Paths { windows: platform.is_windows() }
}

type Chars = [char];

fn text(chars: &Chars) -> String {
    chars.iter().collect()
}

fn is_drive(ch: Option<&char>) -> bool {
    ch.is_some_and(char::is_ascii_alphabetic)
}

const RESERVED: [&str; 28] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
];

/// `colon` is `path.indexOf(":")`; without one the original compares the text
/// minus its last character.
fn is_reserved(path: &Chars, colon: Option<usize>) -> bool {
    let end = colon.unwrap_or(path.len().saturating_sub(1)).min(path.len());
    RESERVED.contains(&text(&path[..end]).to_uppercase().as_str())
}

impl Paths {
    pub const fn sep(self) -> char {
        if self.windows { '\\' } else { '/' }
    }

    pub const fn delimiter(self) -> char {
        if self.windows { ';' } else { ':' }
    }

    const fn is_sep(self, ch: char) -> bool {
        ch == '/' || (self.windows && ch == '\\')
    }

    fn sep_at(self, path: &Chars, index: usize) -> bool {
        path.get(index).is_some_and(|ch| self.is_sep(*ch))
    }

    /// `normalizeString`: resolves `.` and `..`.
    fn tidy(self, path: &Chars, allow_above_root: bool) -> String {
        let mut parts: Vec<String> = Vec::new();
        for part in path.split(|ch| self.is_sep(*ch)) {
            match text(part).as_str() {
                "" | "." => {}
                ".." => match parts.last() {
                    Some(last) if last != ".." => {
                        parts.pop();
                    }
                    _ if allow_above_root => parts.push("..".to_owned()),
                    _ => {}
                },
                other => parts.push(other.to_owned()),
            }
        }
        parts.join(if self.windows { "\\" } else { "/" })
    }

    pub fn is_absolute(self, path: &str) -> bool {
        let mut chars = path.chars();
        let first = chars.next();
        if first.is_some_and(|ch| self.is_sep(ch)) {
            return true;
        }
        self.windows && is_drive(first.as_ref()) && chars.next() == Some(':') && chars.next().is_some_and(|ch| self.is_sep(ch))
    }

    /// Scans `\\server\share`. Returns the end of the first part, the start of
    /// the second and its end, when at least the server and one separator match.
    fn share(self, path: &Chars) -> Option<(usize, usize, usize)> {
        let len = path.len();
        let skip = |mut index: usize, separators: bool| {
            while index < len && self.is_sep(path[index]) == separators {
                index += 1;
            }
            index
        };
        let first = skip(2, false);
        if first >= len || first == 2 {
            return None;
        }
        let second = skip(first, true);
        if second >= len || second == first {
            return None;
        }
        let end = skip(second, false);
        (end == len || end != second).then_some((first, second, end))
    }

    pub fn normalize(self, path: &str) -> String {
        if path.is_empty() {
            return ".".to_owned();
        }
        let chars: Vec<char> = path.chars().collect();
        if !self.windows {
            let absolute = chars[0] == '/';
            let trailing = chars[chars.len() - 1] == '/';
            let mut out = self.tidy(&chars, !absolute);
            if out.is_empty() {
                return if absolute {
                    "/"
                } else if trailing {
                    "./"
                } else {
                    "."
                }
                .to_owned();
            }
            if trailing {
                out.push('/');
            }
            return if absolute { format!("/{out}") } else { out };
        }
        self.normalize_windows(&chars)
    }

    fn normalize_windows(self, path: &Chars) -> String {
        let len = path.len();
        if len == 1 {
            return if path[0] == '/' { "\\".to_owned() } else { text(path) };
        }
        let colon = path.iter().position(|ch| *ch == ':');
        let mut root = 0;
        let mut device: Option<String> = None;
        let mut absolute = false;
        if self.is_sep(path[0]) {
            absolute = true;
            if self.sep_at(path, 1) {
                if let Some((first, second, end)) = self.share(path) {
                    let name = text(&path[2..first]);
                    if name == "." || name == "?" {
                        device = Some(format!("\\\\{name}"));
                        root = 4;
                        // slice(4, indexOf(":") + 1)
                        let possible = &path[4.min(len)..colon.map_or(0, |at| at + 1).max(4).min(len)];
                        if is_reserved(possible, Some(possible.len().saturating_sub(1))) {
                            device = Some(format!("\\\\?\\{}", text(possible)));
                            root = 4 + possible.len();
                        }
                    } else if end == len {
                        return format!("\\\\{name}\\{}\\", text(&path[second..]));
                    } else {
                        device = Some(format!("\\\\{name}\\{}", text(&path[second..end])));
                        root = end;
                    }
                }
            } else {
                root = 1;
            }
        } else if let Some(at) = colon.filter(|at| *at > 0) {
            if is_drive(path.first()) && at == 1 {
                device = Some(text(&path[..2]));
                root = 2;
                if self.sep_at(path, 2) {
                    absolute = true;
                    root = 3;
                }
            } else if is_reserved(path, Some(at)) {
                device = Some(text(&path[..=at]));
                root = at + 1;
            }
        }
        let mut tail = if root < len { self.tidy(&path[root..], !absolute) } else { String::new() };
        if tail.is_empty() && !absolute {
            tail.push('.');
        }
        if !tail.is_empty() && self.is_sep(path[len - 1]) {
            tail.push('\\');
        }
        if !absolute && device.is_none() && colon.is_some() {
            // CVE-2024-36139: a relative path must not turn into a drive path.
            let mut start = tail.chars();
            if is_drive(start.next().as_ref()) && start.next() == Some(':') {
                return format!(".\\{tail}");
            }
            let risky = (0..len).any(|index| path[index] == ':' && (index == len - 1 || self.sep_at(path, index + 1)));
            if risky {
                return format!(".\\{tail}");
            }
        }
        if is_reserved(path, colon) {
            return format!(".\\{}{tail}", device.unwrap_or_default());
        }
        let device = device.unwrap_or_default();
        if absolute { format!("{device}\\{tail}") } else { format!("{device}{tail}") }
    }

    pub fn join(self, parts: &[&str]) -> String {
        let parts: Vec<&str> = parts.iter().copied().filter(|part| !part.is_empty()).collect();
        let Some(first) = parts.first() else { return ".".to_owned() };
        if !self.windows {
            return self.normalize(&parts.join("/"));
        }
        let mut joined: Vec<char> = parts.join("\\").chars().collect();
        // Two leading separators mean a share only when the first part says so.
        let lead = first.chars().take(3).take_while(|ch| self.is_sep(*ch)).count();
        if !(lead == 2 && first.chars().count() > 2) {
            let slashes = joined.iter().take_while(|ch| self.is_sep(**ch)).count();
            if slashes >= 2 {
                joined.splice(..slashes, ['\\']);
            }
        }
        let reserved = joined.split(|ch| *ch == '\\').any(|part| {
            let colon = part.iter().position(|ch| *ch == ':');
            colon.is_some() && is_reserved(part, colon)
        });
        if reserved {
            return joined.into_iter().map(|ch| if ch == '/' { '\\' } else { ch }).collect();
        }
        self.normalize(&joined.into_iter().collect::<String>())
    }

    pub fn resolve(self, parts: &[&str]) -> String {
        if self.windows { self.resolve_windows(parts) } else { self.resolve_posix(parts) }
    }

    fn resolve_posix(self, parts: &[&str]) -> String {
        let mut out = String::new();
        let mut absolute = false;
        for part in parts.iter().rev().filter(|part| !part.is_empty()) {
            out = format!("{part}/{out}");
            absolute = part.starts_with('/');
            if absolute {
                break;
            }
        }
        if !absolute {
            let current = cwd();
            absolute = current.starts_with('/');
            out = format!("{current}/{out}");
        }
        let chars: Vec<char> = out.chars().collect();
        let tail = self.tidy(&chars, !absolute);
        match (absolute, tail.is_empty()) {
            (true, _) => format!("/{tail}"),
            (false, true) => ".".to_owned(),
            (false, false) => tail,
        }
    }

    fn resolve_windows(self, parts: &[&str]) -> String {
        let mut device = String::new();
        let mut tail = String::new();
        let mut absolute = false;
        let mut index = parts.len();
        loop {
            // The current directory comes last, after every argument.
            let last = index == 0;
            let part = if last {
                if device.is_empty() {
                    cwd()
                } else {
                    // Windows keeps one current directory per drive.
                    let current = std::env::var(format!("={device}")).ok().filter(|dir| !dir.is_empty()).unwrap_or_else(cwd);
                    let mut chars = current.chars();
                    let drive: String = chars.by_ref().take(2).collect();
                    if drive.to_lowercase() != device.to_lowercase() && chars.next() == Some('\\') { format!("{device}\\") } else { current }
                }
            } else {
                index -= 1;
                parts[index].to_owned()
            };
            if part.is_empty() {
                if last {
                    break;
                }
                continue;
            }
            let path: Vec<char> = part.chars().collect();
            let (own, root, rooted) = self.root(&path);
            if !own.is_empty() {
                if device.is_empty() {
                    device = own;
                } else if own.to_lowercase() != device.to_lowercase() {
                    if last {
                        break;
                    }
                    continue;
                }
            }
            if absolute {
                if !device.is_empty() {
                    break;
                }
            } else {
                tail = format!("{}\\{tail}", text(&path[root.min(path.len())..]));
                absolute = rooted;
                if rooted && !device.is_empty() {
                    break;
                }
            }
            if last {
                break;
            }
        }
        let chars: Vec<char> = tail.chars().collect();
        let tail = self.tidy(&chars, !absolute);
        if absolute {
            format!("{device}\\{tail}")
        } else if device.is_empty() && tail.is_empty() {
            ".".to_owned()
        } else {
            format!("{device}{tail}")
        }
    }

    /// Device, length of the root and whether the path is absolute.
    fn root(self, path: &Chars) -> (String, usize, bool) {
        if path.len() == 1 {
            let rooted = self.sep_at(path, 0);
            return (String::new(), usize::from(rooted), rooted);
        }
        if self.sep_at(path, 0) {
            if !self.sep_at(path, 1) {
                return (String::new(), 1, true);
            }
            return match self.share(path) {
                Some((first, second, end)) => {
                    let name = text(&path[2..first]);
                    if name == "." || name == "?" { (format!("\\\\{name}"), 4, true) } else { (format!("\\\\{name}\\{}", text(&path[second..end])), end, true) }
                }
                None => (String::new(), 0, true),
            };
        }
        if is_drive(path.first()) && path.get(1) == Some(&':') {
            let rooted = self.sep_at(path, 2);
            return (text(&path[..2]), if rooted { 3 } else { 2 }, rooted);
        }
        (String::new(), 0, false)
    }

    pub fn dirname(self, path: &str) -> String {
        let chars: Vec<char> = path.chars().collect();
        let len = chars.len();
        if len == 0 {
            return ".".to_owned();
        }
        let mut root = None;
        let mut offset = usize::from(!self.windows);
        if self.windows {
            if len == 1 {
                return if self.is_sep(chars[0]) { path } else { "." }.to_owned();
            }
            if self.is_sep(chars[0]) {
                (root, offset) = (Some(1), 1);
                if self.sep_at(&chars, 1)
                    && let Some((_, second, end)) = self.share(&chars)
                {
                    if end == len {
                        return path.to_owned();
                    }
                    if end != second {
                        (root, offset) = (Some(end + 1), end + 1);
                    }
                }
            } else if is_drive(chars.first()) && chars[1] == ':' {
                offset = if self.sep_at(&chars, 2) { 3 } else { 2 };
                root = Some(offset);
            }
        }
        let mut end = None;
        let mut matched = true;
        for index in (offset..len).rev() {
            if self.is_sep(chars[index]) {
                if !matched {
                    end = Some(index);
                    break;
                }
            } else {
                matched = false;
            }
        }
        if !self.windows {
            let rooted = chars[0] == '/';
            return match end {
                None => if rooted { "/" } else { "." }.to_owned(),
                Some(1) if rooted => "//".to_owned(),
                Some(end) => text(&chars[..end]),
            };
        }
        match end.or(root) {
            Some(end) => text(&chars[..end]),
            None => ".".to_owned(),
        }
    }

    /// Byte range of the last component.
    fn last(self, path: &str) -> (usize, usize) {
        let mut from = 0;
        if self.windows {
            let bytes = path.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                from = 2;
            }
        }
        let rest = path[from..].trim_end_matches(|ch| self.is_sep(ch));
        let start = rest.rfind(|ch| self.is_sep(ch)).map_or(0, |index| index + 1);
        (from + start, from + rest.len())
    }

    pub fn basename(self, path: &str) -> &str {
        let (start, end) = self.last(path);
        &path[start..end]
    }

    pub fn extname(self, path: &str) -> &str {
        let name = self.basename(path);
        match name.rfind('.') {
            None | Some(0) => "",
            Some(_) if name == ".." => "",
            Some(index) => &name[index..],
        }
    }

    pub fn relative(self, from: &str, to: &str) -> String {
        if from == to {
            return String::new();
        }
        let (from, to) = (self.resolve(&[from]), self.resolve(&[to]));
        let same = |a: &str, b: &str| if self.windows { a.to_lowercase() == b.to_lowercase() } else { a == b };
        if same(&from, &to) {
            return String::new();
        }
        let split = |path: &str| path.split(self.sep()).filter(|part| !part.is_empty()).map(str::to_owned).collect::<Vec<_>>();
        let (a, b) = (split(&from), split(&to));
        let shared = a.iter().zip(&b).take_while(|(x, y)| same(x, y)).count();
        if self.windows && shared == 0 {
            return to;
        }
        let mut out = vec![".."; a.len() - shared];
        out.extend(b[shared..].iter().map(String::as_str));
        out.join(&self.sep().to_string())
    }
}

/// `process.cwd()`
pub fn cwd() -> String {
    std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `pathToFileURL(path).href`
pub fn path_to_file_url(path: &str) -> String {
    let mut resolved = HOST.resolve(&[&cwd(), path]);
    let slash = |ch: char| ch == '/' || (cfg!(windows) && ch == '\\');
    if path.ends_with(slash) && !resolved.ends_with(slash) {
        resolved.push('/');
    }
    // A share is the host of its URL: `\\server\share\a` is `file://server/share/a`.
    let (prefix, rest) = match resolved.strip_prefix(r"\\") {
        Some(share) if cfg!(windows) => ("file://", share),
        _ => (if resolved.starts_with('/') { "file://" } else { "file:///" }, resolved.as_str()),
    };
    rest.bytes().fold(prefix.to_owned(), |mut url, byte| {
        match byte {
            b'\\' if cfg!(windows) => url.push('/'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => url.push(char::from(byte)),
            b'/' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b'-' | b'.' | b':' | b';' | b'=' | b'@' | b'_' => url.push(char::from(byte)),
            other => url.push_str(&format!("%{other:02X}")),
        }
        url
    })
}

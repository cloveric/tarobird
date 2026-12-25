//! What libuv decides before `CreateProcessW`: which file a name means and
//! which variables a child cannot do without. Pure, so it runs everywhere.
use crate::env::{Env, Platform};
use crate::executable_scan::Files;
use crate::paths::WIN32;

/// `CreateProcessW` would run batch files through `cmd.exe` with arguments it
/// cannot escape. Node refuses them; launchers go through `spawn_engine`.
pub(super) fn is_batch_file(file: &str) -> bool {
    let name = file.trim_end_matches([' ', '.']).to_lowercase();
    name.ends_with(".bat") || name.ends_with(".cmd")
}

/// `search_path`: the current directory of the child, then its `PATH`; only
/// `.com` and `.exe` are added to a name.
pub(super) fn find_program(files: &dyn Files, file: &str, cwd: &str, path: &str) -> Option<String> {
    let (dir, name) = match file.rfind(['\\', '/', ':']) {
        Some(at) => file.split_at(at + 1),
        None => ("", file),
    };
    if name.is_empty() || name == "." {
        return None;
    }
    let has_extension = name.find('.').is_some_and(|at| at + 1 < name.len());
    let in_dir = |dir: &str| {
        let base = WIN32.resolve(&[cwd, dir, name]);
        let exact = has_extension.then(|| base.clone());
        exact.into_iter().chain([format!("{base}.com"), format!("{base}.exe")]).find(|file| files.stat(file).is_some_and(|info| !info.is_dir))
    };
    if !dir.is_empty() {
        return in_dir(dir);
    }
    in_dir("").or_else(|| path.split(';').map(|dir| dir.trim_matches(['"', '\''])).filter(|dir| !dir.is_empty()).find_map(in_dir))
}

/// Variables Windows programs break without; libuv copies missing ones from
/// the parent.
const REQUIRED: [&str; 11] =
    ["HOMEDRIVE", "HOMEPATH", "LOGONSERVER", "PATH", "SYSTEMDRIVE", "SYSTEMROOT", "TEMP", "USERDOMAIN", "USERNAME", "USERPROFILE", "WINDIR"];

/// The environment block of a child: names differ in more than case, the
/// first in alphabetical order wins, required variables are present.
pub(super) fn environment(env: &Env, own: &Env) -> Vec<(String, String)> {
    let mut sorted: Vec<(&str, &str)> = env.iter().collect();
    sorted.sort_by(|a, b| tb_js::string::compare_code_units(a.0, b.0));
    let mut block: Vec<(String, String)> = Vec::new();
    let has = |block: &[(String, String)], name: &str| block.iter().any(|(key, _)| key.to_uppercase() == name);
    for (name, value) in sorted {
        if !name.is_empty() && !has(&block, &name.to_uppercase()) {
            block.push((name.to_owned(), value.to_owned()));
        }
    }
    for name in REQUIRED {
        if !has(&block, name)
            && let Some(value) = own.lookup(name, Platform::Win32)
        {
            block.push((name.to_owned(), value.to_owned()));
        }
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executable_scan::FileInfo;

    struct Listed(&'static [&'static str]);

    impl Files for Listed {
        fn runnable(&self, file: &str, _: Platform) -> bool {
            self.stat(file).is_some()
        }
        fn stat(&self, file: &str) -> Option<FileInfo> {
            let known = self.0.iter().any(|name| name.eq_ignore_ascii_case(file));
            known.then_some(FileInfo { is_file: true, is_dir: false, size: 1 })
        }
        fn read(&self, _: &str, _: usize) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn finds_programs_like_libuv() {
        let files = Listed(&[r"C:\bin\tool.exe", r"C:\bin\tool.com", r"C:\work\local.exe", r"C:\bin\odd.name", r"C:\b c\q.exe"]);
        let find = |file: &str| find_program(&files, file, r"C:\work", r#";C:\none;"C:\b c";C:\bin"#);
        assert_eq!(find("tool").as_deref(), Some(r"C:\bin\tool.com"));
        assert_eq!(find("tool.exe").as_deref(), Some(r"C:\bin\tool.exe"));
        assert_eq!(find("local").as_deref(), Some(r"C:\work\local.exe"));
        assert_eq!(find(r"..\bin\odd.name").as_deref(), Some(r"C:\bin\odd.name"));
        assert_eq!(find("q").as_deref(), Some(r"C:\b c\q.exe"));
        assert_eq!(find("missing"), None);
        assert_eq!(find(r"C:\bin\"), None);
    }

    #[test]
    fn refuses_batch_files_and_completes_the_environment() {
        assert!(is_batch_file("x.CMD") && is_batch_file("x.bat. ") && !is_batch_file("x.exe"));
        let own = Env::from_iter([("Path", "P"), ("SystemRoot", "R"), ("SECRET", "s")]);
        let env = Env::from_iter([("path", "low"), ("PATH", "up"), ("B", "2"), ("A", "1")]);
        let expected = [("A", "1"), ("B", "2"), ("PATH", "up"), ("SYSTEMROOT", "R")];
        assert_eq!(environment(&env, &own), expected.map(|(name, value)| (name.to_owned(), value.to_owned())));
    }
}

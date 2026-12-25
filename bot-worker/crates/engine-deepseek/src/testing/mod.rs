//! Helpers shared by this crate's tests. Synthetic data in fresh temporary
//! directories only.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tb_js::hash;

pub mod harness;

pub fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

/// The same with a clock that only moves when nothing else can run.
pub fn run_paused<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

pub struct TempRoot(PathBuf);

impl TempRoot {
    pub fn new(name: &str) -> Self {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-deepseek-{name}-{}", hash::uuid()));
        std::fs::create_dir_all(&root).unwrap();
        Self(tb_js::path::plain(root))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// Writes a file, making its directories.
pub fn put(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

pub fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

pub fn names(path: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(path).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

pub fn gone(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err()
}

pub fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).unwrap().is_symlink()
}

pub fn mode(path: &Path) -> u32 {
    crate::disk::lstat(&text(path)).unwrap().mode & 0o777
}

/// Every entry under a tree, without following links, with content identity for files.
pub fn tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for name in names(dir) {
            let full = dir.join(name);
            let info = std::fs::symlink_metadata(&full).unwrap();
            let key = text(full.strip_prefix(root).unwrap());
            if info.is_symlink() {
                out.insert(key, format!("link:{}", std::fs::read_link(&full).unwrap().display()));
            } else if info.is_dir() {
                out.insert(key, "dir".to_owned());
                walk(root, &full, out);
            } else {
                #[cfg(unix)]
                let inode = std::os::unix::fs::MetadataExt::ino(&info);
                #[cfg(not(unix))]
                let inode = 0;
                let time = crate::disk::lstat(&text(&full)).unwrap().mtime_ms;
                out.insert(key, format!("file:{}:{inode}:{time}", hash::sha256_hex(std::fs::read(&full).unwrap())));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

//! Shared by the unit tests.
use std::future::Future;

use tb_js::json::{self, Value, ValueExt};

/// Runs a test on one thread, like the worker.
pub fn local<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

/// A new private directory, removed when dropped.
pub struct Temp(String);

impl Temp {
    pub fn new() -> Self {
        let path = std::fs::canonicalize(std::env::temp_dir()).map(tb_js::path::plain).unwrap().join(format!("tb-runtime-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.to_string_lossy().into_owned())
    }
    pub fn path(&self) -> &str {
        &self.0
    }
    pub fn join(&self, name: &str) -> String {
        tb_js::path::join(&[&self.0, name])
    }
    pub fn write(&self, name: &str, data: impl AsRef<[u8]>) -> String {
        let path = self.join(name);
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        path
    }
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.join(name)).unwrap_or_default()
    }
}

/// The place of the files in a recorded case.
const ROOT: &str = "<ROOT>";

/// Cases of the original, from `vectors/rtparts.ts`. `RTPARTS_JSON` names
/// another record, for a longer run.
pub fn recorded(part: &str) -> Vec<Value> {
    let file = std::env::var("RTPARTS_JSON").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/rtparts.json").to_owned());
    let cases = json::parse(&std::fs::read_to_string(file).unwrap()).unwrap().arr_prop(part).unwrap().to_vec();
    assert!(!cases.is_empty());
    cases
}

impl Temp {
    /// The files, folders and links of a recorded case.
    pub fn of(case: &Value) -> Self {
        let root = Self::new();
        for folder in case.arr_prop("dirs").into_iter().flatten() {
            std::fs::create_dir_all(root.join(folder.as_str().unwrap())).unwrap();
        }
        for (name, text) in case.obj_prop("files").into_iter().flatten() {
            root.write(name, text.as_str().unwrap().replace(ROOT, root.path()));
        }
        #[cfg(unix)]
        for (name, target) in case.obj_prop("links").into_iter().flatten() {
            let link = root.join(name);
            std::fs::create_dir_all(std::path::Path::new(&link).parent().unwrap()).unwrap();
            let _ = std::os::unix::fs::symlink(root.join(target.as_str().unwrap()), link);
        }
        root
    }

    /// JSON text without the name of this folder.
    pub fn masked(&self, value: &Value) -> String {
        json::stringify(value).replace(self.path(), ROOT)
    }
}

/// Compares two JSON texts and shows where they part.
#[track_caller]
pub fn assert_same(what: impl std::fmt::Display, port: &str, original: &str) {
    if port != original {
        let common = port.char_indices().zip(original.chars()).find(|((_, a), b)| a != b).map_or(port.len().min(original.len()), |((at, _), _)| at);
        let part = |text: &str| {
            let from = (0..=common.saturating_sub(120).min(text.len())).rev().find(|at| text.is_char_boundary(*at)).unwrap_or(0);
            text[from..].chars().take(400).collect::<String>()
        };
        panic!("{what}\n  port     …{}\n  original …{}", part(port), part(original));
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

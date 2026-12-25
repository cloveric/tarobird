//! Tests of the commands, and the replay of what the TypeScript answered.
mod bg;
mod goal_races;
mod goal_vectors;
mod parse_vectors;
mod rest;
mod restart;
mod run_vectors;
mod scripted;

use std::future::Future;

use tb_js::Value;

/// Shows the first few differences and how many there are.
fn same<T: PartialEq + std::fmt::Debug>(name: &str, rows: impl IntoIterator<Item = (String, T, T)>) {
    let mut total = 0;
    let wrong: Vec<_> = rows.into_iter().inspect(|_| total += 1).filter(|(_, got, want)| got != want).collect();
    assert!(total > 0, "{name}: nothing recorded");
    assert!(wrong.is_empty(), "{name}: {} of {total} differ (input, Rust, TypeScript): {:#?}", wrong.len(), &wrong[..wrong.len().min(8)]);
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// Runs a test the way the worker runs: one thread with a local task set.
fn local<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

/// A state folder that goes with the test.
struct TempDir(String);

impl TempDir {
    fn new() -> Self {
        // macOS keeps its temporary folder behind a symlink.
        let root = std::fs::canonicalize(tb_js::path::tmp()).map(tb_js::path::plain).unwrap().to_string_lossy().into_owned();
        // Always 120 characters, as in the recorder: audit lines count the characters of a reply.
        let path = format!("{:x<120}", tb_js::path::join(&[&root, &format!("commands-{}-", tb_js::hash::uuid())]));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &str {
        &self.0
    }

    fn join(&self, name: &str) -> String {
        tb_js::path::join(&[&self.0, name])
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

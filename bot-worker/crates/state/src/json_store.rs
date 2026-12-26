//! One JSON state file: read, validated, and replaced atomically.
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tb_js::fs::{Flag, is_missing};
use tb_js::json::{ValueExt, number_text, safe_integer};
use tb_js::z::Schema;
use tb_js::{JsError, Promise, Res, Value, bail};

use crate::files::{self, join};
use crate::schema_version::{CURRENT_SCHEMA_VERSION, with_schema_version};
use crate::state_permissions::{STATE_DIR_MODE, STATE_FILE_MODE, ensure_state_dir_permissions};

/// One repair sweep per directory per process: `ensure_state_dir_permissions`
/// walks the directory, so running it on every write would be wasteful, while
/// running it once catches directories an older build created 0755 before this
/// process starts writing tokens and sessions into them.
async fn ensure_state_directory(directory: &str) -> Res {
    thread_local!(static ENSURED: RefCell<HashSet<String>> = RefCell::default());
    files::mkdirp(directory, STATE_DIR_MODE).await?;
    if ENSURED.with_borrow_mut(|ensured| ensured.insert(directory.to_owned())) {
        ensure_state_dir_permissions(directory).await;
    }
    Ok(())
}

type Parser<T> = Box<dyn Fn(Value) -> Res<T>>;

struct Inner<T> {
    file_path: String,
    parser: Parser<T>,
    legacy_file_paths: Vec<String>,
}

/// Cheap to clone; clones are the same store.
pub struct JsonStore<T>(Rc<Inner<T>>);

impl<T> Clone for JsonStore<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl JsonStore<Value> {
    /// Without a parser.
    pub fn untyped(file_path: impl Into<String>) -> Self {
        Self::new(file_path, Ok)
    }
}

impl<T: 'static> JsonStore<T> {
    pub fn new(file_path: impl Into<String>, parser: impl Fn(Value) -> Res<T> + 'static) -> Self {
        Self::with_legacy(file_path, parser, Vec::new())
    }

    /// `legacy_file_paths` are read, in order, when the file does not exist.
    pub fn with_legacy(file_path: impl Into<String>, parser: impl Fn(Value) -> Res<T> + 'static, legacy_file_paths: Vec<String>) -> Self {
        Self(Rc::new(Inner { file_path: file_path.into(), parser: Box::new(parser), legacy_file_paths }))
    }

    pub fn file_path(&self) -> &str {
        &self.0.file_path
    }

    pub async fn read(&self, default: T) -> Res<T> {
        let mut contents = None;
        for candidate in std::iter::once(&self.0.file_path).chain(&self.0.legacy_file_paths) {
            match files::read_text(candidate).await {
                Ok(text) => {
                    contents = Some(text);
                    break;
                }
                Err(error) if is_missing(&error) => {}
                Err(error) => return Err(error),
            }
        }
        let Some(contents) = contents else { return Ok(default) };
        let parsed = tb_js::json::parse(&contents)?;
        // Schema compatibility check: reject newer versions (downgrade would corrupt).
        if let Some(version) = parsed.f64_prop("schemaVersion")
            && version > CURRENT_SCHEMA_VERSION as f64
        {
            bail!(
                "State file {} has schema version {}, but this bridge supports up to {CURRENT_SCHEMA_VERSION}. Upgrade the bridge.",
                tb_js::path::basename(&self.0.file_path),
                number_text(version)
            );
        }
        (self.0.parser)(parsed)
    }

    /// Replaces the file. The work starts now and finishes even when the
    /// returned promise is dropped, so no temporary file is left behind.
    pub fn write(&self, value: &T) -> Promise<()>
    where
        T: Serialize,
    {
        self.write_if(value, || Ok(()))
    }

    /// A caller may still withdraw while the temporary file is being written.
    /// Check immediately before submitting the atomic replacement.
    pub(crate) fn write_if(&self, value: &T, before_rename: impl FnOnce() -> Res + 'static) -> Promise<()>
    where
        T: Serialize,
    {
        // Attach the current schema version on write so future loads can detect
        // incompatibility without every caller remembering to add it.
        let versioned = match serde_json::to_value(value) {
            Ok(Value::Object(state)) => Value::Object(with_schema_version(state)),
            Ok(other) => other,
            Err(error) => return Promise::rejected(JsError::new(error.to_string())),
        };
        let text = tb_js::json::stringify_pretty(&versioned);
        let path = self.0.file_path.clone();
        Promise::start(async move { replace(&path, text, before_rename).await })
    }

    /// Moves an unreadable file aside. `None` when there is no file.
    pub async fn quarantine_current_file(&self, reason: &str) -> Res<Option<String>> {
        let directory = tb_js::path::dirname(&self.0.file_path);
        ensure_state_directory(&directory).await?;
        let name = tb_js::path::basename(&self.0.file_path);
        let target = join(&directory, &format!("{name}.{reason}.{}.bak", tb_js::hash::uuid()));
        match files::rename(&self.0.file_path, &target).await {
            Ok(()) => Ok(Some(target)),
            Err(error) if is_missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// The struct behind a value its schema has already accepted. JavaScript has
/// one number type, so `3.0` in a file is an integer.
pub(crate) fn typed<T: DeserializeOwned>(mut value: Value) -> Option<T> {
    fn integers(value: &mut Value) {
        match value {
            Value::Number(number) if number.is_f64() => {
                if let Some(integer) = safe_integer(value) {
                    *value = integer.into();
                }
            }
            Value::Array(items) => items.iter_mut().for_each(integers),
            Value::Object(map) => map.values_mut().for_each(integers),
            _ => {}
        }
    }
    integers(&mut value);
    serde_json::from_value(value).ok()
}

/// A parser that applies `schema` and fails with `message`.
pub(crate) fn validated<T: DeserializeOwned>(schema: fn() -> Schema, message: &'static str) -> impl Fn(Value) -> Res<T> {
    move |value| schema().ok(&value).and_then(typed).ok_or_else(|| JsError::new(message))
}

async fn replace(path: &str, text: String, before_rename: impl FnOnce() -> Res) -> Res {
    let directory = tb_js::path::dirname(path);
    ensure_state_directory(&directory).await?;
    let temporary = join(&directory, &format!("{}.{}.tmp", tb_js::path::basename(path), tb_js::hash::uuid()));
    let written = async {
        files::write(&temporary, text, STATE_FILE_MODE, Flag::Replace).await?;
        files::sync_file(&temporary).await?;
        before_rename()?;
        files::rename(&temporary, path).await
    };
    if let Err(error) = written.await {
        let _ = files::unlink(&temporary).await;
        return Err(error);
    }
    files::sync_dir(&directory).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{Op, faults};
    use crate::testing::{list, local, temp};
    use tb_js::json;

    #[test]
    fn writes_versioned_text_and_leaves_other_temporary_files_alone() {
        local(async {
            let root = temp("store");
            let path = root.join("state/session.json");
            let store = JsonStore::untyped(&path);
            store.write(&json!({ "chats": [] })).await.unwrap();
            std::fs::write(format!("{path}.tmp"), "stale-temp-file").unwrap();
            store.write(&json!({ "chats": [{ "id": 1.0, "text": "\u{7f}\u{2028}é\n" }] })).await.unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(text, "{\n  \"chats\": [\n    {\n      \"id\": 1,\n      \"text\": \"\u{7f}\u{2028}é\\n\"\n    }\n  ],\n  \"schemaVersion\": 2\n}");
            assert_eq!(list(&root.join("state")), ["session.json", "session.json.tmp"]);
            store.write(&json!({ "schemaVersion": 0, "chats": [] })).await.unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\n  \"schemaVersion\": 2,\n  \"chats\": []\n}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = |path: &str| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!((mode(&root.join("state")), mode(&path)), (0o700, 0o600));
            }
        });
    }

    #[test]
    fn reads_legacy_paths_and_rejects_newer_versions() {
        local(async {
            let root = temp("store-read");
            let store = JsonStore::with_legacy(root.join("a.json"), Ok, vec![root.join("b.json"), root.join("c.json")]);
            assert_eq!(store.read(json!("default")).await.unwrap(), "default");
            std::fs::write(root.join("c.json"), r#"{"from":"c"}"#).unwrap();
            assert_eq!(store.read(Value::Null).await.unwrap(), json!({ "from": "c" }));
            std::fs::write(root.join("a.json"), r#"{"schemaVersion":3}"#).unwrap();
            let error = store.read(Value::Null).await.unwrap_err();
            assert_eq!(error.message(), "State file a.json has schema version 3, but this bridge supports up to 2. Upgrade the bridge.");
            std::fs::write(root.join("a.json"), "{bad").unwrap();
            assert!(store.read(Value::Null).await.unwrap_err().is("SyntaxError"));
            let moved = store.quarantine_current_file("unreadable").await.unwrap().unwrap();
            assert!(moved.starts_with(&root.join("a.json.unreadable.")) && moved.ends_with(".bak"));
            assert_eq!(store.quarantine_current_file("corrupt").await.unwrap(), None);
        });
    }

    #[test]
    fn syncs_the_temporary_file_and_its_directory_in_order() {
        local(async {
            let root = temp("store-sync");
            let steps = Rc::new(RefCell::new(Vec::new()));
            let seen = steps.clone();
            let _hook = faults::install(move |op, path| {
                seen.borrow_mut().push((op, path.to_owned()));
                None
            });
            JsonStore::untyped(root.join("session.json")).write(&json!({ "chats": [] })).await.unwrap();
            let steps = steps.borrow();
            let order: Vec<Op> = steps.iter().map(|(op, _)| *op).collect();
            assert_eq!(order, [Op::Mkdir, Op::Open, Op::Write, Op::Sync, Op::Rename, Op::Sync]);
            assert!(steps[3].1.ends_with(".tmp") && steps[5].1 == root.path());
        });
    }

    #[test]
    fn degrades_when_the_directory_cannot_be_synced_and_cleans_up_after_a_failure() {
        local(async {
            let root = temp("store-fail");
            let store = JsonStore::untyped(root.join("session.json"));
            let directory = root.path().to_owned();
            let hook = faults::install(move |op, path| match op {
                Op::Sync if path == directory => faults::fail(JsError::new("directory sync unsupported").with_code("EPERM")),
                _ => None,
            });
            store.write(&json!({ "chats": [] })).await.unwrap();
            drop(hook);
            let _hook = faults::install(|op, _| (op == Op::Rename).then(|| faults::fail(JsError::new("denied").with_code("EACCES"))).flatten());
            assert!(store.write(&json!({ "chats": [1] })).await.unwrap_err().has_code("EACCES"));
            assert_eq!(list(root.path()), ["session.json"]);
            assert!(std::fs::read_to_string(root.join("session.json")).unwrap().contains("\"chats\": []"));
        });
    }

    #[test]
    fn keeps_the_previous_text_when_the_disk_cannot_be_flushed() {
        local(async {
            let root = temp("store-flush");
            let file = root.join("identity.json");
            std::fs::write(&file, r#"{"publicKey":"keep"}"#).unwrap();
            let _hook = faults::install(|op, _| (op == Op::Sync).then(|| faults::fail(JsError::new("disk flush failed").with_code("EIO"))).flatten());
            assert!(JsonStore::untyped(&file).write(&json!({ "publicKey": "replacement" })).await.unwrap_err().has_code("EIO"));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), r#"{"publicKey":"keep"}"#);
            assert_eq!(list(root.path()), ["identity.json"]);
        });
    }

    #[test]
    fn never_falls_back_to_stale_state_when_the_current_file_is_unusable() {
        local(async {
            for kind in ["broken", "newer", "unreadable"] {
                let root = temp("store-stale");
                let (current, old) = (root.join("current.json"), root.join("old.json"));
                std::fs::write(&old, r#"{"authorized":true}"#).unwrap();
                match kind {
                    "unreadable" => std::fs::create_dir(&current).unwrap(),
                    "broken" => std::fs::write(&current, "{").unwrap(),
                    _ => std::fs::write(&current, r#"{"schemaVersion":999999}"#).unwrap(),
                }
                assert!(JsonStore::with_legacy(&current, Ok, vec![old]).read(json!({ "authorized": false })).await.is_err(), "{kind}");
            }
        });
    }
}

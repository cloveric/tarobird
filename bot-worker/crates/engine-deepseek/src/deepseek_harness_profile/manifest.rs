//! The list of what the mirror created. The TypeScript worker reads and
//! compares the same file, so its text must stay byte for byte the same.
use std::collections::HashMap;

use tb_js::json::{Map, Value, ValueExt, parse, stringify};
use tb_js::string::locale_compare;
use tb_js::{json, obj, object_order};

use super::mirror::{MIRROR_MANIFEST, MIRROR_STAGING, remove_link};
use crate::disk::{self, Disk, Done, Fault};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MirrorRecord {
    Dir,
    /// A file below the profile root keeps the source's size and time and its own
    /// time, so an unchanged package is not copied again on the next start.
    File {
        size: Option<f64>,
        mtime_ms: Option<f64>,
        private_mtime_ms: Option<f64>,
    },
    Link,
}

impl MirrorRecord {
    pub const PLAIN_FILE: Self = Self::File { size: None, mtime_ms: None, private_mtime_ms: None };

    fn to_value(self) -> Value {
        match self {
            Self::Dir => json!({ "kind": "dir" }),
            Self::Link => json!({ "kind": "link" }),
            Self::File { size, mtime_ms, private_mtime_ms } => {
                obj! { "kind": "file", "size" ?: size, "mtimeMs" ?: mtime_ms, "privateMtimeMs" ?: private_mtime_ms }
            }
        }
    }

    fn from_value(value: &Value) -> Option<Self> {
        match value.str_prop("kind")? {
            "dir" => Some(Self::Dir),
            "link" => Some(Self::Link),
            "file" => {
                Some(Self::File { size: value.f64_prop("size"), mtime_ms: value.f64_prop("mtimeMs"), private_mtime_ms: value.f64_prop("privateMtimeMs") })
            }
            _ => None,
        }
    }
}

pub type Entries = HashMap<String, MirrorRecord>;

pub fn is_mirror_own_name(name: &str) -> bool {
    name == MIRROR_MANIFEST || name == MIRROR_STAGING
}

/// Only a plain path below the private profile may be named by the manifest.
fn is_mirror_path(rel: &str) -> bool {
    let mut segments = rel.split('/');
    !segments.next().is_some_and(is_mirror_own_name)
        && rel.split('/').all(|segment| !matches!(segment, "" | "." | "..") && !segment.contains(['\\', '\0', ':']))
}

/// A missing or unreadable manifest records nothing, so nothing is removed on its word.
pub fn read_mirror_manifest(manifest_path: &str) -> Entries {
    let parsed = disk::read(manifest_path).ok().and_then(|bytes| parse(&String::from_utf8_lossy(&bytes)).ok()).unwrap_or(Value::Null);
    let entries = parsed.obj_prop("entries").filter(|_| parsed.f64_prop("version") == Some(1.0));
    let usable = entries.into_iter().flatten().filter(|(rel, _)| is_mirror_path(rel));
    usable.filter_map(|(rel, value)| Some((rel.clone(), MirrorRecord::from_value(value)?))).collect()
}

/// Written only when it changed, so an unchanged profile is left byte for byte as it was.
pub fn write_mirror_manifest(disk: &dyn Disk, manifest_path: &str, entries: &Entries) -> Done {
    let mut sorted: Vec<_> = entries.iter().map(|(rel, record)| (rel.as_str(), record)).collect();
    sorted.sort_by(|(a, _), (b, _)| locale_compare(a, b));
    object_order::sort(&mut sorted);
    let sorted: Map<String, Value> = sorted.into_iter().map(|(rel, record)| (rel.to_owned(), record.to_value())).collect();
    // A profile that never had anything mirrored gets no manifest either.
    let empty = sorted.is_empty();
    let contents = format!("{}\n", stringify(&json!({ "version": 1, "entries": sorted })));
    let info = disk::lstat_optional(manifest_path)?;
    match info {
        None if empty => return Ok(()),
        Some(info) if info.is_file && disk::read(manifest_path)? == contents.as_bytes() => return Ok(()),
        Some(info) if info.is_link => remove_link(disk, manifest_path)?,
        Some(info) if info.is_dir => return Err(Fault::new(format!("DeepSeek Harness profile manifest path is a directory: {manifest_path}"))),
        _ => {}
    }
    disk::write_private_file_atomically(manifest_path, contents.as_bytes())
}

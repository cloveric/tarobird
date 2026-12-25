//! The private directory of a catalog read: a temporary one, or the one this
//! Host keeps so that an unchanged profile is not copied again.
use std::cell::Cell;
use std::io::Read;
use std::rc::Rc;

use tb_config::deepseek_config_source::{DeepSeekConfigSource, deep_seek_desktop_source_error};
use tb_engine_kit::file_times::FileTimes;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::{JsError, Res, Value, fs, hash, json, path, re};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use super::is_there;
use super::read::Reading;
use crate::deepseek_harness_profile::{
    DEEPSEEK_HARNESS_PROFILE, PrepareDeepSeekHarnessPrivateProfileOptions, prepare_deep_seek_harness_private_profile, sync_deep_seek_harness_profile_root_files,
};
use crate::disk::{self, Done, Fault, Info, Stamp};

pub(super) const CONFIG_FILES: [&str; 4] = ["cordis.patch.yml", "settings.yaml", ".env", CREDENTIALS];
/// Written last, removed as soon as the read's child has exited.
const CREDENTIALS: &str = ".credentials.yaml";
const MIRROR_MARK: &str = ".tarobird-catalog-mirror.json";
const TEMPORARY_PREFIX: &str = "tarobird-dsh-catalog-";
/// A temporary home this old is no read's any more: the longest read ends within seconds.
const ABANDONED_TEMPORARY_MS: f64 = 60.0 * 60_000.0;
const CONFIG_LIMIT: u64 = 2 * 1024 * 1024;

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Done<T> + Send + 'static) -> Res<T> {
    let done = tb_js::blocking(work).await?;
    done.map_err(JsError::from)
}

pub(super) fn config_signature(home: &str, name: &str) -> Done<Value> {
    match FileTimes::stat(&path::join(&[home, name])) {
        Ok(times) => Ok(json!([name, times.size, times.mtime_ms(), times.ctime_ms(), times.ino])),
        Err(error) if error.has_code("ENOENT") => Ok(json!([name, null])),
        Err(error) => Err(error.into()),
    }
}

/// A file can grow after stat; cap the actual read and reject a changing copy.
pub async fn read_deep_seek_catalog_config(file: &str) -> Res<Vec<u8>> {
    let file = file.to_owned();
    blocking(move || read_config(&file, || {})).await
}

pub(super) fn read_config(file: &str, before_read: impl FnOnce()) -> Done<Vec<u8>> {
    let failed = |error: std::io::Error| Fault::from(tb_js::fs::io_error(&error, "open", Some(std::path::Path::new(file))));
    let unstable = || Fault::new("catalog_config_unavailable");
    let mut handle = disk::open_to_read(file).map_err(failed)?;
    let before = Stamp::of(&handle).map_err(failed)?;
    if !before.is_file || before.size > CONFIG_LIMIT {
        return Err(unstable());
    }
    before_read();
    let mut bytes = Vec::with_capacity(before.size as usize + 1);
    (&mut handle).take(CONFIG_LIMIT + 1).read_to_end(&mut bytes).map_err(failed)?;
    if bytes.len() as u64 != before.size || Stamp::of(&handle).map_err(failed)? != before {
        return Err(unstable());
    }
    Ok(bytes)
}

/// `rm(path, { force: true })`
async fn remove_file(file: &str) -> Res {
    fs::optional(fs::unlink(file).await).map(|_| ())
}

/// Whether the shared home has any profile.
async fn has_profiles(shared_home: &str) -> Res<bool> {
    fs::optional(fs::stat(path::join(&[shared_home, "profiles"])).await).map(|info| info.is_some())
}

async fn mirror(shared_home: &str, private_home: &str, source: DeepSeekConfigSource) -> Res {
    prepare_deep_seek_harness_private_profile(PrepareDeepSeekHarnessPrivateProfileOptions {
        shared_home: shared_home.to_owned(),
        source: Some(source),
        private_home: private_home.to_owned(),
        on_diagnostic: None,
    })
    .await
    .map(|_| ())
}

/// The original layout: a new temporary home per read, removed afterwards.
pub(super) async fn temporary_read(reading: &Rc<Reading>) -> Res {
    let root = fs::mkdtemp(path::join(&[&path::tmp(), TEMPORARY_PREFIX])).await?;
    let done = read_in_temporary_home(reading, &root).await;
    let _ = reading.stop().await;
    let _ = fs::rm_all_retry(&root, 4, 100).await;
    done
}

async fn read_in_temporary_home(reading: &Rc<Reading>, root: &str) -> Res {
    let read = &reading.read;
    let home = path::join(&[root, "home"]);
    let workspace = read.cwd.clone().unwrap_or_else(|| path::join(&[root, "workspace"]));
    fs::mkdir_all(&home, Some(0o700)).await?;
    if read.cwd.is_none() {
        fs::mkdir(&workspace, Some(0o700)).await?;
    }
    if has_profiles(&read.shared_home).await? || read.source == DeepSeekConfigSource::Desktop {
        mirror(&read.shared_home, &home, read.source).await?;
    } else {
        fs::mkdir_all(path::join(&[&home, "profiles", "web"]), Some(0o700)).await?;
    }
    copy_config_files(&read.shared_home, &home).await?;
    reading.throw_if_late()?;
    reading.query(&home, &workspace).await
}

/// One persistent private home for every catalog read of this Host, one read
/// at a time across processes. The profile mirror is incremental, and skipped
/// entirely while the shared profile's packages are unchanged: then only its
/// few root files are compared and copied, a fixed amount of work however large
/// the shared packages are. A copy that outlives its read's deadline keeps
/// going, so the next read finds it done. Credentials are copied for the read
/// and removed as soon as its child has exited; a read interrupted by the Host
/// exiting leaves them only in this owner-only directory, replaced next time.
pub(super) async fn persistent_read(reading: &Rc<Reading>, catalog_home: &str) -> Res {
    sweep_abandoned_temporary_homes();
    fs::mkdir_all(catalog_home, Some(0o700)).await?;
    let (reading, home) = (reading.clone(), path::join(&[catalog_home, "home"]));
    let workspace = reading.read.cwd.clone();
    let own_workspace = path::join(&[catalog_home, "workspace"]);
    let options = FileMutexOptions {
        signal: Some(reading.abort.signal()),
        wait_timeout_ms: Some((reading.read.preparation_deadline - super::now()).max(1) as f64),
        ..FileMutexOptions::default()
    };
    let work = move || async move {
        let done = async {
            let read = &reading.read;
            ensure_directory(&home).await?;
            // What an interrupted read left goes before this one starts.
            scrub_catalog_home(&home).await?;
            if workspace.is_none() {
                ensure_directory(&own_workspace).await?;
            }
            mirror_profile(&read.shared_home, &home, read.source).await?;
            copy_config_files(&read.shared_home, &home).await?;
            reading.throw_if_late()?;
            reading.query(&home, workspace.as_deref().unwrap_or(&own_workspace)).await
        }
        .await;
        let _ = reading.stop().await;
        let _ = scrub_catalog_home(&home).await;
        done
    };
    with_file_mutex(&path::join(&[catalog_home, "catalog"]), work, options).await
}

/// Keep only the package mirror between reads: credentials, configuration,
/// native state dsh wrote (imported settings, storages) and the profile's root
/// files are removed; the next read copies what it needs again. A directory
/// linked into the profile's root is part of the mirror: only a full mirror
/// recreates it, and a Windows junction may refuse a plain unlink.
async fn scrub_catalog_home(home: &str) -> Res {
    remove_file(&path::join(&[home, CREDENTIALS])).await?;
    for name in fs::names(home).await.unwrap_or_default() {
        if name != "profiles" && name != MIRROR_MARK {
            fs::rm_all_retry(path::join(&[home, &name]), 2, 100).await?;
        }
    }
    let profile = path::join(&[home, "profiles", DEEPSEEK_HARNESS_PROFILE]);
    for entry in fs::read_dir(&profile).await.unwrap_or_default() {
        if entry.name != ".tarobird-profile-mirror.json" && !entry.is_dir && !entry.is_symlink {
            remove_file(&path::join(&[&profile, &entry.name])).await?;
        }
    }
    Ok(())
}

async fn ensure_directory(directory: &str) -> Res {
    if fs::lstat(directory).await.is_ok_and(|info| !info.is_dir) {
        remove_file(directory).await?;
    }
    fs::mkdir_all(directory, Some(0o700)).await
}

/// Mirror the shared profile into `home`, or only its root files when its packages have not changed since the last
/// complete mirror.
async fn mirror_profile(shared_home: &str, home: &str, source: DeepSeekConfigSource) -> Res {
    let mark = path::join(&[home, MIRROR_MARK]);
    if !has_profiles(shared_home).await? {
        if source == DeepSeekConfigSource::Desktop {
            return Err(deep_seek_desktop_source_error());
        }
        // A mirror of another DeepSeek home (DSH_HOME moved) would still load its plugins here. It is emptied
        // the way a full mirror removes what it made (recorded entries only, a link as a link), against an
        // empty profile; the mark goes once that is done.
        if is_there(&mark).await {
            let empty = path::join(&[&path::dirname(home), "empty-home"]);
            fs::mkdir_all(path::join(&[&empty, "profiles"]), Some(0o700)).await?;
            mirror(&empty, home, DeepSeekConfigSource::Web).await?;
            remove_file(&mark).await?;
        }
        return fs::mkdir_all(path::join(&[home, "profiles", DEEPSEEK_HARNESS_PROFILE]), Some(0o700)).await;
    }
    let signature = shared_packages_signature(shared_home, source).await?;
    let previous = fs::read_text(&mark).await.and_then(|text| parse(&text)).ok();
    if previous.is_some_and(|previous| previous.str_prop("signature") == Some(&signature)) {
        return sync_deep_seek_harness_profile_root_files(shared_home, home, Some(source)).await;
    }
    remove_file(&mark).await?;
    mirror(shared_home, home, source).await?;
    // Signed before the mirror began: a change made meanwhile is mirrored next time.
    fs::write(&mark, stringify(&json!({ "signature": signature })), Some(0o600), fs::Flag::Replace).await
}

/// What changes when a package is added, removed, updated or relinked in the
/// shared profile: its root entry names, each root directory, each installed
/// package directory and its manifest, and the package managers' own records.
/// One stat per package, not per file. Root file contents are compared on every read instead.
pub async fn shared_packages_signature(shared_home: &str, source: DeepSeekConfigSource) -> Res<String> {
    let profile = path::join(&[shared_home, "profiles", source.as_str()]);
    blocking(move || Ok(packages_signature(&profile))).await
}

fn packages_signature(profile: &str) -> String {
    let sign = |parts: &[&str]| -> (Value, Value) {
        let Some(times) = FileTimes::read(&path::join(parts)) else { return (Value::Null, Value::Null) };
        let kind = if times.is_dir { "d" } else { "f" };
        (json!(kind), json!([kind, times.size, times.mtime_ms(), times.ctime_ms()]))
    };
    let names = |directory: &str| disk::names(directory).unwrap_or_default();
    let mut parts = Vec::new();
    for name in names(profile) {
        let (kind, info) = sign(&[profile, &name]);
        // Root files are compared by content on every read; only the set of names matters here.
        let whole = kind == "d" || re!(r"^(package(-lock)?\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml|yarn\.lock)$").test(&name);
        parts.push(json!([name, if whole { info } else { kind }]));
    }
    let modules = path::join(&[profile, "node_modules"]);
    for file in [".package-lock.json", ".modules.yaml", ".yarn-state.yml"] {
        parts.push(json!([file, sign(&[&modules, file]).1]));
    }
    for name in names(&modules) {
        if name.starts_with('.') {
            continue;
        }
        let mut packages = vec![name.clone()];
        if name.starts_with('@') {
            packages = names(&path::join(&[&modules, &name])).iter().map(|child| format!("{name}/{child}")).collect();
            parts.push(json!([name, sign(&[&modules, &name]).1]));
        }
        for package in packages {
            parts.push(json!([package, sign(&[&modules, &package]).1, sign(&[&modules, &package, "package.json"]).1]));
        }
    }
    hash::sha256_hex(stringify(&parts))
}

/// Shared configuration as of this read; a file the shared home no longer has is removed too.
async fn copy_config_files(shared_home: &str, home: &str) -> Res {
    // Credentials last, so a failure before them leaves none behind.
    for name in CONFIG_FILES {
        let target = path::join(&[home, name]);
        let Some(bytes) = fs::optional(read_deep_seek_catalog_config(&path::join(&[shared_home, name])).await)? else {
            remove_file(&target).await?;
            continue;
        };
        // Renamed over its target, so an existing entry is replaced, never written through.
        let staged = format!("{target}.{}.{}.tmp", std::process::id(), tb_js::time::now_ms());
        let written = async {
            fs::write(&staged, bytes, Some(0o600), fs::Flag::CreateNew).await?;
            fs::rename(&staged, &target).await
        }
        .await;
        if written.is_err() {
            let _ = remove_file(&staged).await;
        }
        written?;
    }
    Ok(())
}

thread_local!(pub(super) static SWEPT: Cell<bool> = const { Cell::new(false) });

/// Earlier versions read in temporary homes and leave one, with a credentials copy, when their process is killed mid-read.
fn sweep_abandoned_temporary_homes() {
    if SWEPT.replace(true) {
        return;
    }
    let directory = path::tmp();
    tokio::task::spawn_blocking(move || remove_abandoned_homes(&directory));
}

pub(super) fn remove_abandoned_homes(directory: &str) {
    for name in disk::names(directory).unwrap_or_default() {
        if !name.starts_with(TEMPORARY_PREFIX) {
            continue;
        }
        let entry = path::join(&[directory, &name]);
        let Ok(info) = std::fs::symlink_metadata(&entry) else { continue };
        let age = tb_js::time::now_ms() as f64 - Info::of(&info).mtime_ms;
        if age >= ABANDONED_TEMPORARY_MS && fs::is_own_directory(&entry) {
            let _ = disk::remove_tree(&entry);
        }
    }
}

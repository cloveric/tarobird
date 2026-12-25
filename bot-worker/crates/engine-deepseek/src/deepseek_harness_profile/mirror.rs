//! The mirror itself, as synchronous work on a blocking thread.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

use tb_config::deepseek_config_source::DeepSeekConfigSource;
use tb_js::path::{SEP, dirname, join, relative, resolve};
use tb_js::re;
use tb_js::string::locale_compare;

use super::manifest::{Entries, MirrorRecord, is_mirror_own_name, read_mirror_manifest, write_mirror_manifest};
use super::{DEEPSEEK_HARNESS_PROFILE, PreparedDeepSeekHarnessPrivateProfile};
use crate::disk::{self, Disk, Done, Fault, Info, LinkKind};

/// The dsh 0.1.5 link backend's projection, which current dsh deletes on start.
const LEGACY_LINK_PROJECTION_DIR: &str = ".dsh-module-fallback";
const PACKAGE_DIRECTORY: &str = "node_modules";
/// Lists what this module created in the private profile. Nothing else is ever removed, except bare links.
pub const MIRROR_MANIFEST: &str = ".tarobird-profile-mirror.json";
/// Where a file is written in full before it replaces its target.
pub const MIRROR_STAGING: &str = ".tarobird-profile-mirror.tmp";
/// Files copied or checked at once.
const MIRROR_CONCURRENCY: usize = 8;

/// dsh rewrites the profile root on every boot and keeps its write locks and
/// atomic-write temp files beside their targets. They belong to the process
/// using this directory, so they are neither mirrored nor removed.
fn is_dsh_owned_entry(name: &str) -> bool {
    re!(r"^cordis\.yml$|\.lock(?:\.takeover-[0-9a-f]+)?$|\.tmp$|^lock$").test(name)
}

pub enum Stop {
    Fault(Fault),
    DesktopSource,
}

impl From<Fault> for Stop {
    fn from(fault: Fault) -> Self {
        Self::Fault(fault)
    }
}

/// Diagnostics, at most one per path. The event loop passes them on.
#[derive(Default)]
pub struct Reports(Mutex<(HashSet<String>, Vec<String>)>);

impl Reports {
    fn diagnose(&self, message: &str, target: &str) {
        let mut reports = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if reports.0.insert(target.to_owned()) {
            reports.1.push(format!("{message}: {target}"));
        }
    }

    pub fn into_messages(self) -> Vec<String> {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner).1
    }
}

enum PlanKind {
    Dir,
    File { source: String, size: u64, mtime_ms: f64, mode: u32, top: bool },
    Link { source: String, target: String, directory: bool },
}

struct PlanItem {
    rel: String,
    kind: PlanKind,
}

/// A mirrored shared directory, by real path, and the private directory that stands for it.
struct MirrorRoot {
    real: String,
    private: String,
}

fn prepared(profile_dir: String) -> PreparedDeepSeekHarnessPrivateProfile {
    PreparedDeepSeekHarnessPrivateProfile { patch_path: join(&[&profile_dir, "cordis.patch.yml"]), profile_dir }
}

pub fn sync_root_files(
    disk: &dyn Disk,
    shared_home: &str,
    source: Option<DeepSeekConfigSource>,
    private_home: &str,
) -> Done<PreparedDeepSeekHarnessPrivateProfile> {
    let shared_profile = join(&[shared_home, "profiles", source.map_or(DEEPSEEK_HARNESS_PROFILE, DeepSeekConfigSource::as_str)]);
    let private_profiles = join(&[private_home, "profiles"]);
    let profile_dir = join(&[&private_profiles, DEEPSEEK_HARNESS_PROFILE]);
    ensure_private_directory(disk, &private_profiles)?;
    ensure_private_directory(disk, &profile_dir)?;
    let mut tree = PrivateProfileTree::new(disk, &profile_dir);
    tree.clear_staging()?;
    let reports = Reports::default();
    for name in disk::names(&shared_profile)? {
        if is_dsh_owned_entry(&name) || name == LEGACY_LINK_PROJECTION_DIR || is_mirror_own_name(&name) {
            continue;
        }
        let source = join(&[&shared_profile, &name]);
        let Some(info) = disk::stat(&source).ok().filter(|info| info.is_file) else { continue };
        let file = FileItem { source: &source, size: info.size, mtime_ms: info.mtime_ms, mode: 0o600, top: true };
        mirror_file(&tree, &file, &join(&[&profile_dir, &name]), Some(MirrorRecord::PLAIN_FILE), &reports)?;
    }
    tree.clear_staging()?;
    Ok(prepared(profile_dir))
}

pub fn mirror_shared_profile(
    disk: &dyn Disk,
    shared_home: &str,
    source: Option<DeepSeekConfigSource>,
    private_home: &str,
    reports: &Reports,
) -> Result<PreparedDeepSeekHarnessPrivateProfile, Stop> {
    let shared_profiles = join(&[shared_home, "profiles"]);
    let missing = || Fault::new(format!("DeepSeek Harness shared dir is missing: {shared_profiles}"));
    match disk::stat(&shared_profiles) {
        Ok(info) if info.is_dir => {}
        Err(error) if !error.is(&["ENOENT"]) => return Err(error.into()),
        _ => return Err(missing().into()),
    }

    let private_profiles = join(&[private_home, "profiles"]);
    let profile_dir = join(&[&private_profiles, DEEPSEEK_HARNESS_PROFILE]);
    ensure_private_directory(disk, &private_profiles)?;
    ensure_private_directory(disk, &profile_dir)?;

    let mut tree = PrivateProfileTree::new(disk, &profile_dir);
    tree.clear_staging()?;

    let shared_profile = join(&[&shared_profiles, source.map_or(DEEPSEEK_HARNESS_PROFILE, DeepSeekConfigSource::as_str)]);
    // A shared home without this profile leaves the private one for dsh to
    // initialize; the next start adopts the shared profile once it exists.
    let shared_profile_exists = disk::stat(&shared_profile).is_ok_and(|info| info.is_dir);
    if source == Some(DeepSeekConfigSource::Desktop) && !shared_profile_exists {
        return Err(Stop::DesktopSource);
    }
    let plan = if shared_profile_exists { plan_profile_mirror(&shared_profile, &profile_dir)? } else { Vec::new() };
    let planned: HashSet<&str> = plan.iter().map(|item| item.rel.as_str()).collect();
    let manifest_path = join(&[&profile_dir, MIRROR_MANIFEST]);
    let previous = read_mirror_manifest(&manifest_path);

    // Record the entries about to be created before creating them, so a start
    // that fails halfway still leaves them known to the next one.
    let mut intent = previous.clone();
    for item in &plan {
        intent.entry(item.rel.clone()).or_insert(match item.kind {
            PlanKind::Dir => MirrorRecord::Dir,
            PlanKind::File { .. } => MirrorRecord::PLAIN_FILE,
            PlanKind::Link { .. } => MirrorRecord::Link,
        });
    }
    write_mirror_manifest(disk, &manifest_path, &intent)?;

    // Entries an earlier start created and the shared profile no longer has,
    // children before their directories. They go first, so a path that turned
    // from a directory into a file is free again.
    let mut stale: Vec<_> = previous.iter().filter(|(rel, _)| !planned.contains(rel.as_str())).collect();
    let depth = |rel: &str| rel.split('/').count();
    stale.sort_by(|(a, _), (b, _)| depth(b).cmp(&depth(a)).then_with(|| locale_compare(b, a)));
    for (rel, record) in stale {
        let target = tree.path(rel);
        // Below a link, or below a directory that is gone, nothing is this Bot's.
        if !tree.holds(&dirname(&target))? {
            continue;
        }
        remove_owned_entry(disk, &target, *record, reports)?;
        tree.held.remove(&target);
    }
    tree.held.clear();

    // Directories first, in order, so every file and link below finds its parent;
    // those then go a few at a time, which is what a large plugin tree needs.
    let mut next = Entries::new();
    for item in plan.iter().filter(|item| matches!(item.kind, PlanKind::Dir)) {
        let target = tree.path_in_held_directory(&item.rel)?;
        ensure_mirror_directory(disk, &target)?;
        tree.held.insert(target, true);
        next.insert(item.rel.clone(), MirrorRecord::Dir);
    }
    // Which directories are real is settled now, so the helpers only read it.
    let mut contents = Vec::new();
    for item in plan.iter().filter(|item| !matches!(item.kind, PlanKind::Dir)) {
        contents.push((item, tree.path_in_held_directory(&item.rel)));
    }
    let failure = for_each_limited(&contents, &mut next, |(item, target)| {
        let (target, previous) = (target.clone()?, previous.get(&item.rel).copied());
        match &item.kind {
            PlanKind::Dir => Ok(None),
            PlanKind::File { source, size, mtime_ms, mode, top } => {
                let file = FileItem { source, size: *size, mtime_ms: *mtime_ms, mode: *mode, top: *top };
                mirror_file(&tree, &file, &target, previous, reports)
            }
            PlanKind::Link { source, target: link, directory } => {
                mirror_link(&tree, &LinkItem { source, target: link, directory: *directory }, &target, previous, reports)
            }
        }
        .map(|record| record.map(|record| (item.rel.clone(), record)))
    });
    if let Err(error) = failure {
        // Record the files that did arrive, so the next start does not copy them again.
        intent.extend(next);
        let _ = write_mirror_manifest(disk, &manifest_path, &intent);
        return Err(error.into());
    }

    // Entries no start recorded: a link is removed (it holds no data and may be
    // left from the earlier link layout); anything else is kept and reported.
    for name in disk::names(&profile_dir)? {
        if planned.contains(name.as_str()) || is_mirror_own_name(&name) || name == LEGACY_LINK_PROJECTION_DIR || is_dsh_owned_entry(&name) {
            continue;
        }
        let target = join(&[&profile_dir, &name]);
        match disk::lstat_optional(&target)? {
            Some(info) if info.is_link => remove_link(disk, &target)?,
            Some(_) if shared_profile_exists => reports.diagnose("DeepSeek Harness kept an unexpected private profile entry", &target),
            _ => {}
        }
    }
    if planned.contains(PACKAGE_DIRECTORY) {
        sweep_unrecorded_packages(disk, &join(&[&profile_dir, PACKAGE_DIRECTORY]), PACKAGE_DIRECTORY, &planned, reports)?;
    }

    write_mirror_manifest(disk, &manifest_path, &next)?;
    tree.clear_staging()?;
    Ok(prepared(profile_dir))
}

/// The Bot's private profile directory. A path counts as inside it only when
/// every directory on the way is a real one, so no change can reach through a
/// link into the shared home or anywhere else.
struct PrivateProfileTree<'a> {
    disk: &'a dyn Disk,
    root: String,
    held: HashMap<String, bool>,
    staging: OnceLock<Done<String>>,
    staged: AtomicUsize,
}

impl<'a> PrivateProfileTree<'a> {
    fn new(disk: &'a dyn Disk, root: &str) -> Self {
        Self { disk, root: root.to_owned(), held: HashMap::new(), staging: OnceLock::new(), staged: AtomicUsize::new(0) }
    }

    fn path(&self, rel: &str) -> String {
        let mut parts = vec![self.root.as_str()];
        parts.extend(rel.split('/'));
        join(&parts)
    }

    /// Whether `directory` is the profile itself or a real directory below it reached through real directories only.
    fn holds(&mut self, directory: &str) -> Done<bool> {
        if directory == self.root {
            return Ok(true);
        }
        if !directory.strip_prefix(&self.root).is_some_and(|rest| rest.starts_with(SEP)) {
            return Ok(false);
        }
        if let Some(known) = self.held.get(directory) {
            return Ok(*known);
        }
        // The parent is checked first, so this lstat reads the entry itself.
        let held = self.holds(&dirname(directory))? && disk::lstat_optional(directory)?.is_some_and(|info| info.is_dir);
        self.held.insert(directory.to_owned(), held);
        Ok(held)
    }

    /// The private path of a planned entry, refused unless its directory is held.
    fn path_in_held_directory(&mut self, rel: &str) -> Done<String> {
        let target = self.path(rel);
        if !self.holds(&dirname(&target))? {
            return Err(Fault::new(format!("DeepSeek Harness private profile path is not inside a private directory: {target}")));
        }
        Ok(target)
    }

    /// A fresh private path to write a whole file to before renaming it over its target.
    fn stage(&self) -> Done<String> {
        let directory = self.staging.get_or_init(|| {
            let directory = join(&[&self.root, MIRROR_STAGING]);
            ensure_mirror_directory(self.disk, &directory).map(|()| directory)
        });
        let number = self.staged.fetch_add(1, Relaxed);
        directory.clone().map(|directory| join(&[&directory, &format!("{number}.tmp")]))
    }

    /// Remove the staging directory and what an interrupted start left in it.
    fn clear_staging(&mut self) -> Done {
        self.staging = OnceLock::new();
        let directory = join(&[&self.root, MIRROR_STAGING]);
        let Some(info) = disk::lstat_optional(&directory)? else { return Ok(()) };
        if info.is_link {
            return remove_link(self.disk, &directory);
        }
        if !info.is_dir {
            return self.disk.unlink(&directory);
        }
        for name in disk::names(&directory)? {
            let entry = join(&[&directory, &name]);
            match disk::lstat_optional(&entry)? {
                Some(info) if info.is_link => remove_link(self.disk, &entry)?,
                Some(info) if info.is_file => self.disk.unlink(&entry)?,
                _ => {}
            }
        }
        match self.disk.rmdir(&directory) {
            Err(error) if !error.is(&["ENOTEMPTY", "EEXIST", "ENOENT"]) => Err(error),
            _ => Ok(()),
        }
    }
}

/// Everything the shared profile holds, parents before children, without touching the private profile.
fn plan_profile_mirror(shared_profile: &str, profile_dir: &str) -> Done<Vec<PlanItem>> {
    let mut plan = Vec::new();
    let mut roots = vec![MirrorRoot { real: disk::realpath(shared_profile)?, private: profile_dir.to_owned() }];
    for name in disk::names(shared_profile)? {
        if is_dsh_owned_entry(&name) || name == LEGACY_LINK_PROJECTION_DIR || is_mirror_own_name(&name) {
            continue;
        }
        let source = join(&[shared_profile, &name]);
        let Ok(info) = disk::stat(&source) else { continue };
        if info.is_file {
            // A linked profile file is read through its link; the copy is private.
            plan.push(PlanItem { rel: name, kind: PlanKind::File { source, size: info.size, mtime_ms: info.mtime_ms, mode: 0o600, top: true } });
            continue;
        }
        if !info.is_dir {
            continue;
        }
        if disk::lstat(&source)?.is_link {
            if name != PACKAGE_DIRECTORY {
                plan_link(source, name, &roots, &mut plan);
                continue;
            }
            // A relocated package directory is still this profile's own.
            roots.push(MirrorRoot { real: disk::realpath(&source)?, private: join(&[profile_dir, &name]) });
        }
        plan.push(PlanItem { rel: name.clone(), kind: PlanKind::Dir });
        plan_directory(&source, &name, &roots, &mut plan)?;
    }
    Ok(plan)
}

fn plan_directory(source_dir: &str, rel_dir: &str, roots: &[MirrorRoot], plan: &mut Vec<PlanItem>) -> Done {
    for name in disk::names(source_dir)? {
        let source = join(&[source_dir, &name]);
        let rel = format!("{rel_dir}/{name}");
        // lstat, not the directory entry type: Windows lists every reparse point as a link.
        let Some(info) = disk::lstat_optional(&source)? else { continue };
        if info.is_link {
            plan_link(source, rel, roots, plan);
        } else if info.is_dir {
            plan.push(PlanItem { rel: rel.clone(), kind: PlanKind::Dir });
            plan_directory(&source, &rel, roots, plan)?;
        } else if info.is_file {
            let mode = (info.mode & 0o700) | 0o600;
            plan.push(PlanItem { rel, kind: PlanKind::File { source, size: info.size, mtime_ms: info.mtime_ms, mode, top: false } });
        }
    }
    Ok(())
}

/// A link that stays inside a mirrored directory points to the private copy of
/// its target; one that leaves it keeps pointing at the shared entry. A dangling
/// link is skipped: Node cannot load through it either.
fn plan_link(source: String, rel: String, roots: &[MirrorRoot], plan: &mut Vec<PlanItem>) {
    let Ok(real) = disk::realpath(&source) else { return };
    let Some(info) = disk::stat(&source).ok().filter(|info| info.is_dir || info.is_file) else { return };
    let inside = |root: &&MirrorRoot| real == root.real || real.strip_prefix(&root.real).is_some_and(|rest| rest.starts_with(SEP));
    let target = match roots.iter().find(inside) {
        Some(root) => join(&[&root.private, &relative(&root.real, &real)]),
        None => source.clone(),
    };
    plan.push(PlanItem { rel, kind: PlanKind::Link { source, target, directory: info.is_dir } });
}

/// Runs `task` over `items`, a few at a time. The first failure stops new work
/// and is returned once the rest settle; records that did arrive are kept.
fn for_each_limited<T: Sync>(items: &[T], records: &mut Entries, task: impl Fn(&T) -> Done<Option<(String, MirrorRecord)>> + Sync) -> Done {
    let index = AtomicUsize::new(0);
    let failure: OnceLock<Fault> = OnceLock::new();
    let worker = || {
        let mut done = Vec::new();
        while failure.get().is_none() {
            let Some(item) = items.get(index.fetch_add(1, Relaxed)) else { break };
            match task(item) {
                Ok(record) => done.extend(record),
                Err(error) => drop(failure.set(error)),
            }
        }
        done
    };
    std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..MIRROR_CONCURRENCY.min(items.len())).map(|_| scope.spawn(worker)).collect();
        records.extend(worker());
        for helper in helpers {
            records.extend(helper.join().unwrap_or_default());
        }
    });
    failure.into_inner().map_or(Ok(()), Err)
}

fn ensure_private_directory(disk: &dyn Disk, target: &str) -> Done {
    ensure_mirror_directory(disk, target)?;
    let _ = disk::chmod(target, 0o700);
    Ok(())
}

fn ensure_mirror_directory(disk: &dyn Disk, target: &str) -> Done {
    match disk::lstat_optional(target)? {
        Some(info) if info.is_dir => return Ok(()),
        // An existing Bot's `profiles` link (a junction on Windows) or an earlier
        // package link: remove the link only, never anything it points to.
        Some(info) if info.is_link => remove_link(disk, target)?,
        Some(_) => disk.unlink(target)?,
        None => {}
    }
    if let Err(error) = disk::mkdir(target, 0o700) {
        // Another start of the same Bot may have created it meanwhile.
        if !error.is(&["EEXIST"]) || !disk::lstat(target)?.is_dir {
            return Err(error);
        }
    }
    let _ = disk::chmod(target, 0o700);
    Ok(())
}

struct FileItem<'a> {
    source: &'a str,
    size: u64,
    mtime_ms: f64,
    mode: u32,
    top: bool,
}

struct LinkItem<'a> {
    source: &'a str,
    target: &'a str,
    directory: bool,
}

fn mirror_file(tree: &PrivateProfileTree, item: &FileItem, target: &str, previous: Option<MirrorRecord>, reports: &Reports) -> Done<Option<MirrorRecord>> {
    let info = lstat_without_owned_directory(tree.disk, target, previous)?;
    match info {
        Some(info) if info.is_dir => {
            reports.diagnose("DeepSeek Harness kept an unexpected private directory instead of copying a shared file", target);
            // Still the directory an earlier start created: keep its record, so it goes once it is empty.
            return Ok(previous.filter(|record| *record == MirrorRecord::Dir));
        }
        Some(info) if info.is_file => {
            if item.top {
                // dsh rewrites these few small files, so compare what they contain.
                if disk::read(item.source)? == disk::read(target)? {
                    let _ = disk::chmod(target, item.mode);
                    return Ok(Some(MirrorRecord::PLAIN_FILE));
                }
            } else if let Some(MirrorRecord::File { size, mtime_ms, private_mtime_ms }) = previous
                && size == Some(item.size as f64)
                && mtime_ms == Some(item.mtime_ms)
                && info.size == item.size
                && private_mtime_ms == Some(info.mtime_ms)
            {
                return Ok(previous);
            }
        }
        // A link is replaced, never written through.
        Some(info) if info.is_link => remove_link(tree.disk, target)?,
        Some(_) => tree.disk.unlink(target)?,
        None => {}
    }
    replace_with_copy(tree, item.source, target, item.mode)?;
    if item.top {
        return Ok(Some(MirrorRecord::PLAIN_FILE));
    }
    let private_mtime_ms = Some(disk::lstat(target)?.mtime_ms);
    Ok(Some(MirrorRecord::File { size: Some(item.size as f64), mtime_ms: Some(item.mtime_ms), private_mtime_ms }))
}

fn mirror_link(tree: &PrivateProfileTree, item: &LinkItem, target: &str, previous: Option<MirrorRecord>, reports: &Reports) -> Done<Option<MirrorRecord>> {
    let disk = tree.disk;
    let info = lstat_without_owned_directory(disk, target, previous)?;
    if let Some(info) = info {
        if info.is_link {
            if resolve(&[&dirname(target), &disk::readlink(target)?]) == item.target {
                return Ok(Some(MirrorRecord::Link));
            }
            remove_link(disk, target)?;
        } else if info.is_dir {
            reports.diagnose("DeepSeek Harness kept an unexpected private directory instead of linking the shared one", target);
            return Ok(previous.filter(|record| *record == MirrorRecord::Dir));
        }
    }
    // A whole file where a file link belongs stays until its replacement is complete.
    let replaces_file = info.is_some_and(|info| info.is_file) && !item.directory;
    if info.is_some_and(|info| !info.is_link) && !replaces_file {
        disk.unlink(target)?;
    }
    let kind = match (item.directory, disk.is_windows()) {
        (true, true) => LinkKind::Junction,
        (true, false) => LinkKind::Dir,
        (false, _) => LinkKind::File,
    };
    let linked = if replaces_file { replace_with_link(tree, item.target, target) } else { disk.symlink(item.target, target, kind) };
    match linked {
        Ok(()) => Ok(Some(MirrorRecord::Link)),
        // Windows needs a privilege for file links; a private copy loads the same.
        Err(error) if !item.directory && disk.is_windows() && error.is(&["EPERM"]) => {
            replace_with_copy(tree, item.source, target, 0o600)?;
            Ok(Some(MirrorRecord::PLAIN_FILE))
        }
        Err(error) => Err(error),
    }
}

/// Copy `source` to a private staging file, then rename it over `target`. The
/// target keeps what it held until the copy is complete, so a failed or
/// interrupted start leaves the old file, never a missing or partial one.
fn replace_with_copy(tree: &PrivateProfileTree, source: &str, target: &str, mode: u32) -> Done {
    let staged = tree.stage()?;
    let replaced = (|| {
        tree.disk.copy(source, &staged)?;
        let _ = disk::chmod(&staged, mode);
        let Err(error) = disk::rename(&staged, target) else { return Ok(()) };
        // Windows does not rename over a read-only file.
        if !tree.disk.is_windows() || !error.is(&["EPERM"]) || !disk::lstat_optional(target)?.is_some_and(|info| info.is_file) {
            return Err(error);
        }
        disk::chmod(target, 0o600)?;
        disk::rename(&staged, target)
    })();
    if replaced.is_err() {
        disk::remove_file_quietly(&staged);
    }
    replaced
}

/// Create a file link in staging, then rename it over the file at `target`.
fn replace_with_link(tree: &PrivateProfileTree, link_target: &str, target: &str) -> Done {
    let staged = tree.stage()?;
    let replaced = tree.disk.symlink(link_target, &staged, LinkKind::File).and_then(|()| disk::rename(&staged, target));
    if replaced.is_err() {
        disk::remove_file_quietly(&staged);
    }
    replaced
}

/// Remove one entry an earlier start recorded; a directory only once it is empty.
fn remove_owned_entry(disk: &dyn Disk, target: &str, record: MirrorRecord, reports: &Reports) -> Done {
    let Some(info) = disk::lstat_optional(target)? else { return Ok(()) };
    if info.is_link {
        return remove_link(disk, target);
    }
    match (info.is_dir, record == MirrorRecord::Dir) {
        (true, true) => remove_empty_directory(disk, target, reports),
        (false, false) => disk.unlink(target),
        _ => {
            reports.diagnose("DeepSeek Harness kept an unexpected private profile entry", target);
            Ok(())
        }
    }
}

/// Package entries and `@scope` children no start recorded, such as the links of the earlier layout.
fn sweep_unrecorded_packages(disk: &dyn Disk, directory: &str, rel_dir: &str, planned: &HashSet<&str>, reports: &Reports) -> Done {
    for name in disk::names(directory)? {
        let rel = format!("{rel_dir}/{name}");
        let target = join(&[directory, &name]);
        let Some(info) = disk::lstat_optional(&target)? else { continue };
        let known = planned.contains(rel.as_str());
        if info.is_link {
            if !known {
                remove_link(disk, &target)?;
            }
        } else if info.is_dir && name.starts_with('@') && rel_dir == PACKAGE_DIRECTORY {
            sweep_unrecorded_packages(disk, &target, &rel, planned, reports)?;
            if !known {
                remove_empty_directory(disk, &target, reports)?;
            }
        } else if !known {
            reports.diagnose("DeepSeek Harness kept an unexpected private package entry", &target);
        }
    }
    Ok(())
}

fn remove_empty_directory(disk: &dyn Disk, target: &str, reports: &Reports) -> Done {
    match disk.rmdir(target) {
        Err(error) if error.is(&["ENOTEMPTY", "EEXIST"]) => {
            reports.diagnose("DeepSeek Harness kept a non-empty private directory", target);
            Ok(())
        }
        done => done,
    }
}

/// Remove a symlink or Windows junction without touching its target.
pub fn remove_link(disk: &dyn Disk, target: &str) -> Done {
    match disk.unlink(target) {
        // A directory junction is removed with rmdir, which never recurses.
        Err(error) if disk.is_windows() && error.is(&["EPERM", "EISDIR"]) => disk.rmdir(target),
        done => done,
    }
}

/// The entry at a path that must now hold a file or link. A directory an earlier
/// start created there has already lost its recorded children; once empty it is
/// removed, and one that still holds something is returned and kept.
fn lstat_without_owned_directory(disk: &dyn Disk, target: &str, previous: Option<MirrorRecord>) -> Done<Option<Info>> {
    let info = disk::lstat_optional(target)?;
    if !info.is_some_and(|info| info.is_dir) || previous != Some(MirrorRecord::Dir) {
        return Ok(info);
    }
    match disk.rmdir(target) {
        Ok(()) => Ok(None),
        Err(error) if error.is(&["ENOTEMPTY", "EEXIST"]) => Ok(info),
        Err(error) => Err(error),
    }
}

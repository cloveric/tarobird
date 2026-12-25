//! `tests/deepseek-harness-profile.test.ts`. The parts that go through
//! `prepareDeepSeekHarnessHome` are checked with the host module's own home.
#![cfg(unix)]
use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tb_js::json::parse;

use super::*;
use crate::disk::{self, Done, LinkKind};
use crate::testing::{TempRoot, gone, is_link, mode, names, put, read, run, text, tree};

const SHARED_PATCH: &str = "- id: agent-default-model\n  config:\n    provider: native-provider\n    model: native-model\n";
const MANIFEST: &str = ".tarobird-profile-mirror.json";
const STAGING: &str = ".tarobird-profile-mirror.tmp";

/// The real disk with the faults of a full one, or of Windows.
#[derive(Default)]
struct Faulty {
    windows: AtomicBool,
    link_types: Mutex<Vec<LinkKind>>,
    refuse_file_links: AtomicBool,
    copy_fails: Mutex<HashSet<String>>,
    copy_fails_once: Mutex<HashSet<String>>,
    unlink_refused: Mutex<HashSet<String>>,
    rmdirs: Mutex<Vec<String>>,
}

impl Disk for Faulty {
    fn is_windows(&self) -> bool {
        self.windows.load(SeqCst)
    }
    fn symlink(&self, target: &str, path: &str, kind: LinkKind) -> Done {
        self.link_types.lock().unwrap().push(kind);
        if self.refuse_file_links.load(SeqCst) && kind == LinkKind::File {
            return Err(Fault::coded("EPERM", format!("EPERM: operation not permitted, symlink '{target}' -> '{path}'")));
        }
        RealDisk.symlink(target, path, kind)
    }
    /// A copy that dies halfway: part of the destination is written, then it fails.
    fn copy(&self, source: &str, target: &str) -> Done {
        if self.copy_fails_once.lock().unwrap().remove(source) || self.copy_fails.lock().unwrap().contains(source) {
            std::fs::write(target, "partial").unwrap();
            return Err(Fault::coded("EIO", format!("EIO: i/o error, copyfile '{source}' -> '{target}'")));
        }
        RealDisk.copy(source, target)
    }
    fn unlink(&self, path: &str) -> Done {
        if self.unlink_refused.lock().unwrap().contains(path) {
            return Err(Fault::coded("EPERM", format!("EPERM: operation not permitted, unlink '{path}'")));
        }
        RealDisk.unlink(path)
    }
    fn rmdir(&self, path: &str) -> Done {
        self.rmdirs.lock().unwrap().push(path.to_owned());
        if self.unlink_refused.lock().unwrap().remove(path) { RealDisk.unlink(path) } else { RealDisk.rmdir(path) }
    }
}

struct Fixture {
    root: TempRoot,
    shared_home: PathBuf,
    shared_profile: PathBuf,
    private_home: PathBuf,
    private_profile: PathBuf,
    linked_plugin: PathBuf,
    disk: Arc<Faulty>,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("profile");
        let shared_home = root.join("shared");
        let shared = shared_home.join("profiles/web");
        let linked_plugin = root.join("dev/linked-plugin");
        put(&shared.join("cordis.patch.yml"), SHARED_PATCH);
        put(&shared.join("package.json"), "{\"name\":\"dsh-profile-web\"}\n");
        put(&shared.join("pnpm-workspace.yaml"), "packages:\n  - .\n");
        put(&shared.join("cordis.yml"), "[]\n");
        put(&shared.join("package.json.lock"), "123\n");
        put(&shared.join("cordis.patch.yml.abc123.tmp"), "partial\n");
        put(&shared.join("extra-dir/local-plugin.js"), "export const local = true;\n");
        put(&shared.join("node_modules/.modules.yaml"), "hoisted\n");
        put(&shared.join("node_modules/plugin-a/package.json"), "{\"name\":\"plugin-a\"}\n");
        put(&shared.join("node_modules/plugin-a/index.js"), "export {};\n");
        put(&shared.join("node_modules/plugin-a/dist/tool.js"), "#!/usr/bin/env node\n");
        std::fs::set_permissions(shared.join("node_modules/plugin-a/dist/tool.js"), PermissionsExt::from_mode(0o755)).unwrap();
        put(&shared.join("node_modules/@scope/plugin-b/index.js"), "export {};\n");
        put(&linked_plugin.join("index.js"), "export const linked = true;\n");
        // A package the user linked from a development directory, and a link that stays inside the profile.
        symlink(&linked_plugin, shared.join("node_modules/linked-plugin")).unwrap();
        std::fs::create_dir(shared.join("node_modules/.bin")).unwrap();
        symlink("../plugin-a/dist/tool.js", shared.join("node_modules/.bin/tool")).unwrap();
        put(&shared_home.join("profiles/other/cordis.patch.yml"), "[]\n");
        let private_home = root.join("bot/dsh-home");
        std::fs::create_dir_all(&private_home).unwrap();
        Self {
            shared_home,
            shared_profile: shared,
            private_profile: private_home.join("profiles/web"),
            private_home,
            linked_plugin,
            disk: Arc::default(),
            root,
        }
    }

    fn shared_modules(&self) -> PathBuf {
        self.shared_profile.join("node_modules")
    }

    fn modules(&self) -> PathBuf {
        self.private_profile.join("node_modules")
    }

    fn options(&self) -> (PrepareDeepSeekHarnessPrivateProfileOptions, Rc<RefCell<Vec<String>>>) {
        let messages: Rc<RefCell<Vec<String>>> = Rc::default();
        let sink = messages.clone();
        let options = PrepareDeepSeekHarnessPrivateProfileOptions {
            shared_home: text(&self.shared_home),
            source: None,
            private_home: text(&self.private_home),
            on_diagnostic: Some(Rc::new(move |message| sink.borrow_mut().push(message.to_owned()))),
        };
        (options, messages)
    }

    async fn try_prepare(&self) -> Res<Vec<String>> {
        let (options, messages) = self.options();
        prepare_with(self.disk.clone(), options).await?;
        Ok(messages.take())
    }

    fn prepare(&self) -> Vec<String> {
        run(self.try_prepare()).unwrap()
    }

    fn fail(&self) -> JsError {
        run(self.try_prepare()).unwrap_err()
    }
}

fn outside_bot(mut tree: BTreeMap<String, String>) -> BTreeMap<String, String> {
    tree.retain(|key, _| key != "bot" && !key.starts_with("bot/"));
    tree
}

/// dsh's writeFileAtomic: a sibling temp file renamed over the target.
fn dsh_save_default(patch: &std::path::Path, contents: &str) {
    let temporary = format!("{}.0123456789ab.tmp", text(patch));
    std::fs::write(&temporary, contents).unwrap();
    std::fs::rename(temporary, patch).unwrap();
}

fn move_time(path: &std::path::Path, seconds: u64) {
    std::fs::File::options().write(true).open(path).unwrap().set_modified(SystemTime::now() + Duration::from_secs(seconds)).unwrap();
}

#[test]
fn copies_the_profile_as_private_files_and_never_writes_the_shared_home() {
    let f = Fixture::new();
    let before = outside_bot(tree(f.root.path()));
    assert_eq!(f.prepare(), [""; 0]);

    assert_eq!(outside_bot(tree(f.root.path())), before);
    assert_eq!(names(&f.private_home.join("profiles")), ["web"]);
    assert_eq!((mode(&f.private_home.join("profiles")), mode(&f.private_profile)), (0o700, 0o700));
    for name in ["cordis.patch.yml", "package.json", "pnpm-workspace.yaml"] {
        assert_eq!(mode(&f.private_profile.join(name)), 0o600);
        assert_eq!(read(&f.private_profile.join(name)), read(&f.shared_profile.join(name)));
    }
    // dsh-owned boot, lock and temp files are not mirrored.
    for name in ["cordis.yml", "package.json.lock", "cordis.patch.yml.abc123.tmp"] {
        assert!(gone(&f.private_profile.join(name)), "{name}");
    }

    // Every package is a real private directory, so its modules lie below the Bot's own profile.
    let modules = f.modules();
    assert_eq!(names(&modules), [".bin", ".modules.yaml", "@scope", "linked-plugin", "plugin-a"]);
    for relative in ["", "plugin-a", "plugin-a/dist", "@scope", "@scope/plugin-b", ".bin"] {
        assert!(std::fs::symlink_metadata(modules.join(relative)).unwrap().is_dir());
    }
    for relative in [".modules.yaml", "plugin-a/package.json", "plugin-a/index.js", "plugin-a/dist/tool.js", "@scope/plugin-b/index.js"] {
        assert!(!is_link(&modules.join(relative)));
        assert_eq!(read(&modules.join(relative)), read(&f.shared_modules().join(relative)));
    }
    assert_eq!(mode(&modules.join("plugin-a/dist/tool.js")), 0o700);
    assert_eq!(mode(&modules.join("plugin-a/index.js")) & 0o077, 0);
    assert_eq!(read(&f.private_profile.join("extra-dir/local-plugin.js")), "export const local = true;\n");

    // A link inside the profile points into the private copy; a link that leaves it still does.
    assert_eq!(std::fs::read_link(modules.join(".bin/tool")).unwrap(), modules.join("plugin-a/dist/tool.js"));
    assert_eq!(std::fs::read_link(modules.join("linked-plugin")).unwrap(), f.shared_modules().join("linked-plugin"));
    assert_eq!(read(&modules.join("linked-plugin/index.js")), "export const linked = true;\n");
    assert_eq!(mode(&f.private_profile.join(MANIFEST)), 0o600);
    assert!(gone(&f.private_profile.join(STAGING)));
}

#[test]
fn a_saved_default_stays_private_and_is_refreshed_one_way() {
    let f = Fixture::new();
    f.prepare();
    let (private_patch, shared_patch) = (f.private_profile.join("cordis.patch.yml"), f.shared_profile.join("cordis.patch.yml"));
    let before = tree(&f.shared_home);
    // Same length as the shared value: only the contents tell them apart.
    dsh_save_default(&private_patch, &SHARED_PATCH.replace("native-model", "bot-model-xx"));
    f.prepare();
    assert_eq!(read(&private_patch), SHARED_PATCH);
    assert_eq!(tree(&f.shared_home), before);

    // The user changes the native default; the Bot adopts it at its next start.
    let native = SHARED_PATCH.replace("native-model", "native-model-2");
    std::fs::write(shared_patch, &native).unwrap();
    f.prepare();
    assert_eq!(read(&private_patch), native);
    // The quick refresh of a known profile does the same for its root files.
    dsh_save_default(&private_patch, "changed\n");
    run(sync_deep_seek_harness_profile_root_files(&text(&f.shared_home), &text(&f.private_home), None)).unwrap();
    assert_eq!(read(&private_patch), native);
}

#[test]
fn migrates_a_profiles_link_and_changes_nothing_on_the_second_start() {
    let f = Fixture::new();
    symlink(f.shared_home.join("profiles"), f.private_home.join("profiles")).unwrap();
    let before = tree(&f.shared_home);
    f.prepare();
    assert_eq!(tree(&f.shared_home), before);
    assert!(!is_link(&f.private_home.join("profiles")));
    assert_eq!(read(&f.private_profile.join("cordis.patch.yml")), SHARED_PATCH);

    // A second start changes nothing: no file is rewritten and no link recreated.
    let layout = tree(&f.private_home);
    f.disk.link_types.lock().unwrap().clear();
    f.prepare();
    assert_eq!(tree(&f.private_home), layout);
    assert_eq!(*f.disk.link_types.lock().unwrap(), []);
    assert_eq!(tree(&f.shared_home), before);
}

#[test]
fn removes_only_the_link_of_a_windows_profiles_junction() {
    let f = Fixture::new();
    let old_link = f.private_home.join("profiles");
    symlink(f.shared_home.join("profiles"), &old_link).unwrap();
    let before = tree(&f.shared_home);
    f.disk.windows.store(true, SeqCst);
    f.disk.unlink_refused.lock().unwrap().insert(text(&old_link));
    f.prepare();

    // rmdir removed the junction itself and, afterwards, only this start's own empty staging directory.
    assert_eq!(*f.disk.rmdirs.lock().unwrap(), [text(&old_link), text(&f.private_profile.join(STAGING))]);
    // Directory links are junctions on Windows; only the user's own linked package needs one.
    let mut types = f.disk.link_types.lock().unwrap().clone();
    types.sort_by_key(|kind| *kind as u8);
    assert_eq!(types, [LinkKind::File, LinkKind::Junction]);
    assert_eq!(tree(&f.shared_home), before);
    assert!(!is_link(&old_link) && !is_link(&f.modules().join("plugin-a")));
    assert!(f.private_profile.join("package.json").is_file());
}

#[test]
fn copies_a_linked_file_when_windows_refuses_file_links() {
    let f = Fixture::new();
    let before = tree(&f.shared_home);
    f.disk.windows.store(true, SeqCst);
    f.disk.refuse_file_links.store(true, SeqCst);
    f.prepare();
    f.prepare();
    let tool = f.modules().join(".bin/tool");
    assert!(!is_link(&tool));
    assert_eq!(read(&tool), "#!/usr/bin/env node\n");
    assert_eq!(tree(&f.shared_home), before);

    // The copy that stands in for the link stays whole when its refresh fails.
    f.disk.copy_fails_once.lock().unwrap().insert(text(&f.shared_modules().join(".bin/tool")));
    assert!(f.fail().has_code("EIO"));
    assert_eq!(read(&tool), "#!/usr/bin/env node\n");
    // A later start with file links available can atomically replace that copy.
    f.disk.windows.store(false, SeqCst);
    f.disk.refuse_file_links.store(false, SeqCst);
    assert_eq!(f.prepare(), [""; 0]);
    assert!(is_link(&tool));
    assert_eq!(read(&tool), "#!/usr/bin/env node\n");
}

#[test]
fn migrates_the_earlier_per_package_links_to_private_copies() {
    let f = Fixture::new();
    let (modules, shared) = (f.modules(), f.shared_modules());
    std::fs::create_dir_all(modules.join("@scope")).unwrap();
    std::fs::create_dir_all(modules.join("@gone")).unwrap();
    for (target, link) in [
        (shared.join("plugin-a"), modules.join("plugin-a")),
        (shared.join("@scope/plugin-b"), modules.join("@scope/plugin-b")),
        (shared.join(".bin"), modules.join(".bin")),
        (shared.join("removed-plugin"), modules.join("removed-plugin")),
        (shared.join("@gone/plugin"), modules.join("@gone/plugin")),
        (f.shared_profile.join("extra-dir"), f.private_profile.join("extra-dir")),
        (f.shared_profile.join("removed-dir"), f.private_profile.join("removed-dir")),
    ] {
        symlink(target, link).unwrap();
    }
    let before = tree(&f.shared_home);
    assert_eq!(f.prepare(), [""; 0]);
    assert_eq!(tree(&f.shared_home), before);
    assert_eq!(names(&modules), [".bin", ".modules.yaml", "@scope", "linked-plugin", "plugin-a"]);
    for relative in ["plugin-a", "@scope/plugin-b", ".bin", "../extra-dir"] {
        assert!(!is_link(&modules.join(relative)), "{relative}");
    }
    assert!(gone(&f.private_profile.join("removed-dir")));
}

#[test]
fn refreshes_changed_package_files_and_restores_a_private_edit() {
    let f = Fixture::new();
    f.prepare();
    let modules = f.modules();
    let untouched = tree(&modules)["@scope/plugin-b/index.js"].clone();
    // Same size, new time: the package was reinstalled.
    let shared_index = f.shared_modules().join("plugin-a/index.js");
    std::fs::write(&shared_index, "export []\n").unwrap();
    move_time(&shared_index, 5);
    // Something edited the Bot's own copy without changing its size.
    let private_tool = modules.join("plugin-a/dist/tool.js");
    std::fs::write(&private_tool, "#!/usr/bin/env bash\n").unwrap();
    move_time(&private_tool, 9);
    let before = tree(&f.shared_home);
    f.prepare();
    assert_eq!(read(&modules.join("plugin-a/index.js")), "export []\n");
    assert_eq!(read(&private_tool), "#!/usr/bin/env node\n");
    assert_eq!(tree(&modules)["@scope/plugin-b/index.js"], untouched);
    assert_eq!(tree(&f.shared_home), before);
}

#[test]
fn drops_what_the_shared_profile_lost_and_keeps_unexpected_private_data() {
    let f = Fixture::new();
    std::fs::write(f.shared_profile.join("pnpm-lock.yaml"), "lockfileVersion: 9\n").unwrap();
    f.prepare();
    let modules = f.modules();
    put(&modules.join("local-only/keep.txt"), "private\n");
    put(&modules.join("@scope/plugin-b/private-note.txt"), "private\n");
    put(&f.private_profile.join("cordis.yml"), "[]\n");
    put(&f.private_profile.join("runtime-state.json"), "{}\n");
    for directory in ["node_modules/plugin-a", "node_modules/@scope", "extra-dir"] {
        std::fs::remove_dir_all(f.shared_profile.join(directory)).unwrap();
    }
    for file in ["node_modules/.bin/tool", "node_modules/linked-plugin", "pnpm-lock.yaml"] {
        std::fs::remove_file(f.shared_profile.join(file)).unwrap();
    }
    let before = (tree(&f.shared_home), tree(&f.linked_plugin));
    let diagnostics = f.prepare();

    // The user's development directory behind the removed link is untouched.
    assert_eq!((tree(&f.shared_home), tree(&f.linked_plugin)), before);
    assert_eq!(names(&modules), [".bin", ".modules.yaml", "@scope", "local-only"]);
    assert_eq!(names(&modules.join(".bin")), [""; 0]);
    // What this Bot's profile gained on its own stays, and is reported.
    assert_eq!(names(&modules.join("@scope/plugin-b")), ["private-note.txt"]);
    assert_eq!(read(&modules.join("local-only/keep.txt")), "private\n");
    assert_eq!(read(&f.private_profile.join("runtime-state.json")), "{}\n");
    for kept in [modules.join("local-only"), modules.join("@scope/plugin-b"), f.private_profile.join("runtime-state.json")] {
        let ending = format!(": {}", text(&kept));
        assert_eq!(diagnostics.iter().filter(|line| line.ends_with(&ending)).count(), 1, "{ending}");
    }
    assert!(gone(&f.private_profile.join("pnpm-lock.yaml")) && gone(&f.private_profile.join("extra-dir")));
    // dsh's own boot file is left alone.
    assert_eq!(read(&f.private_profile.join("cordis.yml")), "[]\n");
}

#[test]
fn follows_a_path_that_turns_from_a_directory_into_a_file_and_back() {
    let f = Fixture::new();
    f.prepare();
    let (shared_dist, private_dist) = (f.shared_modules().join("plugin-a/dist"), f.modules().join("plugin-a/dist"));
    std::fs::remove_file(f.shared_modules().join(".bin/tool")).unwrap();
    std::fs::remove_dir_all(&shared_dist).unwrap();
    std::fs::write(&shared_dist, "export const bundled = true;\n").unwrap();
    assert_eq!(f.prepare(), [""; 0]);
    assert_eq!(read(&private_dist), "export const bundled = true;\n");

    std::fs::remove_file(&shared_dist).unwrap();
    put(&shared_dist.join("tool.js"), "export const tool = 2;\n");
    assert_eq!(f.prepare(), [""; 0]);
    assert_eq!(read(&private_dist.join("tool.js")), "export const tool = 2;\n");
}

#[test]
fn never_deletes_through_a_link_that_took_the_place_of_a_directory() {
    let f = Fixture::new();
    f.prepare();
    // The same file names exist in an unrelated directory, in another shared
    // profile, and behind a link deeper inside a package.
    let (unrelated, deep, other) = (f.root.join("unrelated"), f.root.join("unrelated-deep"), f.shared_home.join("profiles/other"));
    for name in ["package.json", "index.js", "dist/tool.js"] {
        put(&unrelated.join(name), "UNRELATED\n");
    }
    put(&other.join("plugin-b/index.js"), "SHARED OTHER\n");
    put(&deep.join("local-plugin.js"), "UNRELATED DEEP\n");
    put(&f.shared_profile.join("extra-dir/inner/local-plugin.js"), "export const inner = true;\n");
    f.prepare();

    let replaced = [(f.modules().join("plugin-a"), &unrelated), (f.modules().join("@scope"), &other), (f.private_profile.join("extra-dir/inner"), &deep)];
    for (directory, target) in &replaced {
        std::fs::remove_dir_all(directory).unwrap();
        symlink(target, directory).unwrap();
    }
    // The shared profile drops all three, so every recorded path below them is stale.
    for directory in ["node_modules/plugin-a", "node_modules/@scope", "extra-dir"] {
        std::fs::remove_dir_all(f.shared_profile.join(directory)).unwrap();
    }
    std::fs::remove_file(f.shared_modules().join(".bin/tool")).unwrap();
    let before = (tree(&f.shared_home), tree(&unrelated), tree(&deep));
    f.prepare();
    assert_eq!((tree(&f.shared_home), tree(&unrelated), tree(&deep)), before);
    // Only the links themselves are gone.
    assert!(gone(&f.modules().join("plugin-a")) && gone(&f.modules().join("@scope")) && gone(&f.private_profile.join("extra-dir")));
}

#[test]
fn rebuilds_a_directory_a_link_replaced_without_writing_through_it() {
    let f = Fixture::new();
    f.prepare();
    let (package, unrelated) = (f.modules().join("plugin-a"), f.root.join("unrelated"));
    for name in ["package.json", "index.js", "dist/tool.js"] {
        put(&unrelated.join(name), "UNRELATED\n");
    }
    std::fs::remove_dir_all(&package).unwrap();
    symlink(&unrelated, &package).unwrap();
    // The shared package also changed, so its files must be copied again.
    std::fs::write(f.shared_modules().join("plugin-a/index.js"), "export const changed = true;\n").unwrap();
    let before = (tree(&f.shared_home), tree(&unrelated));
    f.prepare();
    assert_eq!((tree(&f.shared_home), tree(&unrelated)), before);
    assert!(!is_link(&package));
    assert_eq!(read(&package.join("index.js")), "export const changed = true;\n");
    assert_eq!(read(&package.join("dist/tool.js")), "#!/usr/bin/env node\n");
}

#[test]
fn follows_a_shared_package_replaced_with_a_link_and_back() {
    let f = Fixture::new();
    f.prepare();
    let (development, shared, private) = (f.root.join("dev/plugin-a"), f.shared_modules().join("plugin-a"), f.modules().join("plugin-a"));
    put(&development.join("index.js"), "export const dev = true;\n");
    put(&development.join("dist/tool.js"), "#!/usr/bin/env node\n// dev\n");
    std::fs::remove_dir_all(&shared).unwrap();
    symlink(&development, &shared).unwrap();
    let before = tree(&development);
    assert_eq!(f.prepare(), [""; 0]);
    assert_eq!(std::fs::read_link(&private).unwrap(), shared);
    assert_eq!(read(&private.join("index.js")), "export const dev = true;\n");

    // And back to an installed copy.
    std::fs::remove_file(&shared).unwrap();
    put(&shared.join("index.js"), "export const installed = true;\n");
    assert_eq!(f.prepare(), [""; 0]);
    assert_eq!(tree(&development), before);
    assert!(!is_link(&private));
    assert_eq!(names(&private), ["index.js"]);
}

#[test]
fn a_failed_copy_leaves_the_old_file_whole() {
    let f = Fixture::new();
    f.prepare();
    let (private_patch, shared_patch) = (f.private_profile.join("cordis.patch.yml"), f.shared_profile.join("cordis.patch.yml"));
    let (private_index, shared_index) = (f.modules().join("plugin-a/index.js"), f.shared_modules().join("plugin-a/index.js"));
    let choice = SHARED_PATCH.replace("native-model", "bot-model");
    dsh_save_default(&private_patch, &choice);
    let native = SHARED_PATCH.replace("native-model", "native-model-2");
    std::fs::write(&shared_patch, &native).unwrap();
    std::fs::write(&shared_index, "export const version = 2;\n").unwrap();
    f.disk.copy_fails.lock().unwrap().extend([text(&shared_patch), text(&shared_index)]);
    assert!(f.fail().has_code("EIO"));

    // Neither file is missing or half written; each still holds what it held.
    assert_eq!((read(&private_patch), read(&private_index)), (choice, "export {};\n".to_owned()));
    let left = tree(&f.private_profile);
    assert!(!left.iter().any(|(key, value)| value.starts_with("file:") && (key.starts_with(STAGING) || key.ends_with(".tmp"))));

    f.disk.copy_fails.lock().unwrap().clear();
    f.prepare();
    assert_eq!((read(&private_patch), read(&private_index)), (native, "export const version = 2;\n".to_owned()));
    assert!(gone(&f.private_profile.join(STAGING)));
}

#[test]
fn overlapping_starts_take_turns() {
    let f = Fixture::new();
    run(async {
        let (a, b, c) = tokio::join!(f.try_prepare(), f.try_prepare(), f.try_prepare());
        assert_eq!([a.unwrap(), b.unwrap(), c.unwrap()], [vec![], vec![], Vec::<String>::new()]);
        // Again with something to refresh, and with one of the starts failing.
        let patch = f.private_profile.join("cordis.patch.yml");
        dsh_save_default(&patch, "bot\n");
        f.disk.copy_fails_once.lock().unwrap().insert(text(&f.shared_profile.join("cordis.patch.yml")));
        let (failing, queued) = tokio::join!(f.try_prepare(), f.try_prepare());
        assert!(failing.unwrap_err().has_code("EIO"));
        assert_eq!(queued.unwrap(), [""; 0]);
        assert_eq!(read(&patch), SHARED_PATCH);
    });
    assert!(gone(&f.private_profile.join(STAGING)));
    assert!(PREPARING.with(|all| all.borrow().is_empty()));
}

#[test]
fn clears_what_an_interrupted_start_left_in_staging() {
    let f = Fixture::new();
    f.prepare();
    let staging = f.private_profile.join(STAGING);
    put(&staging.join("3.tmp"), "partial");
    symlink(f.shared_profile.join("package.json"), staging.join("4.tmp")).unwrap();
    let before = tree(&f.shared_home);
    assert_eq!(f.prepare(), [""; 0]);
    assert!(gone(&staging));
    assert_eq!(tree(&f.shared_home), before);
}

#[test]
fn removes_only_entries_its_manifest_names_inside_the_profile() {
    let f = Fixture::new();
    f.prepare();
    let (outside, elsewhere) = (f.private_home.join("outside.txt"), f.root.join("elsewhere"));
    put(&outside, "keep\n");
    std::fs::create_dir(&elsewhere).unwrap();
    let staged = format!("{STAGING}/x");
    let entries: tb_js::Map<_, _> = [
        ("../../outside.txt", "file"),
        (&text(&outside), "file"),
        ("node_modules/../../../outside.txt", "file"),
        (&text(&elsewhere), "dir"),
        (MANIFEST, "file"),
        (&staged, "file"),
        ("node_modules/plugin-a/index.js", "file"),
    ]
    .into_iter()
    .map(|(rel, kind)| (rel.to_owned(), tb_js::json!({ "kind": kind })))
    .collect();
    std::fs::write(f.private_profile.join(MANIFEST), tb_js::json!({ "version": 1, "entries": entries }).to_string()).unwrap();
    f.prepare();
    assert_eq!(read(&outside), "keep\n");
    assert!(elsewhere.is_dir());
    let manifest = parse(&read(&f.private_profile.join(MANIFEST))).unwrap();
    let entries = manifest["entries"].as_object().unwrap();
    assert!(!entries.keys().any(|key| key.contains("..") || key.starts_with('/')));
    assert_eq!(entries["node_modules/plugin-a/index.js"]["kind"], "file");
}

#[test]
fn copies_a_relocated_package_directory() {
    let f = Fixture::new();
    let store = f.root.join("store/modules");
    std::fs::create_dir(f.root.join("store")).unwrap();
    std::fs::rename(f.shared_modules(), &store).unwrap();
    symlink(&store, f.shared_modules()).unwrap();
    let before = outside_bot(tree(f.root.path()));
    f.prepare();
    assert_eq!(outside_bot(tree(f.root.path())), before);
    assert!(!is_link(&f.modules()));
    assert_eq!(std::fs::read_link(f.modules().join(".bin/tool")).unwrap(), f.modules().join("plugin-a/dist/tool.js"));
}

#[test]
fn leaves_a_missing_shared_profile_for_dsh_to_initialize() {
    let f = Fixture::new();
    std::fs::remove_dir_all(&f.shared_profile).unwrap();
    f.prepare();
    assert_eq!(names(&f.private_profile), [""; 0]);
    // What dsh then initializes there survives the next start, without a report.
    put(&f.private_profile.join("package.json"), "{}\n");
    assert_eq!(f.prepare(), [""; 0]);
    assert_eq!(names(&f.private_profile), ["package.json"]);
    // Desktop's profile must exist, and its own name is looked up.
    let (mut options, _) = f.options();
    options.source = Some(DeepSeekConfigSource::Desktop);
    let error = run(prepare_deep_seek_harness_private_profile(options.clone())).unwrap_err();
    assert!(error.is("DeepSeekDesktopSourceError") && error.message().starts_with("DeepSeek Harness Desktop configuration is unavailable."));
    put(&f.shared_home.join("profiles/desktop/cordis.patch.yml"), SHARED_PATCH);
    run(prepare_deep_seek_harness_private_profile(options)).unwrap();
    assert_eq!(read(&f.private_profile.join("cordis.patch.yml")), SHARED_PATCH);
}

#[test]
fn requires_the_shared_profiles_directory() {
    let f = Fixture::new();
    std::fs::remove_dir_all(f.shared_home.join("profiles")).unwrap();
    assert_eq!(f.fail().message(), format!("DeepSeek Harness shared dir is missing: {}", text(&f.shared_home.join("profiles"))));
}

#[test]
fn replaces_a_private_link_instead_of_writing_through_it() {
    let f = Fixture::new();
    f.prepare();
    let (package, index) = (f.private_profile.join("package.json"), f.modules().join("plugin-a/index.js"));
    std::fs::remove_file(&package).unwrap();
    symlink(f.shared_profile.join("package.json"), &package).unwrap();
    // The same inside a package, where the shared file has since changed.
    std::fs::remove_file(&index).unwrap();
    symlink(f.shared_modules().join("plugin-a/index.js"), &index).unwrap();
    std::fs::write(f.shared_modules().join("plugin-a/index.js"), "export const changed = true;\n").unwrap();
    let before = tree(&f.shared_home);
    f.prepare();
    assert!(!is_link(&package) && !is_link(&index));
    assert_eq!(read(&package), "{\"name\":\"dsh-profile-web\"}\n");
    assert_eq!(read(&index), "export const changed = true;\n");
    assert_eq!(tree(&f.shared_home), before);
}

#[test]
fn does_not_copy_again_what_arrived_before_a_start_failed() {
    let f = Fixture::new();
    let (sender, receiver) = mpsc::channel();
    let retained_source = f.shared_modules().join("@scope/plugin-b/index.js");
    let watcher = Arrival {
        source: text(&retained_source),
        sender: Mutex::new(sender),
        receiver: Mutex::new(receiver),
        fail: text(&f.shared_modules().join("plugin-a/index.js")),
    };
    let (options, _) = f.options();
    assert!(run(prepare_with(Arc::new(watcher), options)).unwrap_err().has_code("EIO"));
    let retained = tree(&f.modules())["@scope/plugin-b/index.js"].clone();
    assert_eq!(f.prepare(), [""; 0]);
    assert_eq!(tree(&f.modules())["@scope/plugin-b/index.js"], retained);
    assert_eq!(read(&f.modules().join("plugin-a/index.js")), "export {};\n");
}

struct Arrival {
    source: String,
    fail: String,
    sender: Mutex<mpsc::Sender<()>>,
    receiver: Mutex<mpsc::Receiver<()>>,
}

impl Disk for Arrival {
    fn copy(&self, source: &str, target: &str) -> Done {
        if source == self.fail {
            self.receiver.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            return Err(Fault::coded("EIO", "EIO: i/o error, copyfile"));
        }
        RealDisk.copy(source, target)?;
        if source == self.source {
            self.sender.lock().unwrap().send(()).unwrap();
        }
        Ok(())
    }
}

#[test]
fn takes_a_path_it_had_to_keep_as_a_directory_once_that_is_empty() {
    for kind in ["file", "link"] {
        let f = Fixture::new();
        f.prepare();
        let (shared_dist, private_dist) = (f.shared_modules().join("plugin-a/dist"), f.modules().join("plugin-a/dist"));
        put(&private_dist.join("runtime-cache.bin"), "private\n");
        std::fs::remove_file(f.shared_modules().join(".bin/tool")).unwrap();
        std::fs::remove_dir_all(&shared_dist).unwrap();
        if kind == "file" {
            std::fs::write(&shared_dist, "export const bundled = true;\n").unwrap();
        } else {
            put(&f.root.join("replacement.js"), "export const bundled = true;\n");
            symlink(f.root.join("replacement.js"), &shared_dist).unwrap();
        }
        let ending = format!(": {}", text(&private_dist));
        assert_eq!(f.prepare().iter().filter(|line| line.ends_with(&ending)).count(), 1);
        assert_eq!(read(&private_dist.join("runtime-cache.bin")), "private\n");
        // Once the private file is gone, the shared file takes the path.
        std::fs::remove_file(private_dist.join("runtime-cache.bin")).unwrap();
        assert_eq!(f.prepare(), [""; 0]);
        assert_eq!(read(&private_dist), "export const bundled = true;\n");
    }
}

#[test]
fn an_unchanged_manifest_from_the_typescript_worker_is_left_alone() {
    // Recorded by `bot-worker/vectors/deepseek.ts` from the original.
    let all = parse(include_str!("../../../../vectors/deepseek.json")).unwrap();
    let root = TempRoot::new("manifest");
    let file = text(&root.join("manifest.json"));
    let recorded = all["manifest"].as_str().unwrap();
    std::fs::write(&file, recorded).unwrap();
    let entries = manifest::read_mirror_manifest(&file);
    let before = disk::lstat(&file).unwrap().mtime_ms;
    manifest::write_mirror_manifest(&RealDisk, &file, &entries).unwrap();
    assert_eq!((read(root.join("manifest.json").as_path()), disk::lstat(&file).unwrap().mtime_ms), (recorded.to_owned(), before));
}

//! The local checks before a file is sent to a conversation.
//!
//! The App's limits and permissions apply here; those of the old Feishu
//! channel (26 MiB, `allowAnyAbsolutePath` from the caller) are gone.
use futures_util::future::join_all;
use tb_js::json::ValueExt;
use tb_js::path::{basename, extname, is_absolute, join, resolve};
use tb_js::string::{nfc, trim};
use tb_js::{JsError, Res, Value, fs, names, re};

use crate::file_send_policy::app_any_file_path_allowed;
use tb_engine_kit::env::Env;
use tb_protocol::index;
use tb_state::credential_files::is_credential_style_path;
use tb_state::pinned_folder::pinned_folder_problem;

names! {
    CoreSendPathKind { File = "file", Image = "image", Audio = "audio", Video = "video" }
    CoreSendToolName { File = "send.file", Image = "send.image", Audio = "send.audio", Video = "send.video", Batch = "send.batch" }
    CoreFileRejectReason {
        OutsideWorkspace = "outside-workspace",
        CredentialsFile = "credentials-file",
        NotFound = "not-found",
        PermissionDenied = "permission-denied",
        ReadError = "read-error",
        TooLarge = "too-large",
        BatchTooLarge = "batch-too-large",
        UploadFailed = "upload-failed",
        DeliveryUncertain = "delivery-uncertain",
    }
}

use CoreFileRejectReason as Reason;

const MAX_FILE_BYTES: u64 = index::MAX_FILE_BYTES as u64;

#[derive(Clone, Debug, Default)]
pub struct CoreDeliveryPreflightInput {
    pub state_dir: Option<String>,
    pub request_output_dir: Option<String>,
    pub workspace_override: Option<String>,
    /// Every folder of a multi-folder group, main folder included. Each counts
    /// only while it is still where it was selected; following a replaced link
    /// would allow another folder's files.
    pub group_workspaces: Vec<String>,
    pub explicit_allowed_roots: Vec<String>,
}

/// `group_workspaces` for a chat, from the channel's answer (`None` when the
/// channel has no such call). If the chat cannot be read, it may be a
/// multi-folder group, so this turn's own folder must pass the same check
/// instead of counting wherever a link now leads.
pub fn group_delivery_folders(loaded: Option<Res<Vec<String>>>, workspace_override: Option<&str>) -> Vec<String> {
    match loaded {
        None => Vec::new(),
        Some(Ok(folders)) => folders,
        Some(Err(_)) => workspace_override.filter(|folder| !folder.is_empty()).map(str::to_owned).into_iter().collect(),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedCoreDeliveryRoots {
    pub allowed_roots: Vec<String>,
    pub workspace_root: Option<String>,
    pub allow_any_absolute_path: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeliverableFile {
    pub real_path: String,
    pub file_identity: String,
    pub file_bytes: u64,
    pub workspace_root: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RejectedFile {
    pub reason: CoreFileRejectReason,
    pub real_path: Option<String>,
    pub detail: Option<String>,
    pub file_bytes: Option<u64>,
    pub workspace_root: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoreSendArtifact {
    pub path: String,
    pub kind: CoreSendPathKind,
    pub caption: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoreSendRequest {
    pub artifacts: Vec<CoreSendArtifact>,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidSendTool {
    /// `requires_path`
    RequiresPath,
    /// `string_array`, with the field
    StringArray(&'static str),
    /// `file_entries`, field `files`
    FileEntries,
    /// `image_entries`, field `images`
    ImageEntries,
}

pub fn is_core_send_tool_name(name: &str) -> bool {
    CoreSendToolName::from_name(name).is_some()
}

fn filled(value: Option<&str>) -> Option<String> {
    value.map(trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// Reads exactly the shapes that the sender understands. Delivery and the
/// follow-up guard both use this, so that they cannot drift apart.
pub fn normalize_core_send_tool(name: CoreSendToolName, payload: &Value) -> Result<CoreSendRequest, InvalidSendTool> {
    let kind = match name {
        CoreSendToolName::File => CoreSendPathKind::File,
        CoreSendToolName::Image => CoreSendPathKind::Image,
        CoreSendToolName::Audio => CoreSendPathKind::Audio,
        CoreSendToolName::Video => CoreSendPathKind::Video,
        CoreSendToolName::Batch => return normalize_batch(payload),
    };
    let path = filled(payload.str_prop("path")).ok_or(InvalidSendTool::RequiresPath)?;
    Ok(CoreSendRequest { artifacts: vec![CoreSendArtifact { path, kind, caption: filled(payload.str_prop("caption")) }], message: String::new() })
}

fn normalize_batch(payload: &Value) -> Result<CoreSendRequest, InvalidSendTool> {
    for field in ["audios", "videos"] {
        if payload.prop(field).is_some_and(|value| !value.as_array().is_some_and(|items| items.iter().all(Value::is_string))) {
            return Err(InvalidSendTool::StringArray(field));
        }
    }
    let files = normalize_core_batch_path_entries(payload.prop("files")).ok_or(InvalidSendTool::FileEntries)?;
    let images = normalize_core_batch_path_entries(payload.prop("images")).ok_or(InvalidSendTool::ImageEntries)?;
    let artifact = |kind| move |(path, caption)| CoreSendArtifact { path, kind, caption };
    let mut artifacts: Vec<CoreSendArtifact> = images.into_iter().map(artifact(CoreSendPathKind::Image)).collect();
    for (path, caption) in files {
        // Models sometimes list generated pictures under `files`. In a batch
        // they are unambiguous; an explicit send.file stays a file.
        let image = matches!(extname(&path).to_lowercase().as_str(), ".png" | ".jpg" | ".jpeg" | ".gif" | ".webp");
        artifacts.push(CoreSendArtifact { path, kind: if image { CoreSendPathKind::Image } else { CoreSendPathKind::File }, caption });
    }
    for (field, kind) in [("audios", CoreSendPathKind::Audio), ("videos", CoreSendPathKind::Video)] {
        let paths = payload.arr_prop(field).into_iter().flatten().filter_map(Value::as_str);
        artifacts.extend(paths.map(|path| CoreSendArtifact { path: path.to_owned(), kind, caption: None }));
    }
    Ok(CoreSendRequest { artifacts, message: payload.str_prop("message").unwrap_or("").to_owned() })
}

fn normalize_core_batch_path_entries(value: Option<&Value>) -> Option<Vec<(String, Option<String>)>> {
    let entries = match value {
        None | Some(Value::Null) => return Some(Vec::new()),
        Some(value) => value.as_array()?,
    };
    let read = |entry: &Value| {
        let (path, caption) = match entry {
            Value::String(path) => (path.as_str(), None),
            entry => (entry.str_prop("path")?, filled(entry.str_prop("caption"))),
        };
        (!trim(path).is_empty()).then(|| (path.to_owned(), caption))
    };
    entries.iter().map(read).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct InlineFile {
    pub file_name: String,
    pub body: String,
}

/// A reply that is nothing but one ```` ```file:name ```` block.
pub fn extract_whole_response_file_block(text: &str) -> Option<InlineFile> {
    let found = re!(r"```file:([^\n`]+)\n([\s\S]*?)```", "u").exec(text)?;
    if !trim(&text[..found.start()]).is_empty() || !trim(&text[found.end()..]).is_empty() {
        return None;
    }
    let (file_name, body) = (basename(trim(found.at(1))), found.at(2));
    (!file_name.is_empty() && !body.is_empty()).then(|| InlineFile { file_name: file_name.to_owned(), body: body.to_owned() })
}

/// The size in bytes, or why the file must not be sent.
pub fn preflight_core_inline_file(file: &InlineFile) -> Result<u64, (CoreFileRejectReason, u64)> {
    let file_bytes = file.body.len() as u64;
    if is_credential_style_path(&file.file_name) {
        Err((Reason::CredentialsFile, file_bytes))
    } else if file_bytes > MAX_FILE_BYTES {
        Err((Reason::TooLarge, file_bytes))
    } else {
        Ok(file_bytes)
    }
}

async fn resolve_root(root: &str) -> String {
    fs::realpath(root).await.unwrap_or_else(|_| resolve(&[root]))
}

/// Folders whose files this turn may send. `env` is `Env::current()`.
pub async fn resolve_core_delivery_roots(input: &CoreDeliveryPreflightInput, env: &Env) -> ResolvedCoreDeliveryRoots {
    let filled = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
    let mut candidates = Vec::new();
    let state_dir = filled(&input.state_dir);
    let workspace_root = match &state_dir {
        Some(state_dir) => Some(resolve_root(&join(&[state_dir, "workspace"])).await),
        None => None,
    };
    candidates.extend(workspace_root.clone());
    if let Some(directory) = filled(&input.request_output_dir) {
        candidates.push(resolve_root(&directory).await);
    }
    if let Some(workspace) = filled(&input.workspace_override).filter(|workspace| !input.group_workspaces.contains(workspace)) {
        candidates.push(resolve_root(&workspace).await);
    }
    let pinned = join_all(input.group_workspaces.iter().map(|root| async move { pinned_folder_problem(root).await.is_none().then(|| root.clone()) }));
    candidates.extend(pinned.await.into_iter().flatten());
    candidates.extend(join_all(input.explicit_allowed_roots.iter().filter(|root| !trim(root).is_empty()).map(|root| resolve_root(root))).await);
    if state_dir.is_some() {
        candidates.extend(codex_generated_images_root(env).await);
    }
    let mut allowed_roots = Vec::new();
    for root in candidates {
        if !root.is_empty() && !allowed_roots.contains(&root) {
            allowed_roots.push(root);
        }
    }
    let allow_any_absolute_path = app_any_file_path_allowed(state_dir.as_deref(), env).await;
    ResolvedCoreDeliveryRoots { allowed_roots, workspace_root, allow_any_absolute_path }
}

async fn codex_generated_images_root(env: &Env) -> Option<String> {
    let home = match trim(env.get("CODEX_HOME").unwrap_or("")) {
        "" => join(&[env.get("HOME").filter(|home| !home.is_empty())?, ".codex"]),
        home => home.to_owned(),
    };
    fs::realpath(&join(&[&home, "generated_images"])).await.ok()
}

/// Models sometimes write a local path with URL-style spaces in a reply. This
/// finds the file that is meant, before duplicates are removed. The result
/// still needs the ordinary checks. Explicit file operations keep their
/// literal path.
pub async fn resolve_reply_artifact_path(raw_path: &str) -> String {
    let literal = trim(raw_path);
    if !literal.contains("%20") || !is_absolute(literal) {
        return literal.to_owned();
    }
    // Do not reinterpret a network root or end a name with a space, which
    // Windows or a trim could silently discard.
    if root_of(literal).contains("%20") || re!(r"%20(?:[\\/]|$)").test(literal) {
        return literal.to_owned();
    }
    match fs::lstat(literal).await {
        Err(error) if error.has_code("ENOENT") => literal.replace("%20", " "),
        // Even a dangling link owns its literal spelling. No other failure
        // may select another file.
        _ => literal.to_owned(),
    }
}

/// `path.parse(text).root`
fn root_of(path: &str) -> &str {
    if cfg!(windows) { re!(r"^(?:[\\/]{2}[^\\/]+[\\/]+[^\\/]+[\\/]*|[a-zA-Z]:[\\/]*|[\\/])").exec(path).map_or("", |found| &path[..found.end()]) } else { "/" }
}

/// The exact local checks before a path is read and uploaded.
pub async fn preflight_core_delivery_path(raw_path: &str, roots: &ResolvedCoreDeliveryRoots) -> Result<DeliverableFile, RejectedFile> {
    preflight_core_delivery_path_up_to(raw_path, roots, MAX_FILE_BYTES).await
}

pub async fn preflight_core_delivery_path_up_to(
    raw_path: &str,
    roots: &ResolvedCoreDeliveryRoots,
    max_file_bytes: u64,
) -> Result<DeliverableFile, RejectedFile> {
    let reject = |reason, real_path: Option<&str>, detail| RejectedFile {
        reason,
        real_path: real_path.map(str::to_owned),
        detail,
        file_bytes: None,
        workspace_root: roots.workspace_root.clone(),
    };
    let candidate = trim(raw_path);
    if candidate.is_empty() {
        return Err(reject(Reason::NotFound, None, None));
    }
    let real = fs::realpath(candidate).await.map_err(|error| reject(reject_reason(&error), None, Some(error.message().to_owned())))?;
    if is_credential_style_path(candidate) || is_credential_style_path(&real) {
        return Err(reject(Reason::CredentialsFile, Some(&real), None));
    }
    if !(roots.allow_any_absolute_path && is_absolute(candidate)) && !within_allowed_roots(&real, &roots.allowed_roots).await {
        return Err(reject(Reason::OutsideWorkspace, Some(&real), None));
    }
    let info = fs::stat(&real).await.map_err(|error| reject(reject_reason(&error), Some(&real), Some(error.message().to_owned())))?;
    if !info.is_file {
        return Err(reject(Reason::ReadError, Some(&real), Some("path is not a regular file".to_owned())));
    }
    if info.size > max_file_bytes {
        let detail = format!("{} bytes > {max_file_bytes}", info.size);
        return Err(RejectedFile { file_bytes: Some(info.size), ..reject(Reason::TooLarge, Some(&real), Some(detail)) });
    }
    Ok(DeliverableFile {
        file_identity: if info.ino > 0 { format!("inode:{}:{}", info.dev, info.ino) } else { format!("path:{}", canonical_path_key(&real)) },
        file_bytes: info.size,
        workspace_root: roots.workspace_root.clone(),
        real_path: real,
    })
}

#[cfg(not(windows))]
async fn within_allowed_roots(real: &str, roots: &[String]) -> bool {
    roots.iter().any(|root| !trim(root).is_empty() && (real == root || real.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with('/'))))
}

#[cfg(windows)]
async fn within_allowed_roots(real: &str, roots: &[String]) -> bool {
    use std::path::{Path, PathBuf};

    let path = Path::new(real);
    for root in roots {
        let root: PathBuf = tb_js::path::plain(root.into()).components().collect();
        if !root.is_absolute() {
            continue;
        }
        if path.starts_with(&root) {
            return true;
        }
        // A pinned root can retain the user's spelling. Confirm with the
        // filesystem so case-sensitive directories remain distinct and a
        // replaced junction cannot redirect the grant.
        let ancestor: PathBuf = path.components().take(root.components().count()).collect();
        if ancestor.to_string_lossy().to_lowercase() == root.to_string_lossy().to_lowercase()
            && fs::realpath(&root).await.is_ok_and(|resolved| Path::new(&resolved) == ancestor)
        {
            return true;
        }
    }
    false
}

/// One name for a file on a disk that takes `A` and `a` for the same.
pub fn canonical_path_key(path: &str) -> String {
    let normalized = nfc(path);
    if cfg!(any(target_os = "macos", windows)) { normalized.to_lowercase() } else { normalized }
}

fn reject_reason(error: &JsError) -> CoreFileRejectReason {
    match error.code() {
        Some("ENOENT") => Reason::NotFound,
        Some("EACCES" | "EPERM") => Reason::PermissionDenied,
        _ => Reason::ReadError,
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::testing::{Temp, local};

    fn roots(root: String) -> ResolvedCoreDeliveryRoots {
        ResolvedCoreDeliveryRoots { allowed_roots: vec![root], ..Default::default() }
    }

    #[test]
    fn a_drive_root_includes_its_files() {
        local(async {
            let temp = Temp::new();
            let file = temp.write("sample.txt", "ok");
            let real = fs::realpath(&file).await.unwrap();
            let drive = root_of(&real);
            assert!(drive.ends_with('\\'));
            assert!(preflight_core_delivery_path(&file, &roots(drive.to_owned())).await.is_ok());
        });
    }

    #[test]
    fn windows_roots_respect_boundaries_and_resolved_links() {
        local(async {
            let temp = Temp::new();
            let file = temp.write("Work/文件.txt", "ok");
            let sibling = temp.write("Work-copy/other.txt", "outside");
            let root = fs::realpath(temp.path("Work")).await.unwrap();
            let mixed = roots(format!("{}/", root.to_ascii_uppercase().replace('\\', "/")));
            assert!(preflight_core_delivery_path(&file, &mixed).await.is_ok());
            assert!(preflight_core_delivery_path(&file, &roots(temp.path("Work"))).await.is_ok());
            let allowed = roots(root);
            let private = temp.write("Work/.env", "fixture");
            assert_eq!(preflight_core_delivery_path(&private, &mixed).await.unwrap_err().reason, Reason::CredentialsFile);
            assert_eq!(preflight_core_delivery_path(&sibling, &mixed).await.unwrap_err().reason, Reason::OutsideWorkspace);
            assert_eq!(preflight_core_delivery_path(&sibling, &allowed).await.unwrap_err().reason, Reason::OutsideWorkspace);
            let made =
                std::process::Command::new("cmd.exe").args(["/d", "/c", "mklink", "/J", "Work\\link", "Work-copy"]).current_dir(&temp.0).output().unwrap();
            assert!(made.status.success());
            let linked = temp.path("Work/link/other.txt");
            assert_eq!(preflight_core_delivery_path(&linked, &allowed).await.unwrap_err().reason, Reason::OutsideWorkspace);
            assert_eq!(preflight_core_delivery_path(&linked, &mixed).await.unwrap_err().reason, Reason::OutsideWorkspace);
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::{Temp, local};
    use std::os::unix::fs::symlink;
    use tb_js::json;

    struct Bot {
        temp: Temp,
        state_dir: String,
        outside: String,
        env: Env,
    }

    impl Bot {
        fn new() -> Self {
            let temp = Temp::new();
            let outside = temp.write("external-report.txt", "external artifact");
            std::fs::create_dir_all(temp.path("bot/workspace")).unwrap();
            Self { state_dir: temp.path("bot"), outside, temp, env: Env::new() }
        }
        fn config(&self, value: Value) -> &Self {
            self.temp.write("bot/config.json", tb_js::json::stringify(&value));
            self
        }
        fn input(&self) -> CoreDeliveryPreflightInput {
            CoreDeliveryPreflightInput { state_dir: Some(self.state_dir.clone()), ..CoreDeliveryPreflightInput::default() }
        }
        /// `ok` or the reason.
        async fn check(&self, file: &str) -> &'static str {
            self.check_with(file, &self.input()).await
        }
        async fn check_with(&self, file: &str, input: &CoreDeliveryPreflightInput) -> &'static str {
            match preflight_core_delivery_path(file, &resolve_core_delivery_roots(input, &self.env).await).await {
                Ok(_) => "ok",
                Err(rejected) => rejected.reason.as_str(),
            }
        }
        async fn outside(&self) -> bool {
            self.check(&self.outside).await == "ok"
        }
    }

    #[test]
    fn full_access_and_nothing_less_reaches_every_file() {
        local(async {
            let bot = Bot::new();
            for engine in ["codex", "claude", "antigravity", "kimi", "deepseek", "pi"] {
                assert!(bot.config(json!({ "engine": engine, "approvalMode": "bypass", "kimiAutoNeverAskAcknowledged": true })).outside().await, "{engine}");
                bot.temp.write("bot/bot.env", "TAROBOT_ALLOW_ANY_FILE_PATH=1\n");
                assert_eq!(bot.config(json!({ "engine": engine, "approvalMode": "normal" })).check(&bot.outside).await, "outside-workspace");
                std::fs::remove_file(bot.temp.path("bot/bot.env")).unwrap();
            }
            assert!(bot.config(json!({ "engine": "claude", "approvalMode": "full-auto" })).outside().await);
            for engine in ["codex", "antigravity", "deepseek", "kimi"] {
                assert!(!bot.config(json!({ "engine": engine, "approvalMode": "full-auto" })).outside().await);
            }
            assert!(!bot.config(json!({ "engine": "kimi", "approvalMode": "bypass" })).outside().await);
            assert!(bot.config(json!({ "engine": "codex" })).outside().await);
            // A relative path is no grant of full access.
            let up = "../".repeat(std::env::current_dir().unwrap().components().count());
            assert_eq!(bot.check(&format!("{up}{}", bot.outside.trim_start_matches('/'))).await, "outside-workspace");
        });
    }

    #[test]
    fn a_zero_narrows_full_access_in_the_known_order() {
        local(async {
            let mut bot = Bot::new();
            bot.config(json!({ "engine": "claude", "approvalMode": "bypass" }));
            for (file, text, allowed) in [
                ("bot/lark.env", "CCTB_LARK_ALLOW_ANY_FILE_PATH=0\n", false),
                ("bot/bot.env", "TAROBOT_ALLOW_ANY_FILE_PATH=1\n", true),
                ("bot/bot.env", "TAROBOT_ALLOW_ANY_FILE_PATH=0\nCCTB_LARK_ALLOW_ANY_FILE_PATH=1\n", false),
            ] {
                bot.temp.write(file, text);
                assert_eq!(bot.outside().await, allowed, "{text}");
            }
            for (name, value, allowed) in
                [("CCTB_LARK_ALLOW_ANY_FILE_PATH", "1", true), ("TAROBOT_ALLOW_ANY_FILE_PATH", "0", false), ("TAROBOT_ALLOW_ANY_FILE_PATH", " Yes ", true)]
            {
                bot.env.set(name, value);
                assert_eq!(bot.outside().await, allowed, "{name}={value}");
            }
            assert!(!bot.config(json!({ "engine": "claude", "approvalMode": "normal" })).outside().await);
        });
    }

    #[test]
    fn an_unusable_config_gives_no_access() {
        local(async {
            let mut bot = Bot::new();
            bot.env.set("TAROBOT_ALLOW_ANY_FILE_PATH", "1");
            assert!(!bot.outside().await);
            for value in [Value::Null, json!([]), json!({ "approvalMode": "invalid" }), json!({ "engine": "unknown" })] {
                assert!(!bot.config(value.clone()).outside().await, "{value}");
            }
            bot.temp.write("bot/config.json", "{");
            assert!(!bot.outside().await);
            std::fs::remove_file(bot.temp.path("bot/config.json")).unwrap();
            std::fs::create_dir(bot.temp.path("bot/config.json")).unwrap();
            assert!(!bot.outside().await);
        });
    }

    #[test]
    fn credentials_stay_home_even_behind_links() {
        local(async {
            let bot = Bot::new();
            bot.config(json!({ "engine": "codex", "approvalMode": "bypass" }));
            for name in [".env", "bot.env", "lark.env", "integrations.env", "private.key"] {
                let file = bot.temp.write(name, "TOKEN=fixture");
                assert_eq!(bot.check(&file).await, "credentials-file");
                let link = bot.temp.path(&format!("bot/workspace/{name}.txt"));
                symlink(&file, &link).unwrap();
                assert_eq!(bot.check(&link).await, "credentials-file");
            }
        });
    }

    #[test]
    fn a_group_grants_its_selected_folders_only_while_they_stay_in_place() {
        local(async {
            let bot = Bot::new();
            bot.config(json!({ "engine": "claude", "approvalMode": "normal" }));
            let [web, api, sibling] = ["web", "api", "private"].map(|name| {
                bot.temp.write(&format!("projects/{name}/README.md"), name);
                bot.temp.path(&format!("projects/{name}"))
            });
            let notes = bot.temp.write("projects/notes.md", "parent");
            let input = |groups: &[&String]| CoreDeliveryPreflightInput {
                workspace_override: Some(web.clone()),
                group_workspaces: groups.iter().map(|folder| (*folder).clone()).collect(),
                ..bot.input()
            };
            let readme = |folder: &str| join(&[folder, "README.md"]);
            assert_eq!(bot.check_with(&readme(&api), &input(&[&web, &api])).await, "ok");
            for (file, groups) in [(readme(&api), vec![]), (readme(&sibling), vec![&web, &api]), (notes, vec![&web, &api]), (format!("{web}x"), vec![&web])] {
                assert_ne!(bot.check_with(&file, &input(&groups)).await, "ok", "{file}");
            }
            // The turn's own folder follows a link, unless the chat cannot be read.
            let offline = group_delivery_folders(Some(Err(JsError::new("offline"))), Some(&web));
            let own = |groups: Vec<String>| CoreDeliveryPreflightInput { group_workspaces: groups, ..input(&[]) };
            assert_eq!(bot.check_with(&readme(&web), &own(offline.clone())).await, "ok");
            for folder in [&web, &api] {
                std::fs::remove_dir_all(folder).unwrap();
                symlink(&sibling, folder).unwrap();
                assert_eq!(bot.check_with(&readme(&sibling), &input(&[&web, &api])).await, "outside-workspace");
                assert_eq!(bot.check_with(&readme(folder), &input(&[&web, &api])).await, "outside-workspace");
            }
            assert_eq!(bot.check_with(&readme(&sibling), &own(offline)).await, "outside-workspace");
            assert_eq!(bot.check_with(&readme(&sibling), &own(group_delivery_folders(Some(Ok(Vec::new())), Some(&web)))).await, "ok");
            assert!(group_delivery_folders(None, Some(&web)).is_empty());
        });
    }

    #[test]
    fn every_problem_has_its_own_reason() {
        local(async {
            let bot = Bot::new();
            let file = bot.temp.write("bot/workspace/a b.txt", "12345");
            let roots = resolve_core_delivery_roots(&bot.input(), &bot.env).await;
            let accepted = preflight_core_delivery_path(&format!(" {file}\n"), &roots).await.unwrap();
            assert_eq!((accepted.real_path.as_str(), accepted.file_bytes), (file.as_str(), 5));
            assert!(accepted.file_identity.starts_with("inode:") && accepted.workspace_root == Some(bot.temp.path("bot/workspace")));
            assert_eq!(bot.check("  ").await, "not-found");
            assert_eq!(bot.check(&format!("{file}.missing")).await, "not-found");
            let folder = preflight_core_delivery_path(&bot.temp.path("bot/workspace"), &roots).await.unwrap_err();
            assert_eq!((folder.reason, folder.detail.as_deref()), (Reason::ReadError, Some("path is not a regular file")));
            let large = preflight_core_delivery_path_up_to(&file, &roots, 4).await.unwrap_err();
            assert_eq!((large.reason, large.detail.as_deref(), large.file_bytes), (Reason::TooLarge, Some("5 bytes > 4"), Some(5)));

            // A reply may name the file with URL-style spaces; its own spelling wins.
            let url = bot.temp.path("bot/workspace/a%20b.txt");
            assert_eq!(resolve_reply_artifact_path(&url).await, file);
            symlink("nowhere", &url).unwrap();
            assert_eq!(resolve_reply_artifact_path(&url).await, url);
        });
    }

    #[test]
    fn more_folders_count_for_one_turn() {
        local(async {
            let mut bot = Bot::new();
            let [output, extra, picture] = ["out/a.txt", "extra/b.txt", "codex/generated_images/c.png"].map(|name| bot.temp.write(name, "x"));
            let mut input = CoreDeliveryPreflightInput {
                request_output_dir: Some(bot.temp.path("out")),
                explicit_allowed_roots: vec![bot.temp.path("extra"), bot.temp.path("out")],
                ..bot.input()
            };
            bot.env.set("CODEX_HOME", format!(" {} ", bot.temp.path("codex")));
            for file in [&output, &extra, &picture] {
                assert_eq!(bot.check_with(file, &input).await, "ok");
            }
            assert_eq!(resolve_core_delivery_roots(&input, &bot.env).await.allowed_roots.len(), 4);
            // Without a Bot folder there are neither generated images nor full access.
            input.state_dir = None;
            assert_eq!(bot.check_with(&picture, &input).await, "outside-workspace");
        });
    }
}

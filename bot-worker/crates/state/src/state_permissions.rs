//! Instance state under `~/.cctb/<instance>/` holds bot tokens, access policy,
//! session bindings and raw engine stderr. Creation sites pass explicit modes;
//! this module repairs directories that were created before that, so that no
//! other local user can read them.
use std::cell::Cell;

use tb_js::fs;
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Res, re, warn};

use crate::files::join;

pub const STATE_DIR_MODE: u32 = 0o700;
pub const STATE_FILE_MODE: u32 = 0o600;

/// Files inside the instance state dir that must never be world/group readable.
const SENSITIVE_STATE_FILES: [&str; 21] = [
    ".env",
    "bot.env",
    "lark.env",
    "shared.env",
    "access.json",
    "session.json",
    "config.json",
    "known-chats.json",
    "chat-id-map.json",
    "user-id-map.json",
    "group-mode.json",
    "lark-chat-id-map.json",
    "lark-user-id-map.json",
    "usage.json",
    "board.json",
    "kanban.sqlite",
    "kanban.sqlite-wal",
    "kanban.sqlite-shm",
    "file-workflow.json",
    "cron/jobs.json",
    "timers/jobs.json",
];

/// Whole subtrees whose contents are sensitive (dirs 0700, files 0600).
const SENSITIVE_STATE_TREES: [&str; 2] = ["asr-jobs", "kanban-assets"];

fn warn_once(state_dir: &str, error: &JsError) {
    thread_local!(static WARNED: Cell<bool> = const { Cell::new(false) });
    if !WARNED.replace(true) {
        warn!("Could not tighten permissions on state directory {state_dir}: {}", error.message());
    }
}

/// `undefined` when the path does not exist.
fn present<T>(result: Res<T>) -> Res<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.code(), Some("ENOENT" | "ENOTDIR")) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn chmod_if_exists(path: &str, mode: u32) -> Res {
    match present(fs::lstat(path).await)? {
        Some(info) if !info.is_symlink => present(fs::chmod(path, mode).await).map(|_| ()),
        _ => Ok(()),
    }
}

fn tighten_tree(root: String) -> LocalFuture<'static, Res> {
    Box::pin(async move {
        let Some(info) = present(fs::lstat(&root).await)? else { return Ok(()) };
        if info.is_symlink || !info.is_dir {
            return Ok(());
        }
        let Some(entries) = present(fs::read_dir(&root).await)? else { return Ok(()) };
        chmod_if_exists(&root, STATE_DIR_MODE).await?;
        for entry in entries {
            let path = join(&root, &entry.name);
            if entry.is_dir {
                tighten_tree(path).await?;
            } else if !entry.is_symlink {
                chmod_if_exists(&path, STATE_FILE_MODE).await?;
            }
        }
        Ok(())
    })
}

/// Best-effort, idempotent permission repair for one subtree (dirs 0700, files
/// 0600), for directories written by helper processes with their own umask.
pub async fn ensure_state_tree_permissions(root: &str) {
    if let Err(error) = tighten_tree(root.to_owned()).await {
        warn_once(root, &error);
    }
}

/// Best-effort, idempotent permission repair for one state directory. Never
/// fails: a read-only or foreign-owned state dir must not take the bot down.
pub async fn ensure_state_dir_permissions(state_dir: &str) {
    if let Err(error) = repair(state_dir).await {
        warn_once(state_dir, &error);
    }
}

async fn repair(state_dir: &str) -> Res {
    match fs::lstat(state_dir).await {
        Ok(info) if info.is_dir && !info.is_symlink => {}
        _ => return Ok(()),
    }
    chmod_if_exists(state_dir, STATE_DIR_MODE).await?;
    for relative in SENSITIVE_STATE_FILES {
        chmod_if_exists(&join(state_dir, relative), STATE_FILE_MODE).await?;
    }
    // `shared.env` (shared engine credentials) lives in the parent `~/.cctb/`.
    chmod_if_exists(&join(&tb_js::path::dirname(state_dir), "shared.env"), STATE_FILE_MODE).await?;
    // Any log file: service.stderr.log is raw, unredacted engine stderr.
    for entry in fs::read_dir(state_dir).await.unwrap_or_default() {
        if entry.is_file && re!(r"\.log(?:\.jsonl)?(?:\.\d+)?$", "i").test(&entry.name) {
            chmod_if_exists(&join(state_dir, &entry.name), STATE_FILE_MODE).await?;
        }
    }
    for tree in SENSITIVE_STATE_TREES {
        tighten_tree(join(state_dir, tree)).await?;
    }
    Ok(())
}

// chmod is a no-op on Windows (state dirs there rely on the profile ACL).
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::{local, temp};
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn mode_of(path: &str) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }
    fn set_mode(path: &str, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn repairs_a_pre_existing_world_readable_state_dir_and_stays_idempotent() {
        local(async {
            let root = temp("perms");
            let state = root.join(".cctb/default");
            let job = format!("{state}/asr-jobs/1700000000-voice.ogg");
            for directory in [job.clone(), format!("{state}/cron"), format!("{state}/timers")] {
                std::fs::create_dir_all(directory).unwrap();
            }
            for directory in [&state, &format!("{state}/asr-jobs"), &job] {
                set_mode(directory, 0o755);
            }
            let names = [
                ".env",
                "lark.env",
                "access.json",
                "session.json",
                "config.json",
                "known-chats.json",
                "usage.json",
                "service.stderr.log",
                "service.lifecycle.log.jsonl",
                "service.lifecycle.log.jsonl.1",
                "cron/jobs.json",
                "timers/jobs.json",
                "asr-jobs/1700000000-voice.ogg/stdout.log",
                "asr-jobs/1700000000-voice.ogg/transcription.txt",
                "../shared.env",
            ];
            let files: Vec<String> = names.iter().map(|name| join(&state, name)).collect();
            for file in &files {
                std::fs::write(file, "secret").unwrap();
                set_mode(file, 0o644);
            }
            std::fs::write(join(&state, "notes.txt"), "").unwrap();
            set_mode(&join(&state, "notes.txt"), 0o644);
            for _ in 0..2 {
                ensure_state_dir_permissions(&state).await;
                for directory in [&state, &format!("{state}/asr-jobs"), &job] {
                    assert_eq!(mode_of(directory), 0o700, "{directory}");
                }
                for file in &files {
                    assert_eq!(mode_of(file), 0o600, "{file}");
                }
            }
            assert_eq!(mode_of(&join(&state, "notes.txt")), 0o644);
            set_mode(&state, 0o755);
            set_mode(&files[0], 0o644);
            ensure_state_dir_permissions(&state).await;
            assert_eq!((mode_of(&state), mode_of(&files[0])), (0o700, 0o600));
            ensure_state_dir_permissions(&root.join("nope")).await;
        });
    }

    #[test]
    fn does_not_follow_symbolic_links() {
        local(async {
            let root = temp("perms-link");
            let (state, file, directory) = (root.join("state"), root.join("outside.env"), root.join("outside"));
            std::fs::create_dir(&state).unwrap();
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(&file, "outside").unwrap();
            std::fs::write(join(&directory, ".env"), "outside").unwrap();
            for (path, mode) in [(&file, 0o644), (&directory, 0o755), (&join(&directory, ".env"), 0o644)] {
                set_mode(path, mode);
            }
            symlink(&file, join(&state, ".env")).unwrap();
            symlink(&directory, join(&state, "kanban-assets")).unwrap();
            symlink(&directory, root.join("linked")).unwrap();
            ensure_state_dir_permissions(&state).await;
            ensure_state_dir_permissions(&root.join("linked")).await;
            ensure_state_tree_permissions(&root.join("linked")).await;
            assert_eq!((mode_of(&file), mode_of(&directory), mode_of(&join(&directory, ".env"))), (0o644, 0o755, 0o644));
        });
    }
}

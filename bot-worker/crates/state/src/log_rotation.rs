//! Size-based rotation of append-only logs.
use std::cell::RefCell;
use std::collections::HashMap;

use tb_js::Res;
use tb_js::fs::{self, is_missing};

use crate::files::{self, join};

#[derive(Clone, Copy, Debug)]
pub struct RotateOptions {
    pub max_bytes: u64,
    pub keep_count: u32,
}

pub const DEFAULT_ROTATE_OPTIONS: RotateOptions = RotateOptions { max_bytes: 10 * 1024 * 1024, keep_count: 5 };

async fn rename_if_present(from: &str, to: &str) -> Res {
    match files::rename(from, to).await {
        Err(error) if !is_missing(&error) => Err(error),
        _ => Ok(()),
    }
}

/// Renames current → .1, .1 → .2, etc. and deletes beyond `keep_count`. Does
/// nothing when the file does not exist or is under the threshold.
pub async fn rotate_if_needed(file_path: &str, options: RotateOptions) -> Res<bool> {
    let Some(info) = fs::optional(fs::stat(file_path).await)? else { return Ok(false) };
    if info.size < options.max_bytes {
        return Ok(false);
    }
    // Shift .N-1 → .N, .N-2 → .N-1, ...
    for index in (1..options.keep_count).rev() {
        rename_if_present(&format!("{file_path}.{index}"), &format!("{file_path}.{}", index + 1)).await?;
    }
    rename_if_present(file_path, &format!("{file_path}.1")).await?;

    // Best effort cleanup of rotations beyond keep_count.
    let directory = tb_js::path::dirname(file_path);
    let prefix = format!("{}.", tb_js::path::basename(file_path));
    for entry in fs::names(&directory).await.unwrap_or_default() {
        let Some(number) = entry.strip_prefix(&prefix).filter(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())) else { continue };
        if number.parse().unwrap_or(u32::MAX) > options.keep_count && files::unlink(&join(&directory, &entry)).await.is_err() {
            break;
        }
    }
    Ok(true)
}

pub const APPEND_ROTATION_PROBE_INTERVAL: u64 = 200;

/// Cheap size-probe rotation for append-by-path logs (audit/timeline). Stats
/// the file on the FIRST append this process makes and every Nth append after
/// that, so a long-running service rotates an over-cap log during runtime
/// instead of only at the next restart.
pub async fn rotate_on_append_if_needed(file_path: &str, options: RotateOptions, probe_interval: u64) -> Res<bool> {
    thread_local!(static APPEND_COUNTS: RefCell<HashMap<String, u64>> = RefCell::default());
    let count = APPEND_COUNTS.with_borrow_mut(|counts| {
        let count = counts.entry(file_path.to_owned()).or_default();
        *count += 1;
        *count
    });
    if count != 1 && !count.is_multiple_of(probe_interval) {
        return Ok(false);
    }
    rotate_if_needed(file_path, options).await
}

const STRUCTURED_INSTANCE_LOG_FILES: [&str; 3] = ["audit.log.jsonl", "timeline.log.jsonl", "service.lifecycle.log.jsonl"];
const PROCESS_INSTANCE_LOG_FILES: [&str; 2] = ["service.stdout.log", "service.stderr.log"];

async fn rotate_instance_log_files(state_dir: &str, names: impl IntoIterator<Item = &str>, options: RotateOptions) -> Res<Vec<String>> {
    let mut rotated = Vec::new();
    for name in names {
        let file = join(state_dir, name);
        if rotate_if_needed(&file, options).await? {
            rotated.push(file);
        }
    }
    Ok(rotated)
}

/// Rotate append-by-path logs from inside the service process. This deliberately
/// excludes stdout/stderr because those file descriptors may already be open.
pub async fn rotate_instance_structured_logs(state_dir: &str, options: RotateOptions) -> Res<Vec<String>> {
    rotate_instance_log_files(state_dir, STRUCTURED_INSTANCE_LOG_FILES, options).await
}

/// Rotate all standard instance log files before spawning the service process.
pub async fn rotate_instance_logs(state_dir: &str, options: RotateOptions) -> Res<Vec<String>> {
    rotate_instance_log_files(state_dir, STRUCTURED_INSTANCE_LOG_FILES.into_iter().chain(PROCESS_INSTANCE_LOG_FILES), options).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{list, local, temp};

    const SMALL: RotateOptions = RotateOptions { max_bytes: 8, keep_count: 2 };

    #[test]
    fn only_removes_numbered_rotations_of_the_exact_log_filename() {
        local(async {
            for (name, unrelated) in [("audit.log.jsonl", "auditXlogYjsonl.7"), ("audit[prod]+(1).log", "auditprod1Xlog.7")] {
                let root = temp("rotation");
                let file = root.join(name);
                std::fs::write(&file, "rotate me").unwrap();
                for suffix in ["1", "7", "7x", "99999999999999999999"] {
                    std::fs::write(format!("{file}.{suffix}"), suffix).unwrap();
                }
                std::fs::write(root.join(unrelated), "keep me").unwrap();
                assert!(rotate_if_needed(&file, SMALL).await.unwrap());
                let mut expected = vec![format!("{name}.1"), format!("{name}.2"), format!("{name}.7x"), unrelated.to_owned()];
                expected.sort();
                assert_eq!(list(root.path()), expected);
                assert_eq!(std::fs::read_to_string(format!("{file}.1")).unwrap(), "rotate me");
                assert_eq!(std::fs::read_to_string(format!("{file}.2")).unwrap(), "1");
            }
        });
    }

    #[test]
    fn rotates_structured_logs_in_process_and_all_logs_before_a_start() {
        local(async {
            let root = temp("rotation-all");
            let names = ["audit.log.jsonl", "timeline.log.jsonl", "service.lifecycle.log.jsonl", "service.stdout.log", "service.stderr.log"];
            for name in names {
                std::fs::write(root.join(name), "a".repeat(32)).unwrap();
            }
            let paths = |names: &[&str]| names.iter().map(|name| root.join(name)).collect::<Vec<_>>();
            assert_eq!(rotate_instance_structured_logs(root.path(), SMALL).await.unwrap(), paths(&names[..3]));
            assert_eq!(rotate_instance_logs(root.path(), SMALL).await.unwrap(), paths(&names[3..]));
        });
    }

    #[test]
    fn probes_on_the_first_append_and_then_at_every_interval() {
        local(async {
            let root = temp("rotation-probe");
            let file = root.join("probe.log.jsonl");
            std::fs::write(&file, "ok").unwrap();
            assert!(!rotate_on_append_if_needed(&file, SMALL, 3).await.unwrap());
            std::fs::write(&file, "y".repeat(32)).unwrap();
            assert!(!rotate_on_append_if_needed(&file, SMALL, 3).await.unwrap());
            assert!(rotate_on_append_if_needed(&file, SMALL, 3).await.unwrap());
            assert_eq!(std::fs::read_to_string(format!("{file}.1")).unwrap(), "y".repeat(32));
            let first = root.join("first.log.jsonl");
            std::fs::write(&first, "x".repeat(32)).unwrap();
            assert!(rotate_on_append_if_needed(&first, SMALL, 100).await.unwrap());
            assert!(!std::path::Path::new(&first).exists());
        });
    }
}

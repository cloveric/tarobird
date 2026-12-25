//! Sessions that Claude and Antigravity left on this computer.
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

use tb_engine_api::Locale;
use tb_js::json::{ValueExt, parse};
use tb_js::path::{is_absolute, join};
use tb_js::string::{head16, is_uuid, trim};
use tb_js::{JsError, Res, bail, blocking, fs, re, time};

use crate::files_io::{open_no_follow, stat_file};
use tb_engine_kit::env::Env;
use tb_locale::host_t;

#[derive(Clone, Debug, PartialEq)]
pub struct ScannedSession {
    pub session_id: String,
    pub dir_name: String,
    pub workspace_path: Option<String>,
    /// Milliseconds since 1970.
    pub modified_at: i64,
    pub display_name: String,
}

pub const MAX_FORMATTED_ANTIGRAVITY_CONVERSATIONS: usize = 20;

fn resolve_home_dir(env: &Env) -> &str {
    let names = if cfg!(windows) { ["USERPROFILE", "HOME"] } else { ["HOME", "USERPROFILE"] };
    names.iter().find_map(|name| env.get(name)).unwrap_or("/")
}

fn resolve_antigravity_log_dir(env: &Env) -> String {
    join(&[resolve_home_dir(env), ".gemini", "antigravity-cli", "log"])
}

fn resolve_claude_projects_dir(env: &Env) -> String {
    match trim(env.get("CLAUDE_CONFIG_DIR").unwrap_or("")) {
        "" => join(&[resolve_home_dir(env), ".claude", "projects"]),
        explicit => join(&[explicit, "projects"]),
    }
}

/// Bounded transcript metadata, never the whole (potentially GiB) session.
/// Guessed cwd paths are not checked: they can be on an unavailable external
/// disk, blocking all commands in the Bot while the OS waits for approval.
/// `None` in place of the result means that the file is gone or a link.
async fn claude_workspace(file: String, session_id: String) -> Res<Option<Option<String>>> {
    let work = move || read_workspace(&file, &session_id).map_err(|error| (error.message().to_owned(), error.code().map(str::to_owned)));
    let result = blocking(work).await?;
    match result {
        Ok(workspace) => Ok(Some(workspace)),
        Err((_, Some(code))) if code == "ENOENT" || code == "ELOOP" => Ok(None),
        Err((message, Some(code))) => Err(JsError::new(message).with_code(code)),
        Err((message, None)) => bail!("{message}"),
    }
}

fn read_workspace(path: &str, session_id: &str) -> Res<Option<String>> {
    const BYTES: u64 = 256 * 1024;
    let mut file = open_no_follow(path)?;
    let info = stat_file(&file)?;
    if !info.is_file {
        return Ok(None);
    }
    let tail = info.size.saturating_sub(BYTES);
    for offset in if tail > 0 { vec![0, tail] } else { vec![0] } {
        let mut data = Vec::new();
        file.seek(SeekFrom::Start(offset))?;
        (&mut file).take(BYTES.min(info.size)).read_to_end(&mut data)?;
        let text = String::from_utf8_lossy(&data);
        // The first line of the tail may begin in the middle of its JSON.
        for line in text.split('\n').skip(usize::from(offset > 0)) {
            // Partial or unrelated lines are not metadata.
            let Ok(entry) = parse(line) else { continue };
            if entry.str_prop("sessionId") != Some(session_id) {
                continue;
            }
            if let Some(cwd) = entry.str_prop("cwd").filter(|cwd| !cwd.contains('\0') && (is_absolute(cwd) || is_windows_absolute(cwd))) {
                return Ok(Some(cwd.to_owned()));
            }
        }
    }
    Ok(None)
}

/// `path.win32.isAbsolute(path)`
fn is_windows_absolute(path: &str) -> bool {
    re!(r"^(?:[\\/]|[a-zA-Z]:[\\/])").test(path)
}

/// Exact local ID lookup has no recency window and never follows caller paths.
pub async fn find_claude_session(session_id: &str) -> Res<Option<ScannedSession>> {
    find_claude_session_in(&Env::current(), session_id).await
}

async fn find_claude_session_in(env: &Env, session_id: &str) -> Res<Option<ScannedSession>> {
    if !is_uuid(session_id) {
        return Ok(None);
    }
    let (root, session_id) = (resolve_claude_projects_dir(env), session_id.to_lowercase());
    let Some(dirs) = fs::optional(fs::read_dir(&root).await)? else { return Ok(None) };
    let mut found = None;
    for dir in dirs {
        if !dir.is_dir || dir.is_symlink {
            continue;
        }
        let file = join(&[&root, &dir.name, &format!("{session_id}.jsonl")]);
        let info = match fs::lstat(&file).await {
            Ok(info) if info.is_file => info,
            Ok(_) => continue,
            Err(error) if matches!(error.code(), Some("ENOENT" | "ELOOP")) => continue,
            Err(error) => return Err(error),
        };
        let Some(workspace_path) = claude_workspace(file, session_id.clone()).await? else { continue };
        if found.is_some() {
            bail!("claude_session_ambiguous");
        }
        let display_name = extract_display_name(&dir.name);
        found = Some(ScannedSession { session_id: session_id.clone(), dir_name: dir.name, workspace_path, modified_at: info.mtime_ms as i64, display_name });
    }
    Ok(found)
}

fn extract_display_name(dir_name: &str) -> String {
    let mut rest = dir_name.chars();
    rest.next();
    let parts: Vec<&str> = rest.as_str().split('-').filter(|part| !part.is_empty()).collect();
    match parts.iter().position(|part| *part == "projects") {
        Some(index) if index + 1 < parts.len() => parts[index + 1..].join("-"),
        _ => parts.last().map_or_else(|| dir_name.to_owned(), |part| (*part).to_owned()),
    }
}

fn format_time_ago(ms: i64) -> String {
    match ms.div_euclid(60_000) {
        minutes if minutes < 1 => "<1m ago".to_owned(),
        minutes if minutes < 60 => format!("{minutes}m ago"),
        minutes => format!("{}h{}m ago", minutes / 60, minutes % 60),
    }
}

fn session_lines(sessions: &[ScannedSession]) -> impl Iterator<Item = String> {
    let now = time::now_ms();
    (1..).zip(sessions).map(move |(number, session)| {
        let ScannedSession { session_id, modified_at, display_name, .. } = session;
        format!("{number}. [{display_name}] {}… ({})", head16(session_id, 8), format_time_ago(now - modified_at))
    })
}

pub fn format_session_list(sessions: &[ScannedSession], locale: Locale) -> String {
    if sessions.is_empty() {
        return host_t(locale, "最近 1 小时内没有找到本地 session。", &[]);
    }
    let mut lines = vec![host_t(locale, "最近的本地 session：", &[])];
    lines.extend(session_lines(sessions));
    lines.push(host_t(locale, "\n回复 /resume <编号> 继续该 session。", &[]));
    lines.join("\n")
}

pub fn format_antigravity_conversation_list(sessions: &[ScannedSession], locale: Locale) -> String {
    if sessions.is_empty() {
        return host_t(locale, "最近 24 小时内没有找到 Antigravity conversation。", &[]);
    }
    let visible = &sessions[..sessions.len().min(MAX_FORMATTED_ANTIGRAVITY_CONVERSATIONS)];
    let mut lines = vec![host_t(locale, "最近的 Antigravity conversation：", &[])];
    lines.extend(session_lines(visible));
    if sessions.len() > visible.len() {
        lines.push(host_t(locale, "…仅显示最近 {0} / {1} 个。", &[visible.len().into(), sessions.len().into()]));
    }
    lines.push(host_t(locale, "\n回复 /resume <编号> 绑定该 conversation。", &[]));
    lines.join("\n")
}

/// The time from which on files count, as `Stat::mtime_ms`.
fn cutoff(hours_ago: f64) -> f64 {
    time::now_ms() as f64 - hours_ago * 3_600_000.0
}

fn newest_first(sessions: &mut [ScannedSession]) {
    sessions.sort_by_key(|session| std::cmp::Reverse(session.modified_at));
}

/// Session files under ~/.claude/projects/ modified within the given hours,
/// newest first.
pub async fn scan_recent_claude_sessions(hours_ago: f64) -> Vec<ScannedSession> {
    scan_recent_claude_sessions_in(&Env::current(), hours_ago).await
}

async fn scan_recent_claude_sessions_in(env: &Env, hours_ago: f64) -> Vec<ScannedSession> {
    let (projects, cutoff) = (resolve_claude_projects_dir(env), cutoff(hours_ago));
    let mut results = Vec::new();
    for directory in fs::read_dir(&projects).await.unwrap_or_default() {
        if !directory.is_dir || directory.is_symlink {
            continue;
        }
        let path = join(&[&projects, &directory.name]);
        for file in fs::names(&path).await.unwrap_or_default() {
            let Some(session_id) = file.strip_suffix(".jsonl") else { continue };
            let file = join(&[&path, &file]);
            let Ok(info) = fs::lstat(&file).await else { continue };
            if info.mtime_ms < cutoff || !info.is_file {
                continue;
            }
            let Ok(Some(workspace_path)) = claude_workspace(file, session_id.to_owned()).await else { continue };
            results.push(ScannedSession {
                session_id: session_id.to_owned(),
                dir_name: directory.name.clone(),
                workspace_path,
                modified_at: info.mtime_ms as i64,
                display_name: extract_display_name(&directory.name),
            });
        }
    }
    newest_first(&mut results);
    results
}

/// Recent conversation IDs in the logs of the Antigravity CLI. It has no
/// structured conversation index yet, so this reads the same
/// `conversation=...` log line that automatic binding relies on.
pub async fn scan_recent_antigravity_conversations(hours_ago: f64) -> Vec<ScannedSession> {
    scan_recent_antigravity_conversations_in(&Env::current(), hours_ago).await
}

async fn scan_recent_antigravity_conversations_in(env: &Env, hours_ago: f64) -> Vec<ScannedSession> {
    let (logs, cutoff) = (resolve_antigravity_log_dir(env), cutoff(hours_ago));
    let pattern = re!(r"\bconversation=([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})\b");
    let mut results: Vec<ScannedSession> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for name in fs::names(&logs).await.unwrap_or_default() {
        if !name.starts_with("cli-") || !name.ends_with(".log") {
            continue;
        }
        let file = join(&[&logs, &name]);
        let Ok(info) = fs::stat(&file).await else { continue };
        if !info.is_file || info.mtime_ms < cutoff {
            continue;
        }
        let Ok(text) = fs::read_text(&file).await else { continue };
        let modified_at = info.mtime_ms as i64;
        for found in pattern.find_iter(&text) {
            let session_id = found.at(1).to_lowercase();
            if let Some(known) = positions.get(&session_id).and_then(|index| results.get_mut(*index)) {
                known.modified_at = known.modified_at.max(modified_at);
                continue;
            }
            positions.insert(session_id.clone(), results.len());
            results.push(ScannedSession {
                display_name: format!("conversation {}", head16(&session_id, 8)),
                session_id,
                dir_name: "antigravity".to_owned(),
                workspace_path: None,
                modified_at,
            });
        }
    }
    newest_first(&mut results);
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Temp, local};
    use std::time::{Duration, SystemTime};

    const ID: &str = "11111111-2222-4333-8444-555555555555";

    fn claude(root: &Temp) -> Env {
        [("CLAUDE_CONFIG_DIR", root.0.as_str()), ("HOME", "/nowhere")].into_iter().collect()
    }
    fn age(file: &str, hours: u64) {
        let time = SystemTime::now() - Duration::from_secs(hours * 3600);
        std::fs::File::options().write(true).open(file).unwrap().set_modified(time).unwrap();
    }

    #[test]
    fn homes_are_found_in_their_order() {
        let env = |entries: &[(&str, &str)]| entries.iter().copied().collect::<Env>();
        assert_eq!(resolve_claude_projects_dir(&env(&[("USERPROFILE", "/u")])), "/u/.claude/projects");
        assert_eq!(resolve_claude_projects_dir(&env(&[("CLAUDE_CONFIG_DIR", " /c "), ("HOME", "/h")])), "/c/projects");
        assert_eq!(resolve_antigravity_log_dir(&env(&[])), "/.gemini/antigravity-cli/log");
    }

    #[test]
    fn finds_an_old_huge_transcript_from_its_edges() {
        local(async {
            let root = Temp::new();
            let env = claude(&root);
            assert_eq!(find_claude_session_in(&env, ID).await.unwrap(), None);
            let line = format!("{{\"type\":\"user\",\"sessionId\":\"{ID}\",\"cwd\":\"/Volumes/unavailable/a-b\"}}\n");
            let file = root.write(&format!("projects/-Volumes-unavailable-a-b/{ID}.jsonl"), &line);
            std::fs::File::options().write(true).open(&file).unwrap().set_len(1_200_000_000).unwrap();
            age(&file, 9000);
            assert!(scan_recent_claude_sessions_in(&env, 1.0).await.is_empty());
            let found = find_claude_session_in(&env, &ID.to_uppercase()).await.unwrap().unwrap();
            assert_eq!((found.session_id.as_str(), found.workspace_path.as_deref(), found.display_name.as_str()), (ID, Some("/Volumes/unavailable/a-b"), "b"));
            for other in ["../../private", "11111111-1111-1111-1111-111111111111"] {
                assert_eq!(find_claude_session_in(&env, other).await.unwrap(), None);
            }
            root.write(&format!("projects/duplicate/{ID}.jsonl"), &line);
            assert_eq!(find_claude_session_in(&env, ID).await.unwrap_err().message(), "claude_session_ambiguous");
        });
    }

    #[test]
    fn metadata_near_the_end_counts_and_that_of_others_does_not() {
        local(async {
            let root = Temp::new();
            let env = claude(&root);
            let name = format!("projects/-Users-me-projects-my-app/{ID}.jsonl");
            let filler = format!("{}\n", "x".repeat(1000)).repeat(600);
            let file = root.write(&name, format!("{{\"sessionId\":\"other\",\"cwd\":\"/wrong\"}}\n{{\"sessionId\":\"{ID}\",\"cwd\":\"relative\"}}\nnull\n{filler}{{\"sessionId\":\"{ID}\",\"cwd\":\"C:\\\\work\"}}\n{{\"sessionId\""));
            let found = scan_recent_claude_sessions_in(&env, 1.0).await;
            assert_eq!((found[0].workspace_path.as_deref(), found[0].display_name.as_str()), (Some("C:\\work"), "my-app"));
            root.write(&name, filler);
            assert_eq!(find_claude_session_in(&env, ID).await.unwrap().unwrap().workspace_path, None);
            #[cfg(unix)]
            {
                let link = "11111111-1111-1111-1111-111111111111";
                std::os::unix::fs::symlink(&file, root.path(&format!("projects/-Users-me-projects-my-app/{link}.jsonl"))).unwrap();
                assert_eq!(find_claude_session_in(&env, link).await.unwrap(), None);
                assert_eq!(scan_recent_claude_sessions_in(&env, 1.0).await.len(), 1);
            }
            let newer = root.write("projects/-x/22222222-2222-4333-8444-555555555555.jsonl", "");
            age(&file, 0);
            std::fs::File::options().write(true).open(&newer).unwrap().set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
            root.write("projects/-x/notes.txt", "");
            let order: Vec<String> = scan_recent_claude_sessions_in(&env, 1.0).await.into_iter().map(|session| session.dir_name).collect();
            assert_eq!(order, ["-x", "-Users-me-projects-my-app"]);
        });
    }

    #[test]
    fn antigravity_conversations_come_from_recent_logs() {
        local(async {
            let root = Temp::new();
            let env: Env = [("HOME", root.0.as_str())].into_iter().collect();
            assert!(scan_recent_antigravity_conversations_in(&env, 24.0).await.is_empty());
            let logs = ".gemini/antigravity-cli/log";
            let line = |id: &str| format!("I0520 09:59:13 printmode.go:130] Print mode: conversation={id}, sending message\n");
            let (first, second) = ("AAAAAAAA-bbbb-cccc-dddd-eeeeeeeeeeee", "ffffffff-1111-2222-3333-444444444444");
            root.write(&format!("{logs}/cli-1.log"), line(first) + &line(second) + &line(first));
            let old = root.write(&format!("{logs}/cli-0.log"), line(second) + &line("00000000-1111-2222-3333-444444444444"));
            age(&old, 5);
            age(&root.write(&format!("{logs}/cli-old.log"), line("99999999-1111-2222-3333-444444444444")), 30);
            root.write(&format!("{logs}/other.log"), line("88888888-1111-2222-3333-444444444444"));
            let found = scan_recent_antigravity_conversations_in(&env, 24.0).await;
            let mut ids: Vec<&str> = found.iter().map(|session| session.session_id.as_str()).collect();
            assert_eq!(ids.pop(), Some("00000000-1111-2222-3333-444444444444"));
            ids.sort_unstable();
            assert_eq!(ids, [first.to_lowercase(), second.to_owned()]);
            assert!(found.iter().any(|session| session.display_name == "conversation aaaaaaaa" && session.dir_name == "antigravity"));
        });
    }

    #[test]
    fn lists_are_numbered_and_bounded() {
        let session = |index: i64| ScannedSession {
            session_id: format!("{index:08}-bbbb-cccc-dddd-eeeeeeeeeeee"),
            dir_name: "antigravity".into(),
            workspace_path: None,
            modified_at: time::now_ms() - index * 60_000,
            display_name: format!("conversation {index:08}"),
        };
        let sessions: Vec<_> = (0..25).map(session).collect();
        let text = format_antigravity_conversation_list(&sessions, Locale::En);
        for part in [
            "Recent Antigravity conversations:",
            "…showing 20 of 25 most recent.",
            "20. [conversation 00000019] 00000019… (19m ago)",
            "\n\nReply /resume <number> to attach that conversation.",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        assert!(!text.contains("21. "));
        assert_eq!(format_session_list(&[], Locale::Zh), "最近 1 小时内没有找到本地 session。");
        assert!(format_session_list(&[session(125)], Locale::Zh).starts_with("最近的本地 session：\n1. [conversation 00000125] 00000125… (2h5m ago)\n\n回复"));
        assert!(format_session_list(&[session(0)], Locale::En).contains("(<1m ago)"));
    }
}

//! `src/codex/generated-files.ts`
use std::collections::HashSet;

use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Value, fs, re};

use crate::paths::HOST;

fn is_image_file(path: &str) -> bool {
    re!(r"\.(?:png|jpe?g|webp|gif)$", "i").test(path)
}

pub fn send_image_tag(file_path: &str) -> String {
    format!("[send-image:{file_path}]")
}

pub fn append_unique_send_image_tag(text: &str, file_path: &str) -> String {
    append_line(text, trim(text), &send_image_tag(file_path))
}

/// The tag as a new last line of `start`, or `text` as it is when the tag is
/// already there.
fn append_line(text: &str, start: &str, tag: &str) -> String {
    if text.contains(tag) {
        text.to_owned()
    } else if start.is_empty() {
        tag.to_owned()
    } else {
        format!("{start}\n{tag}")
    }
}

/// Turns an explicit "saved …" line of a finished process into a delivery tag.
/// Deliberately narrower than finding paths in general: only regular,
/// non-hidden files inside the workspace and with a known output type count.
/// The channel's delivery still checks sandbox, credentials, size and MIME
/// type before it sends anything.
pub async fn append_saved_artifact_delivery_tags(text: &str, workspace_path: &str) -> String {
    let candidates = extract_saved_artifact_candidates(text);
    if candidates.is_empty() {
        return text.to_owned();
    }
    let Ok(workspace_root) = fs::realpath(workspace_path).await else { return text.to_owned() };

    let mut next = trim(text).to_owned();
    let mut seen = HashSet::new();
    for candidate in candidates {
        let Some(resolved) = fs::realpath(&candidate).await.ok().filter(|resolved| !seen.contains(resolved)) else { continue };
        let relative = HOST.relative(&workspace_root, &resolved);
        let mut segments = relative.split(HOST.sep());
        // A leading ".." is hidden by the same rule.
        if relative.is_empty() || HOST.is_absolute(&relative) || segments.any(|segment| segment.starts_with('.')) {
            continue;
        }
        if !fs::stat(&resolved).await.is_ok_and(|info| info.is_file) {
            continue;
        }
        let kind = if is_image_file(&resolved) { "image" } else { "file" };
        seen.insert(resolved);
        next = append_line(&next, &next, &format!("[send-{kind}:{candidate}]"));
    }
    next
}

fn extract_saved_artifact_candidates(text: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    for line in re!(r"\r?\n").split(text) {
        let found = re!(
            r"^\s*(?:saved|wrote|written|created|generated|exported)(?:\s+(?:image|file|chart|plot|report|output))?(?:\s+(?:to|at))?\s*[:：]?\s*(.+?)\s*$",
            "i"
        )
        .exec(line)
        .or_else(|| {
            re!(r"^\s*(?:(?:结果|图片|文件|图表|图像|报告|输出)\s*)?(?:已)?(?:保存|写入|生成|导出|输出)(?:\s*(?:图片|文件|图表|图像|报告|结果))?\s*(?:到|至|为)?\s*[:：]?\s*(.+?)\s*$").exec(line)
        });
        let Some(found) = found else { continue };
        let candidate = unwrap_saved_path(found.at(1));
        let deliverable = is_image_file(candidate) || re!(r"\.(?:csv|tsv|pdf|docx?|xlsx?|pptx?|html?|zip)$", "i").test(candidate);
        if deliverable && HOST.is_absolute(candidate) && !candidate.contains('\0') {
            candidates.push(candidate.to_owned());
        }
    }
    candidates
}

fn unwrap_saved_path(value: &str) -> &str {
    let candidate = trim(value).trim_end_matches(['.', ',', ';', '，', '。', '；']);
    ['"', '\'', '`'].iter().find_map(|quote| candidate.strip_prefix(*quote)?.strip_suffix(*quote)).map_or(candidate, trim)
}

pub fn extract_generated_image_path(value: &Value) -> Option<String> {
    generated_image_path(value, 0, false).map(str::to_owned)
}

fn generated_image_path(value: &Value, depth: usize, generated: bool) -> Option<&str> {
    if depth > 6 {
        return None;
    }
    let record = match value {
        Value::String(path) => return Some(path.as_str()).filter(|path| generated && is_deliverable_image(path)),
        Value::Array(items) => return items.iter().find_map(|item| generated_image_path(item, depth + 1, generated)),
        Value::Object(record) => record,
        _ => return None,
    };
    let generated = generated || ["type", "subtype"].iter().any(|key| is_image_type(value.str_prop(key).unwrap_or("")));
    let direct = |keys: &[&str]| keys.iter().find_map(|key| value.str_prop(key).filter(|path| is_deliverable_image(path)));
    direct(&["saved_path", "savedPath"]).or_else(|| if generated { direct(&["path", "file_path", "filePath"]) } else { None }).or_else(|| {
        ["payload", "item", "result", "results", "output", "content", "data"]
            .iter()
            .find_map(|key| generated_image_path(record.get(*key)?, depth + 1, generated))
    })
}

fn is_deliverable_image(path: &str) -> bool {
    HOST.is_absolute(path) && is_image_file(trim(path))
}

fn is_image_type(name: &str) -> bool {
    re!("image[_-]?generation|imageGeneration|output[_-]?image|generated[_-]?image", "i").test(name)
}

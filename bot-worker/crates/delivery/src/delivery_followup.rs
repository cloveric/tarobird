//! `src/core/delivery-followup.ts`: whether an answer really sends the files it
//! speaks of, and the second turn that repairs it.
use std::collections::HashSet;

use tb_engine_api::Locale;
use tb_engine_kit::env::Env;
use tb_js::json::stringify;
use tb_js::string::{len16, trim};
use tb_js::{Regex, Value, obj, re};
use tb_locale::host_t;
use tb_media::delivery_preflight::{
    CoreDeliveryPreflightInput, CoreFileRejectReason, CoreSendArtifact, CoreSendPathKind, CoreSendToolName, extract_whole_response_file_block,
    is_core_send_tool_name, normalize_core_send_tool, preflight_core_delivery_path, preflight_core_inline_file, resolve_core_delivery_roots,
    resolve_reply_artifact_path,
};
use tb_media::shared::delivery_tags::{
    extract_delivery_tag_matches, extract_invalid_delivery_pseudo_tag_matches, strip_delivery_tags, strip_invalid_delivery_pseudo_tags,
};
use tb_media::shared::tool_tags::{
    ToolTagMatch, extract_core_tool_tag_matches, is_malformed_core_attachment_directive, parse_core_tool_tag_payload, strip_core_tool_tag_matches,
};

use crate::delivery::caption_for_core_image;

const DELIVERY_FOLLOWUP_MAX_CHARS: usize = 160;
const MIB: u64 = 1024 * 1024;
/// `CORE_FILE_UPLOAD_MAX_BYTES`. The App accepts larger files, but the texts of
/// the original name Feishu's limit in every channel.
const UPLOAD_LIMIT_MIB: u64 = 26;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DirectiveIssueReason {
    /// The directive cannot be read, so there is no path to check.
    InvalidDirective,
    Rejected(CoreFileRejectReason),
}

impl DirectiveIssueReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidDirective => "invalid-directive",
            Self::Rejected(reason) => reason.as_str(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeliveryDirectiveIssue {
    pub path: String,
    pub kind: Option<CoreSendPathKind>,
    pub caption: Option<String>,
    pub reason: DirectiveIssueReason,
    pub real_path: Option<String>,
    pub file_bytes: Option<u64>,
    pub workspace_root: Option<String>,
}

impl DeliveryDirectiveIssue {
    fn invalid(path: impl Into<String>) -> Self {
        let reason = DirectiveIssueReason::InvalidDirective;
        Self { path: path.into(), kind: None, caption: None, reason, real_path: None, file_bytes: None, workspace_root: None }
    }

    fn is_invalid(&self) -> bool {
        self.reason == DirectiveIssueReason::InvalidDirective
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcceptedArtifact {
    pub path: String,
    pub kind: CoreSendPathKind,
    pub caption: Option<String>,
    pub file_identity: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeliveryDirectivePreflight {
    pub saw_directive: bool,
    pub artifact_count: usize,
    pub issues: Vec<DeliveryDirectiveIssue>,
    pub accepted_artifacts: Vec<AcceptedArtifact>,
    pub delivery_messages: Vec<String>,
}

/// A short user turn that checks or disputes a prior file/image delivery. Keep
/// this deliberately narrow: ordinary discussions that quote delivery wording
/// must not trigger an extra engine turn.
pub fn is_core_delivery_followup_request(text: &str) -> bool {
    // Collapsing white space can only shorten the text, but the original looks at
    // the limit afterwards. This spares the patterns a long message.
    let normalized = re!(r"\s+").replace_all(trim(text), " ");
    if normalized.is_empty() || len16(&normalized) > DELIVERY_FOLLOWUP_MAX_CHARS {
        return false;
    }
    thread_local!(static PATTERNS: Vec<Regex> = followup_patterns());
    PATTERNS.with(|patterns| patterns.iter().any(|pattern| pattern.test(&normalized)))
}

/// Kept STRICTLY whole-message (every pattern is anchored). An unanchored
/// "没收到|没看到" matched any sentence containing those words — "我没看到
/// config.json 里有这个字段" then triggered the guard, suppressed the streamed
/// answer, and could replace a correct reply with a blocked-claim notice.
/// Widening happens only inside the anchors: which NOUNS count as an artifact,
/// and which modifiers may sit next to them.
fn followup_patterns() -> Vec<Regex> {
    const NOUN: &str = "(?:图片|图|照片|截图|文件|附件|结果|报告|文档|资料|表格|压缩包|视频|音频|录音|它|它们\
        |\\S*\\.(?:docx?|xlsx?|pptx?|pdf|png|jpe?g|gif|webp|zip|csv|md|txt|mp4|mp3|m4a|wav)\
        |docx?|xlsx?|pptx?|pdf|png|jpe?g|zip|csv)";
    const MODIFIER: &str = "(?:那个|这个|那份|这份|那张|这张|刚才|刚刚|之前|上面|新|你(?:刚)?(?:发|发来|发过来)|我要的|说的)的? ?";
    const NEGATION: &str = "(?:还)?(?:没|没有|未)(?:收到|看到|看见)";
    const SUBJECT: &str = "(?:我(?:这边)?|这边|咱们)?";
    const TAIL: &str = "(?:了|啊|呀|呢|吧)?[？?!！。.]?";
    const ENGLISH_NOUN: &str = "(?:file|files|image|images|photo|photos|attachment|attachments|report|doc|document|documents)";
    let modified = format!("(?:{MODIFIER})*");
    vec![
        // Bare status questions: 好了吗 / 图呢 / 再发一次
        Regex::new(
            "^(?:好了吗|好了没|完成了吗|完成了没|发了吗|发了没|发出来了吗|发出来没|图片呢|图呢|文件呢|附件呢|结果呢|再发(?:一次|一遍|一下)?|重新发(?:一次|一遍|一下)?)[？?!！。.]?$",
            "u",
        ),
        // Direct artifact requests: 图给我看看 / 把文件发我 / 给我看看图片.
        // These are delivery follow-ups even without an explicit "没收到" phrase.
        Regex::new(&format!("^(?:把|将)?{modified}{NOUN}(?:给我|让我)(?:看(?:看|一下)?|瞧瞧){TAIL}$"), "u"),
        Regex::new(&format!("^(?:把|将)?{modified}{NOUN}(?:发|传)(?:给)?我(?:看(?:看|一下)?|瞧瞧)?{TAIL}$"), "u"),
        Regex::new(&format!("^(?:给我|让我)(?:看(?:看|一下)?|瞧瞧){modified}{NOUN}{TAIL}$"), "u"),
        // Negation first: (怎么)(我)没收到(那个)(文件) — noun optional, so "我没有收到" still matches.
        Regex::new(&format!("^(?:怎么|为什么|为啥)?{SUBJECT}{NEGATION}{modified}(?:{NOUN})?{TAIL}$"), "u"),
        // Noun first: (刚才的)(图)(我)没收到 — the other common word order.
        Regex::new(&format!("^(?:怎么|为什么|为啥)?{modified}{NOUN}{SUBJECT}{NEGATION}{TAIL}$"), "u"),
        // Noun + explicit complaint: 图片在哪 / 文件没发
        Regex::new(&format!("^{modified}{NOUN}.{{0,6}}(?:在哪|在哪里|没发|没发出来|没收到|没看到|没看见){TAIL}$"), "u"),
        // English parity with the Chinese patterns: same artifact nouns, same
        // optional modifiers. Still whole-message anchored, so "i did not see the
        // error in the log" stays out.
        Regex::new("^(?:is it done|done yet|sent yet|any luck)[?!.]?$", "i"),
        Regex::new(&format!("^(?:did|didn't) you (?:send|upload|share) (?:it|them|the )?{ENGLISH_NOUN}?[?!.]?$"), "i"),
        Regex::new(&format!("^where (?:is|are) (?:the |my |that |those )?{ENGLISH_NOUN}[?!.]?$"), "i"),
        Regex::new(
            &format!(
                "^(?:i |we )?(?:did not|didn't|haven't|have not|never) (?:receive|receive[d]?|see|seen|get|got) (?:it|them|any of them|the |that |those |your )?{ENGLISH_NOUN}?[?!.]?$"
            ),
            "i",
        ),
        Regex::new(
            "^(?:the |that )?(?:file|files|image|images|attachment|attachments|report)\\s+(?:never (?:arrived|came)|(?:did not|didn't) (?:arrive|come|show up)|(?:is|are) missing)[?!.]?$",
            "i",
        ),
    ]
}

pub fn core_delivery_followup_instruction(text: &str) -> Option<&'static str> {
    is_core_delivery_followup_request(text).then_some(
        "Delivery follow-up for THIS turn: verify platform delivery, not session memory. Never say prior files/images were sent and never tell the user to scroll up unless this response itself repeats every intended artifact using exact [send-image:/absolute/path], [send-file:/absolute/path], or send.* tags after checking each path exists. If work is unfinished or files are missing, state the exact status instead.",
    )
}

/// Checks everything that `text` would send, with the rules of the sender.
pub async fn preflight_core_response_delivery_directives(text: &str, context: &CoreDeliveryPreflightInput) -> DeliveryDirectivePreflight {
    if let Some(file) = extract_whole_response_file_block(text) {
        let issue = preflight_core_inline_file(&file).err().map(|(reason, file_bytes)| DeliveryDirectiveIssue {
            kind: Some(CoreSendPathKind::File),
            reason: DirectiveIssueReason::Rejected(reason),
            file_bytes: Some(file_bytes),
            ..DeliveryDirectiveIssue::invalid(file.file_name)
        });
        return DeliveryDirectivePreflight { saw_directive: true, artifact_count: 1, issues: issue.into_iter().collect(), ..Default::default() };
    }

    // Collect every artifact across BOTH legacy and structured syntax before
    // deciding. Returning after the first valid group let a good file conceal a
    // second missing file in another tag family.
    let mut artifacts: Vec<CoreSendArtifact> = extract_delivery_tag_matches(text)
        .into_iter()
        .map(|found| CoreSendArtifact {
            caption: if found.prefer_photo { caption_for_core_image(text, found.index) } else { None },
            kind: if found.prefer_photo { CoreSendPathKind::Image } else { CoreSendPathKind::File },
            path: found.path,
        })
        .collect();
    let mut checked = DeliveryDirectivePreflight { saw_directive: !artifacts.is_empty(), ..Default::default() };
    for _ in extract_invalid_delivery_pseudo_tag_matches(text) {
        checked.saw_directive = true;
        checked.issues.push(DeliveryDirectiveIssue::invalid("send.*"));
    }
    for found in extract_core_tool_tag_matches(text) {
        let Ok(tool) = parse_core_tool_tag_payload(&found.payload) else {
            // The real sender emits a parse error for malformed tool JSON. If it was
            // intended as a send tool, it cannot prove delivery even when another tag
            // in the same response is valid.
            if is_malformed_core_attachment_directive(&found.payload) {
                checked.saw_directive = true;
                checked.issues.push(DeliveryDirectiveIssue::invalid("send.*"));
            }
            continue;
        };
        let Some(name) = CoreSendToolName::from_name(&tool.name) else { continue };
        checked.saw_directive = true;
        match normalize_core_send_tool(name, &tool.payload) {
            Ok(request) if !request.artifacts.is_empty() || !trim(&request.message).is_empty() => {
                if !trim(&request.message).is_empty() {
                    checked.delivery_messages.push(trim(&request.message).to_owned());
                }
                artifacts.extend(request.artifacts);
            }
            _ => checked.issues.push(DeliveryDirectiveIssue::invalid(tool.name)),
        }
    }
    checked.artifact_count = artifacts.len();
    if artifacts.is_empty() {
        return checked;
    }

    let roots = resolve_core_delivery_roots(context, &Env::current()).await;
    let mut identities = HashSet::new();
    for CoreSendArtifact { path: written, kind, caption } in artifacts {
        let path = resolve_reply_artifact_path(&written).await;
        match preflight_core_delivery_path(&path, &roots).await {
            Err(refused) => checked.issues.push(DeliveryDirectiveIssue {
                path: written,
                kind: Some(kind),
                caption,
                reason: DirectiveIssueReason::Rejected(refused.reason),
                real_path: refused.real_path,
                file_bytes: refused.file_bytes,
                workspace_root: refused.workspace_root,
            }),
            // The sender claims artifacts by the underlying file identity. Mirror that
            // here so repeated paths, symlinks, or hard links cannot inflate a repair's
            // accepted count and make one file look like several repaired artifacts.
            Ok(file) => {
                if identities.insert(file.file_identity.clone()) {
                    checked.accepted_artifacts.push(AcceptedArtifact { path, kind, caption, file_identity: Some(file.file_identity) });
                }
            }
        }
    }
    checked
}

/// Preserve the first answer while a second turn repairs only rejected
/// artifacts. Send directives are rebuilt from paths that already passed the
/// exact sender preflight; non-delivery tools remain untouched.
pub fn build_core_delivery_repair_base(text: &str, preflight: &DeliveryDirectivePreflight) -> String {
    let mut send_tools = extract_core_tool_tag_matches(text);
    send_tools.retain(|found: &ToolTagMatch| match parse_core_tool_tag_payload(&found.payload) {
        Ok(tool) => is_core_send_tool_name(&tool.name),
        Err(_) => is_malformed_core_attachment_directive(&found.payload),
    });
    let stripped = strip_invalid_delivery_pseudo_tags(&strip_delivery_tags(&strip_core_tool_tag_matches(text, &send_tools)));
    let preserved = if preflight.issues.is_empty() { stripped } else { strip_unverified_delivery_claim_lines(&stripped) };
    trim(&preserved).to_owned()
}

pub fn exclude_already_accepted_core_delivery_repairs(
    initial: &DeliveryDirectivePreflight,
    mut repaired: DeliveryDirectivePreflight,
) -> DeliveryDirectivePreflight {
    repaired.accepted_artifacts.retain(|artifact| {
        !initial.accepted_artifacts.iter().any(|known| {
            known.path == artifact.path
                || artifact.file_identity.as_deref().is_some_and(|identity| !identity.is_empty() && known.file_identity.as_deref() == Some(identity))
        })
    });
    repaired
}

pub fn render_core_merged_delivery_repair_directives(initial: &DeliveryDirectivePreflight, repaired: &DeliveryDirectivePreflight) -> String {
    let mut pending: Vec<&DeliveryDirectiveIssue> = initial.issues.iter().collect();
    let mut accepted = initial.accepted_artifacts.clone();
    for artifact in &repaired.accepted_artifacts {
        let mut artifact = artifact.clone();
        let issue = pending.iter().position(|issue| issue.kind == Some(artifact.kind)).map(|index| pending.remove(index));
        if artifact.caption.is_none() {
            artifact.caption = issue.and_then(|issue| issue.caption.clone());
        }
        accepted.push(artifact);
    }
    let messages = initial.delivery_messages.iter().chain(&repaired.delivery_messages);
    render_core_accepted_delivery_directives(
        &DeliveryDirectivePreflight {
            saw_directive: true,
            artifact_count: accepted.len(),
            issues: Vec::new(),
            accepted_artifacts: accepted,
            delivery_messages: messages.map(|message| strip_unverified_delivery_claim_lines(message)).filter(|message| !message.is_empty()).collect(),
        },
        true,
    )
}

/// One `send.batch` call with everything that passed the checks, or only the
/// messages.
pub fn render_core_accepted_delivery_directives(preflight: &DeliveryDirectivePreflight, include_messages: bool) -> String {
    let mut seen = HashSet::new();
    let artifacts: Vec<&AcceptedArtifact> = preflight
        .accepted_artifacts
        .iter()
        .filter(|artifact| seen.insert((artifact.kind, &artifact.path, artifact.caption.as_deref().unwrap_or(""))))
        .collect();
    let mut messages: Vec<&str> = Vec::new();
    for message in preflight.delivery_messages.iter().filter(|_| include_messages).map(|message| trim(message)) {
        if !message.is_empty() && !messages.contains(&message) {
            messages.push(message);
        }
    }
    let messages = messages.join("\n\n");
    if artifacts.is_empty() {
        return messages;
    }
    let entries = |kind: CoreSendPathKind| {
        let captioned = matches!(kind, CoreSendPathKind::Image | CoreSendPathKind::File);
        let entry = |artifact: &&AcceptedArtifact| match artifact.caption.as_deref().filter(|caption| captioned && !caption.is_empty()) {
            Some(caption) => obj! { "path": artifact.path.as_str(), "caption": caption },
            None => artifact.path.as_str().into(),
        };
        let entries: Vec<Value> = artifacts.iter().filter(|artifact| artifact.kind == kind).map(entry).collect();
        (!entries.is_empty()).then_some(entries)
    };
    let payload = obj! {
        "images" ?: entries(CoreSendPathKind::Image),
        "files" ?: entries(CoreSendPathKind::File),
        "audios" ?: entries(CoreSendPathKind::Audio),
        "videos" ?: entries(CoreSendPathKind::Video),
        "message" ?: Some(messages).filter(|messages| !messages.is_empty()),
    };
    format!("```tool-call\n{}\n```", stringify(&obj! { "name": "send.batch", "payload": payload }))
}

fn strip_unverified_delivery_claim_lines(text: &str) -> String {
    let keep = |line: &&str| {
        let line = trim(line);
        line.is_empty() || !re!(r"^(?:done|completed|ready|好了|完成了|已完成)[.!。！]?$", "iu").test(line) && !claims_historical_delivery(line)
    };
    let lines: Vec<&str> = re!(r"\r?\n").split(text).into_iter().filter(keep).collect();
    trim(&re!(r"\n{3,}").replace_all(&lines.join("\n"), "\n\n")).to_owned()
}

fn claims_historical_delivery(text: &str) -> bool {
    let normalized = re!(r"\s+").replace_all(trim(text), " ");
    if normalized.is_empty() {
        return false;
    }
    // Explicit failures/statuses are honest outcomes, not false confirmations.
    if re!(r"(?:未|没有|没|尚未|还没|无法|不能)(?:成功)?(?:发|发送|上传|交付)|(?:发送|上传|交付).{0,6}(?:失败|未完成)|(?:文件|图片|路径).{0,8}(?:不存在|找不到|缺失)|(?:仍在|还在|正在).{0,8}(?:生成|处理|上传|发送)", "u").test(&normalized)
        || re!(r"\b(?:not sent|wasn't sent|were not sent|haven't sent|have not sent|failed to (?:send|upload)|still (?:working|generating|uploading)|cannot (?:send|find)|can't (?:send|find))\b", "i").test(&normalized)
    {
        return false;
    }
    // Keep aspect markers in the same clause as the delivery verb. Crossing a
    // full stop turned a future promise such as "通过后发你。好了我主动发" into
    // a past claim, while "发过来" uses 过 as a direction complement, not past
    // tense. `发(?!送)` prevents backtracking into the first character of 发送.
    re!(r"(?:已|已经|刚|刚刚|之前)[^，。；！？!?\n]{0,12}(?:发送|上传|交付|发(?!送))|(?:发送|上传|交付|发(?!送))(?!过[来去])[^，。；！？!?\n]{0,10}(?:了|过(?![来去])|上面|前面)|往上翻|上面.{0,10}(?:能看到|可以看到|有)|前面.{0,10}(?:能看到|可以看到|有)", "u").test(&normalized)
        || re!(r"\b(?:already|just|previously) (?:sent|uploaded|delivered)\b|\b(?:sent|uploaded|delivered) (?:it|them|the files?|the images?)?\s*(?:already|above|earlier)\b|\bscroll up\b", "i").test(&normalized)
}

pub async fn should_repair_core_delivery_followup(request_text: &str, response_text: &str, context: &CoreDeliveryPreflightInput) -> bool {
    if !is_core_delivery_followup_request(request_text) || !claims_historical_delivery(response_text) {
        return false;
    }
    let preflight = preflight_core_response_delivery_directives(response_text, context).await;
    !(preflight.saw_directive && preflight.artifact_count > 0 && preflight.issues.is_empty())
}

pub fn core_delivery_followup_repair_prompt() -> &'static str {
    "Delivery verification retry: your previous answer claimed that prior files/images were already sent, but this current response contained no executable delivery tags. Do not repeat that claim or tell the user to scroll up. Locate and verify the intended artifacts now, then respond with every exact [send-image:/absolute/path], [send-file:/absolute/path], or send.* tag in THIS response. If any artifact is unfinished or missing, state that exact status instead."
}

pub fn core_delivery_preflight_repair_prompt(preflight: &DeliveryDirectivePreflight) -> String {
    let issues = &preflight.issues[..preflight.issues.len().min(20)];
    let rejected: Vec<String> = issues
        .iter()
        .map(|issue| {
            let size = issue.file_bytes.map(|bytes| format!(", {} MiB", bytes.div_ceil(MIB))).unwrap_or_default();
            format!("- {} ({}{size})", stringify(&issue.path), issue.reason.as_str())
        })
        .collect();
    let mut lines = vec!["Delivery preflight retry: your previous response included attachment instructions that could not be executed.".to_owned()];
    lines.push(if rejected.is_empty() {
        "No executable artifact directive was found.".to_owned()
    } else {
        format!("Rejected artifacts:\n{}", rejected.join("\n"))
    });
    if let Some(root) = issues.iter().find_map(|issue| issue.workspace_root.as_deref().filter(|root| !root.is_empty())) {
        lines.push(format!("Allowed workspace: {}", stringify(root)));
    }
    if issues.iter().any(|issue| issue.reason == DirectiveIssueReason::Rejected(CoreFileRejectReason::TooLarge)) {
        lines.push(format!("Oversize repair: create a compressed replacement or split parts, each no larger than {UPLOAD_LIMIT_MIB} MiB. Preserve the complete content; for media, prefer reducing bitrate before changing duration. Verify every replacement exists, is non-empty, is within the limit, and remains readable/playable."));
    }
    lines.push("Repair ONLY the rejected artifacts: resolve the stated reason, then return only the corrected [send-image:/absolute/path], [send-file:/absolute/path], or send.* tags.".to_owned());
    lines.push("Do not repeat the previous prose, valid sibling artifacts, or non-delivery tool actions; the bridge preserves them. Never copy credentials or secret files. If an artifact cannot be repaired safely, state that exact failure instead of claiming it was sent.".to_owned());
    lines.join("\n")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryRepairFailure {
    InvalidDirective,
    MissingReplacement,
    IncompleteReplacement,
    RejectedReplacement,
    Interrupted,
}

impl DeliveryRepairFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidDirective => "invalid-directive",
            Self::MissingReplacement => "missing-replacement",
            Self::IncompleteReplacement => "incomplete-replacement",
            Self::RejectedReplacement => "rejected-replacement",
            Self::Interrupted => "interrupted",
        }
    }
}

pub fn core_delivery_repair_failure(repaired: &DeliveryDirectivePreflight, replacement_count: usize) -> DeliveryRepairFailure {
    if repaired.issues.iter().any(DeliveryDirectiveIssue::is_invalid) {
        DeliveryRepairFailure::InvalidDirective
    } else if !repaired.issues.is_empty() {
        DeliveryRepairFailure::RejectedReplacement
    } else if replacement_count == 0 {
        DeliveryRepairFailure::MissingReplacement
    } else {
        DeliveryRepairFailure::IncompleteReplacement
    }
}

/// `path.win32.basename(path.posix.basename(path))`
fn any_basename(path: &str) -> &str {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let has_drive = name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && name.as_bytes().get(1) == Some(&b':');
    let name = if has_drive { &name[2..] } else { name };
    name.trim_end_matches('\\').rsplit('\\').next().unwrap_or("")
}

pub fn render_core_delivery_preflight_failure(
    locale: Locale,
    preflight: &DeliveryDirectivePreflight,
    original_preflight: &DeliveryDirectivePreflight,
    failure: DeliveryRepairFailure,
    confirmed_attachments: usize,
) -> String {
    let original = &original_preflight.issues;
    let current_issue = preflight.issues.iter().find(|issue| !issue.is_invalid());
    // Names come only from successfully parsed file directives, never from
    // truncated JSON or a field guessed from an unrecognized tool payload.
    let file_name = match original.as_slice() {
        [issue] if !issue.is_invalid() && issue.kind.is_some() => any_basename(&issue.path),
        _ => "",
    };
    let safe_name = Some(file_name).filter(|name| re!(r"^[\p{L}\p{N} ._()-]{1,160}$", "u").test(name));
    let invalid_directive = original.iter().any(DeliveryDirectiveIssue::is_invalid);
    if let Some(issue) = current_issue
        && failure == DeliveryRepairFailure::RejectedReplacement
        && !invalid_directive
    {
        let name = safe_name.map_or_else(|| host_t!(locale, "该文件"), str::to_owned);
        match issue.reason {
            DirectiveIssueReason::Rejected(CoreFileRejectReason::OutsideWorkspace) => {
                let root = issue.workspace_root.as_deref().filter(|root| !root.is_empty());
                let workspace = root.map(|root| host_t!(locale, "允许发送目录：{0}。", root)).unwrap_or_default();
                return trim(&host_t!(locale, "交付失败：{0} 仍不在允许发送的目录内，自动修复没有成功。{1}", name, workspace)).to_owned();
            }
            DirectiveIssueReason::Rejected(CoreFileRejectReason::TooLarge) => {
                return match issue.file_bytes {
                    None => host_t!(locale, "交付失败：{0} 仍超过当前接口实测安全上限 {1}MB，自动压缩或拆分没有成功。", name, UPLOAD_LIMIT_MIB),
                    Some(bytes) => {
                        host_t!(
                            locale,
                            "交付失败：{0} 有 {1}MB，仍超过当前接口实测安全上限 {2}MB，自动压缩或拆分没有成功。",
                            name,
                            bytes.div_ceil(MIB),
                            UPLOAD_LIMIT_MIB
                        )
                    }
                };
            }
            _ => {}
        }
    }
    let confirmed = if confirmed_attachments > 0 { host_t!(locale, "已发送 {0} 个附件。", confirmed_attachments) } else { String::new() };
    let missing = safe_name.map_or_else(|| host_t!(locale, "有附件没发出来。"), |name| host_t!(locale, "{0} 没发出来。", name));
    let reason = match failure {
        DeliveryRepairFailure::InvalidDirective => "Bot 自动修复后返回的发送指令仍然有误。",
        DeliveryRepairFailure::MissingReplacement if invalid_directive => "Bot 的发送指令有误，自动修复没有返回可用的替代指令。",
        DeliveryRepairFailure::MissingReplacement => "自动修复没有返回可用的替代附件。",
        DeliveryRepairFailure::IncompleteReplacement => "自动修复只找到了部分可发送的替代附件。",
        DeliveryRepairFailure::RejectedReplacement => match current_issue.or(original.first()).map(|issue| issue.reason) {
            Some(DirectiveIssueReason::Rejected(CoreFileRejectReason::NotFound)) => "自动修复引用的文件没有找到。",
            _ => "自动修复没有生成可发送的附件。",
        },
        DeliveryRepairFailure::Interrupted => "自动修复中断，未能补齐附件。",
    };
    let parts = [confirmed, missing, host_t!(locale, reason), host_t!(locale, "请让 Bot 只补发缺少的附件。")];
    let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join(if locale == Locale::En { " " } else { "" })
}

pub fn render_unverified_core_delivery_claim(locale: Locale) -> String {
    host_t!(locale, "交付未确认：引擎声称文件或图片已经发送，但本轮没有提供任何可执行的发送指令，因此该说法已被拦截。请明确要求重新生成或重新发送。")
}

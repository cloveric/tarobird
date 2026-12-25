//! Pure translation between Pi's wire records and TaroBird's engine stream. No process or socket state.
use std::collections::{HashMap, HashSet};
use std::io::Read;

use tb_engine_api::{AdapterUsage, EngineStreamEvent, Locale, TextEvent, ToolProgress, ToolResult, ToolUse};
use tb_engine_kit::adapter_usage::add_usage;
use tb_engine_kit::turn_instructions::without_private_instructions;
use tb_engine_kit::turn_retry::engine_retry_reason;
use tb_js::json::{ValueExt, parse, stringify, to_text};
use tb_js::string::{head16, len16, trim};
use tb_js::time::now_ms;
use tb_js::{JsError, Value, fs, hash, json, obj, path, re};
use tb_locale::{Arg, host_t};

use crate::pi_native_types::{PiModelCost, PiNativeTree, PiNativeTreeNode};
use crate::pi_question_identity::{PiLabelMatch, pi_label_answer, pi_label_value, pi_question_selection, pi_question_text};
pub use crate::pi_rpc_client::is_pi_dialog;
use crate::pi_rpc_protocol::{PI_TREE_NODES, PiExtensionUiRequest, PiExtensionUiResponse, PiSessionEvent, PiUiAnswer, PiUiMethod, one_line};

/// The text of a message.
pub fn pi_message_text(message: Option<&Value>) -> String {
    match message.and_then(|message| message.prop("content")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks.iter().filter(|block| block.str_prop("type") == Some("text")).filter_map(|block| block.str_prop("text")).collect(),
        _ => String::new(),
    }
}

/// What a message says to the owner: never what the Host put before the text they sent.
fn shown_text(message: &Value) -> String {
    let text = pi_message_text(Some(message));
    if message.str_prop("role") == Some("user") { without_private_instructions(&text).to_owned() } else { text }
}

/// An entry for a file that leaves the Host, without what the Host put before
/// the text the owner sent.
pub fn pi_entry_as_sent(mut entry: Value) -> Value {
    let message = entry.get_mut("message").filter(|message| message.str_prop("role") == Some("user"));
    match message.and_then(|message| message.get_mut("content")) {
        Some(Value::String(text)) => *text = without_private_instructions(text).to_owned(),
        Some(Value::Array(blocks)) => {
            for block in blocks.iter_mut().filter(|block| block.str_prop("type") == Some("text")) {
                if let Some(Value::String(text)) = block.get_mut("text") {
                    *text = without_private_instructions(text).to_owned();
                }
            }
        }
        _ => {}
    }
    entry
}

/// The page Pi's HTML export wrote, with every message as it was sent. Pi
/// keeps the session in it as base64 JSON.
pub fn pi_export_as_sent(html: &str) -> Option<String> {
    let (before, rest) = html.split_once("<script id=\"session-data\" type=\"application/json\">")?;
    let (data, after) = rest.split_once("</script>")?;
    let mut session = parse(&String::from_utf8_lossy(&hash::from_base64(data))).ok()?;
    for entry in session.get_mut("entries")?.as_array_mut()? {
        *entry = pi_entry_as_sent(entry.take());
    }
    let open = &html[before.len()..html.len() - rest.len()];
    Some(format!("{before}{open}{}</script>{after}", hash::base64(stringify(&session))))
}

pub fn is_pi_assistant_message(message: Option<&Value>) -> bool {
    message.and_then(|message| message.str_prop("role")) == Some("assistant")
}

/// A positive number, or 0.
fn amount(value: Option<&Value>, key: &str) -> f64 {
    value.and_then(|value| value.f64_prop(key)).filter(|number| number.is_finite() && *number > 0.0).unwrap_or(0.0)
}

pub fn add_pi_usage(total: Option<AdapterUsage>, usage: Option<&Value>) -> Option<AdapterUsage> {
    let Some(usage) = usage.filter(|usage| usage.truthy()) else { return total };
    let count = |key: &str| amount(Some(usage), key) as u64;
    let cost = usage.prop("cost");
    let free = || cost.is_some_and(|cost| cost.prop("totalFromProvider").is_some_and(ValueExt::truthy) && cost.f64_prop("total") == Some(0.0));
    let cost_usd = Some(amount(cost, "total")).filter(|cost| *cost > 0.0 || free());
    // Same split as the Claude and DeepSeek adapters: `input_tokens` is uncached input, cache traffic is reported apart.
    let reply = AdapterUsage {
        input_tokens: count("input"),
        output_tokens: count("output"),
        cached_tokens: Some(count("cacheRead") + count("cacheWrite")),
        cost_usd,
        ..AdapterUsage::default()
    };
    add_usage(total, Some(reply))
}

/// Cost and tokens per model across a whole session, the way Pi 1.5.2 groups
/// them for `/session` (usage-totals.ts `getUsageCostBreakdown`): assistant
/// messages by the model that answered, `usage` entries by their own model,
/// and tool, compaction and branch-summary usage under "Tools/summaries".
pub fn pi_usage_cost_breakdown(entries: &[Value]) -> Vec<PiModelCost> {
    let mut totals: Vec<PiModelCost> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    let present = |value: Option<&Value>| value.is_some_and(ValueExt::truthy);
    for entry in entries {
        let message = entry.prop("message");
        let role = message.and_then(|message| message.str_prop("role"));
        let of_message = |key: &str| message.and_then(|message| message.prop(key));
        let (key, usage) = match entry.str_prop("type") {
            Some("message") if role == Some("assistant") => {
                let model = of_message("responseModel").filter(|model| !model.is_null()).or_else(|| of_message("model"));
                (format!("{}/{}", to_text(of_message("provider")), to_text(model)), of_message("usage"))
            }
            Some("usage") => (format!("{}/{}", to_text(entry.prop("provider")), to_text(entry.prop("model"))), entry.prop("usage")),
            Some("message") if role == Some("toolResult") && present(of_message("usage")) => ("Tools/summaries".to_owned(), of_message("usage")),
            Some("branch_summary" | "compaction") if present(entry.prop("usage")) => ("Tools/summaries".to_owned(), entry.prop("usage")),
            _ => continue,
        };
        if !usage.is_some_and(Value::is_object) {
            continue;
        }
        let place = *places.entry(key).or_insert_with_key(|key| {
            totals.push(PiModelCost { key: key.clone(), cost_usd: 0.0, tokens: 0.0 });
            totals.len() - 1
        });
        totals[place].cost_usd += amount(usage.and_then(|usage| usage.prop("cost")), "total");
        totals[place].tokens += amount(usage, "input") + amount(usage, "output") + amount(usage, "cacheRead") + amount(usage, "cacheWrite");
    }
    totals.retain(|item| item.cost_usd > 0.0 || item.tokens > 0.0);
    totals.sort_by(|a, b| b.cost_usd.total_cmp(&a.cost_usd));
    totals
}

pub const PI_TOOL_RESULT_LIMIT: usize = 64 * 1024;

/// Text of a tool result: its text blocks, with a short marker for anything else.
pub fn pi_tool_result_text(result: Option<&Value>, limit: usize) -> String {
    let Some(content) = result.and_then(|result| result.arr_prop("content")) else {
        return result.and_then(Value::as_str).map(|text| head16(text, limit).to_owned()).unwrap_or_default();
    };
    let mut text = String::new();
    for block in content {
        match block.str_prop("type") {
            Some("text") => match block.prop("text") {
                Some(Value::String(part)) => text.push_str(part),
                None | Some(Value::Null) => {}
                other => text.push_str(&to_text(other)),
            },
            Some("image") => text.push_str("[image]"),
            _ => {}
        }
    }
    if len16(&text) > limit {
        text.truncate(head16(&text, limit).len());
        text.push_str("\n[output truncated]");
    }
    text
}

struct OpenTool {
    parent: Option<String>,
    progress: String,
}

/// One turn's view of the event stream. `apply` returns the engine events to
/// publish; the mapper keeps what the final response needs.
#[derive(Default)]
pub struct PiTurnMapper {
    /// Text of the assistant message currently streaming.
    pub current_text: String,
    /// Text of the last completed assistant answer.
    pub final_text: String,
    pub usage: Option<AdapterUsage>,
    pub last_assistant: Option<Value>,
    /// agent_start seen: a native run exists and must end with agent_settled.
    pub run_started: bool,
    /// The run ended; true when it was aborted.
    pub settled: Option<bool>,
    session_id: String,
    open_tools: HashMap<String, OpenTool>,
    published_tools: HashSet<String>,
    text_block_open: bool,
    thinking_block_open: bool,
    retry_attempt: f64,
    compaction_id: u64,
    compaction_started_at: Option<i64>,
}

fn retry_reason(message: &str) -> String {
    engine_retry_reason(&JsError::new(message)).map_or("connection", |reason| reason.as_str()).to_owned()
}

impl PiTurnMapper {
    pub fn new(session_id: &str) -> Self {
        Self { session_id: session_id.to_owned(), ..Self::default() }
    }

    pub fn has_open_tools(&self) -> bool {
        !self.open_tools.is_empty()
    }

    pub fn apply(&mut self, event: &PiSessionEvent) -> Vec<EngineStreamEvent> {
        let raw = &event.raw;
        let session_id = Some(self.session_id.clone());
        let text_of = |key: &str| raw.str_prop(key).unwrap_or_default();
        let number = |key: &str| raw.f64_prop(key).unwrap_or(0.0);
        let mut out = Vec::new();
        match event.kind() {
            "agent_start" => {
                self.run_started = true;
                self.settled = None;
            }
            "agent_settled" => self.settled = raw.bool_prop("aborted"),
            "message_start" if is_pi_assistant_message(raw.prop("message")) => {
                self.current_text.clear();
                self.text_block_open = false;
                self.thinking_block_open = false;
            }
            "message_update" => {
                let update = raw.prop("assistantMessageEvent");
                let kind = update.and_then(|update| update.str_prop("type"));
                let delta = update.and_then(|update| update.str_prop("delta")).unwrap_or_default();
                match kind {
                    Some("text_start") => self.text_block_open = false,
                    Some("thinking_start") => self.thinking_block_open = false,
                    Some("text_delta") if !delta.is_empty() => {
                        self.current_text.push_str(delta);
                        // The first fragment of a block starts a new line in the run card; later ones append to it.
                        out.push(EngineStreamEvent::AssistantText(TextEvent { text: delta.to_owned(), delta: self.text_block_open, session_id }));
                        self.text_block_open = true;
                    }
                    Some("thinking_delta") if !delta.is_empty() => {
                        out.push(EngineStreamEvent::Thinking(TextEvent { text: delta.to_owned(), delta: self.thinking_block_open, session_id }));
                        self.thinking_block_open = true;
                    }
                    _ => {}
                }
            }
            "message_end" if is_pi_assistant_message(raw.prop("message")) => {
                let message = raw.prop("message");
                self.last_assistant = message.cloned();
                self.usage = add_pi_usage(self.usage.take(), message.and_then(|message| message.prop("usage")));
                let text = pi_message_text(message);
                // A provider that sends no deltas still delivers the whole text here.
                if !text.is_empty() && self.current_text.is_empty() {
                    out.push(EngineStreamEvent::AssistantText(TextEvent { text: text.clone(), delta: false, session_id }));
                }
                let stop_reason = message.and_then(|message| message.str_prop("stopReason"));
                if !text.is_empty() && !matches!(stop_reason, Some("error" | "aborted")) {
                    self.final_text = text;
                }
                self.current_text.clear();
            }
            "tool_execution_start" => {
                let (id, tool_name) = (text_of("toolCallId"), text_of("toolName"));
                let parent = raw.str_prop("parentToolCallId").filter(|parent| !parent.is_empty()).map(str::to_owned);
                self.open_tools.insert(id.to_owned(), OpenTool { parent: parent.clone(), progress: String::new() });
                if let Some(parent) = parent {
                    // Calls a tool made itself (codemode) have no transcript entry of their own; show them inside the parent.
                    out.push(EngineStreamEvent::ToolProgress(ToolProgress {
                        tool_use_id: parent,
                        text: format!("{tool_name} {}\n", compact_json(raw.prop("args"))),
                        delta: false,
                        session_id,
                    }));
                } else if self.published_tools.insert(id.to_owned()) {
                    out.push(EngineStreamEvent::ToolUse(ToolUse {
                        tool_name: tool_name.to_owned(),
                        tool_input: raw.prop("args").cloned(),
                        tool_use_id: Some(id.to_owned()),
                        session_id,
                    }));
                }
            }
            "tool_execution_update" => {
                let id = text_of("toolCallId");
                let Some(tool) = self.open_tools.get_mut(id).filter(|tool| tool.parent.is_none()) else { return out };
                let text = pi_tool_result_text(raw.prop("partialResult"), PI_TOOL_RESULT_LIMIT);
                if text.is_empty() || text == tool.progress {
                    return out;
                }
                // Partial results are cumulative for the built-in tools; publish only what is new.
                let more = text.strip_prefix(&tool.progress);
                out.push(EngineStreamEvent::ToolProgress(ToolProgress {
                    tool_use_id: id.to_owned(),
                    text: more.unwrap_or(&text).to_owned(),
                    delta: more.is_some() && !tool.progress.is_empty(),
                    session_id,
                }));
                tool.progress = text;
            }
            "tool_execution_end" => {
                let (id, tool_name) = (text_of("toolCallId"), text_of("toolName"));
                let parent = self.open_tools.remove(id).and_then(|tool| tool.parent);
                let is_error = raw.bool_prop("isError") == Some(true);
                let parent = parent.or_else(|| raw.str_prop("parentToolCallId").filter(|parent| !parent.is_empty()).map(str::to_owned));
                if let Some(parent) = parent {
                    if is_error {
                        out.push(EngineStreamEvent::ToolProgress(ToolProgress {
                            tool_use_id: parent,
                            text: format!("{tool_name} failed: {}\n", pi_tool_result_text(raw.prop("result"), 2000)),
                            delta: false,
                            session_id,
                        }));
                    }
                    return out;
                }
                let structured = raw.prop("result").and_then(|result| result.prop("structuredContent"));
                out.push(EngineStreamEvent::ToolResult(ToolResult {
                    tool_use_id: Some(id.to_owned()),
                    tool_name: Some(tool_name.to_owned()),
                    output: Some(pi_tool_result_text(raw.prop("result"), PI_TOOL_RESULT_LIMIT)),
                    is_error: Some(is_error),
                    duration_ms: raw.f64_prop("durationMs"),
                    exit_code: structured.and_then(|structured| structured.f64_prop("exit_code")).map(|code| code as i64),
                    truncated: structured.and_then(|structured| structured.bool_prop("truncated")) == Some(true),
                    session_id,
                    ..ToolResult::default()
                }));
            }
            "auto_retry_start" => {
                self.retry_attempt = number("attempt");
                out.push(EngineStreamEvent::EngineRetry {
                    status: "waiting".to_owned(),
                    attempt: number("attempt") as u32,
                    reason: retry_reason(text_of("errorMessage")),
                    delay_ms: number("delayMs") as u64,
                    session_id,
                });
            }
            "auto_retry_end" => {
                let error = text_of("finalError");
                let status = match raw.bool_prop("success") {
                    Some(true) => "resumed",
                    _ if re!("cancel", "i").test(error) => "cancelled",
                    _ => "failed",
                };
                let attempt = Some(number("attempt")).filter(|attempt| *attempt != 0.0).unwrap_or(self.retry_attempt);
                out.push(EngineStreamEvent::EngineRetry {
                    status: status.to_owned(),
                    attempt: attempt as u32,
                    reason: retry_reason(error),
                    delay_ms: 0,
                    session_id,
                });
            }
            "compaction_start" => {
                self.compaction_id += 1;
                self.compaction_started_at = Some(now_ms());
                out.push(self.compaction("started", self.compaction_id, None));
            }
            "compaction_end" => {
                let completed = raw.prop("result").is_some_and(ValueExt::truthy);
                let duration_ms = self.compaction_started_at.map(|started| (now_ms() - started) as f64);
                out.push(self.compaction(if completed { "completed" } else { "failed" }, self.compaction_id.max(1), duration_ms));
            }
            _ => {}
        }
        out
    }

    fn compaction(&self, status: &str, id: u64, duration_ms: Option<f64>) -> EngineStreamEvent {
        EngineStreamEvent::ContextCompaction {
            id: format!("pi-compaction-{id}"),
            status: status.to_owned(),
            checkpoint: None,
            duration_ms,
            session_id: Some(self.session_id.clone()),
        }
    }
}

fn compact_json(value: Option<&Value>) -> String {
    const LIMIT: usize = 300;
    let text = value.map(stringify).unwrap_or_default();
    if len16(&text) > LIMIT { format!("{}…", head16(&text, LIMIT)) } else { text }
}

/// Original image bytes one prompt may carry. Pi (1.5.2 and later) converts and resizes every prompt image
/// itself, as it does for `pi @file`, so there is no per-image size or count limit of TaroBird's own. This
/// bounds only the single RPC line: Pi reads a long line in time that grows faster than its length (lab,
/// 12.6 MB images: 60 MiB of originals took 12 s and 1.1 GiB in Pi; 193 MiB took 122 s and 2.7 GiB), and
/// with Pi's image resizing turned off it echoes the line unchanged, where a record over the 256 MiB read
/// limit ends the Pi process.
pub const PI_INLINE_IMAGE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Why an image attachment was named by path only instead of being sent as pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiSkippedImageReason {
    ModelHasNoVision,
    TooLarge,
    OverTotal,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiSkippedImage {
    pub file: String,
    pub reason: PiSkippedImageReason,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PiPromptParts {
    pub message: String,
    /// `{ type: "image", data, mimeType }`
    pub images: Vec<Value>,
    /// Image attachments that were not sent as pixels, with the reason.
    pub skipped_images: Vec<PiSkippedImage>,
}

/// Bytes Pi reads to recognise an image (`detectSupportedImageMimeTypeFromFile`).
const PI_IMAGE_SNIFF_BYTES: u64 = 4100;

/// The image formats native Pi sends as pixels, recognised the way Pi does (`utils/mime.js` in 1.5.2 and
/// 1.6.0): PNG other than APNG, JPEG other than JPEG-LS, GIF, WebP and BMP. Pi converts BMP to PNG itself.
pub fn pi_image_mime_type(bytes: &[u8]) -> Option<&'static str> {
    let byte = |offset: usize| u64::from(bytes.get(offset).copied().unwrap_or(0));
    let ascii = |offset: usize, text: &str| bytes.get(offset..).is_some_and(|rest| rest.starts_with(text.as_bytes()));
    let u16le = |offset: usize| byte(offset) | byte(offset + 1) << 8;
    let u32le = |offset: usize| u16le(offset) | u16le(offset + 2) << 16;
    let u32be = |offset: usize| (0..4).fold(0, |value, index| value << 8 | byte(offset + index));
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return (bytes.get(3) != Some(&0xf7)).then_some("image/jpeg");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        if bytes.len() < 16 || u32be(8) != 13 || !ascii(12, "IHDR") {
            return None;
        }
        let mut offset = 8;
        while offset + 8 <= bytes.len() {
            if ascii(offset + 4, "acTL") {
                return None;
            }
            if ascii(offset + 4, "IDAT") {
                break;
            }
            let next = offset + 12 + u32be(offset) as usize;
            if next > bytes.len() {
                break;
            }
            offset = next;
        }
        return Some("image/png");
    }
    if ascii(0, "GIF87a") || ascii(0, "GIF89a") {
        return Some("image/gif");
    }
    if ascii(0, "RIFF") && ascii(8, "WEBP") {
        return Some("image/webp");
    }
    if ascii(0, "BM") && bytes.len() >= 26 {
        let (file_size, pixel_offset, dib_size) = (u32le(2), u32le(10), u32le(14));
        if (file_size != 0 && file_size < 26) || pixel_offset < 14 + dib_size || (file_size != 0 && pixel_offset >= file_size) {
            return None;
        }
        let fields = match dib_size {
            12 => 22,
            40..=124 if bytes.len() >= 30 => 26,
            _ => return None,
        };
        return (u16le(fields) == 1 && [1, 4, 8, 16, 24, 32].contains(&u16le(fields + 2))).then_some("image/bmp");
    }
    None
}

async fn pi_image_mime_type_of_file(file: &str) -> Option<&'static str> {
    let file = file.to_owned();
    let sniff = move || {
        let mut head = Vec::new();
        std::fs::File::open(file).ok()?.take(PI_IMAGE_SNIFF_BYTES).read_to_end(&mut head).ok()?;
        pi_image_mime_type(&head)
    };
    tokio::task::spawn_blocking(sniff).await.ok()?
}

/// Build the RPC prompt. Every attachment is named by path so the agent can
/// open the original; images also travel as pixels when the model accepts
/// them. Pi silently drops images for a text-only model, so they are withheld
/// here and reported instead. Images that do not fit the line are reported too.
pub async fn build_pi_prompt(text: &str, files: &[String], model_accepts_images: bool, total_bytes: Option<u64>) -> PiPromptParts {
    use PiSkippedImageReason::{ModelHasNoVision, OverTotal, TooLarge, Unreadable};
    let budget = total_bytes.unwrap_or(PI_INLINE_IMAGE_TOTAL_BYTES);
    let (mut images, mut skipped_images, mut total) = (Vec::new(), Vec::new(), 0);
    for file in files {
        let Some(mime_type) = pi_image_mime_type_of_file(file).await else { continue };
        let fits = |total: u64, size: u64| match () {
            () if size > budget => Err(TooLarge),
            () if total + size > budget => Err(OverTotal),
            () => Ok(()),
        };
        let read = async {
            if !model_accepts_images {
                return Err(ModelHasNoVision);
            }
            fits(total, fs::stat(file).await.map_err(|_| Unreadable)?.size)?;
            let data = fs::read(file).await.map_err(|_| Unreadable)?;
            // The file may have grown since `stat`; what is sent is what counts.
            fits(total, data.len() as u64)?;
            Ok(data)
        };
        match read.await {
            Ok(data) => {
                total += data.len() as u64;
                images.push(json!({ "type": "image", "data": hash::base64(data), "mimeType": mime_type }));
            }
            Err(reason) => skipped_images.push(PiSkippedImage { file: file.clone(), reason }),
        }
    }
    // Attachments alone are a valid message; do not start it with an empty line.
    let mut lines: Vec<String> = Some(text).filter(|text| !text.is_empty()).map(str::to_owned).into_iter().collect();
    lines.extend(files.iter().map(|file| format!("Attachment: {file}")));
    PiPromptParts { message: lines.join("\n"), images, skipped_images }
}

/// The host notice for images named by path only, or `None` when every image went as pixels.
pub fn pi_skipped_images_notice(skipped: &[PiSkippedImage], locale: Option<Locale>) -> Option<String> {
    use PiSkippedImageReason::{ModelHasNoVision, OverTotal, TooLarge, Unreadable};
    if skipped.is_empty() {
        return None;
    }
    let locale = locale.unwrap_or(Locale::En);
    let say = |key: &str, values: &[Arg]| host_t(locale, key, values);
    if skipped.iter().any(|item| item.reason == ModelHasNoVision) {
        return Some(say("当前模型不支持图片输入，图片只以文件路径形式提供。", &[]));
    }
    let limit = format!("{} MiB", PI_INLINE_IMAGE_TOTAL_BYTES / 1024 / 1024);
    let (separator, group_separator) = if locale == Locale::En { (", ", "; ") } else { ("、", "；") };
    let reasons = [
        (TooLarge, say("单张超过 {0}", &[Arg::from(&limit)])),
        (OverTotal, say("本条消息的图片合计超过 {0}", &[Arg::from(&limit)])),
        (Unreadable, say("无法读取", &[])),
    ];
    let mut groups = Vec::new();
    for (reason, why) in reasons {
        let names: Vec<&str> = skipped.iter().filter(|item| item.reason == reason).map(|item| path::basename(&item.file)).collect();
        if names.is_empty() {
            continue;
        }
        let shown = names[..names.len().min(5)].join(separator);
        let more = names.len().saturating_sub(5);
        let count = if locale == Locale::Zh { names.len() } else { more };
        let more = if more > 0 { say(" 等 {0} 张", &[Arg::from(count)]) } else { String::new() };
        groups.push(format!("{shown}{more}{}", say("（{0}）", &[Arg::from(why)])));
    }
    Some(say("以下图片没有直接发给模型，只以文件路径提供：{0}。", &[Arg::from(groups.join(group_separator))]))
}

/// A question's title with its explanation under it. The shared question card
/// renders the question text and the options; an explanation sent in a field
/// of its own never reached the owner, who then confirmed a title alone.
pub fn pi_question_with_detail(title: &str, detail: Option<&str>) -> String {
    match detail.map(trim).filter(|body| !body.is_empty()) {
        Some(body) => format!("{title}\n\n{body}"),
        None => title.to_owned(),
    }
}

/// Map an extension dialog to the shared question form (`PiDialogQuestion`).
/// Blank titles and options get visible text: the card drops blank ones, and
/// answers are matched back to the dialog by position
/// (`pi_question_selection`).
///
/// - `question`: title and, below it, the explanation: the shared card shows this text and nothing else about the question;
/// - `input`: free-text dialogs: the card shows an input instead of choices;
/// - `allowFreeText`: always stated: the shared card shows a free-text box unless told not to, and a typed answer to a choice would cancel the dialog;
/// - `required`: false: an empty answer is a valid value (an extension editor may return an empty string).
pub fn pi_dialog_question(request: &PiExtensionUiRequest, locale: Locale) -> Option<Value> {
    let say = |key: &str| host_t(locale, key, &[]);
    let (header, untitled, empty) = (say("扩展"), say("Pi 扩展问题"), say("（空）"));
    let title = |value: &str| pi_question_text(value, &untitled).to_owned();
    let choice = |question: String, labels: Vec<String>| {
        let options: Vec<Value> = labels.into_iter().map(|label| json!({ "label": label })).collect();
        json!({ "question": question, "header": header, "options": options, "multiSelect": false, "allowFreeText": false })
    };
    let free_text = |question: String, input: Value| json!({ "question": question, "header": header, "options": [], "multiSelect": false, "allowFreeText": true, "required": false, "input": input });
    let filled = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    Some(match &request.method {
        PiUiMethod::Select { title: text, options } => choice(title(text), options.iter().map(|label| pi_question_text(label, &empty).to_owned()).collect()),
        PiUiMethod::Confirm { title: text, message } => choice(pi_question_with_detail(&title(text), Some(message)), vec![say("是"), say("否")]),
        PiUiMethod::Input { title: text, placeholder } => free_text(title(text), obj! { "kind": "text", "placeholder" ?: filled(placeholder) }),
        PiUiMethod::Editor { title: text, prefill } => free_text(title(text), obj! { "kind": "multiline", "prefill" ?: filled(prefill) }),
        _ => return None,
    })
}

/// Translate the form's answer back. A choice is taken by position, so the
/// extension receives exactly the option string it offered; a missing or
/// foreign answer cancels the dialog. `question` is the text that was asked.
pub fn pi_dialog_response(request: &PiExtensionUiRequest, question: &str, updated_input: Option<&Value>, locale: Locale) -> PiExtensionUiResponse {
    let answered = |answer| PiExtensionUiResponse { id: request.id.clone(), answer };
    let value = |text: Option<&str>| answered(text.map_or(PiUiAnswer::Cancelled, |text| PiUiAnswer::Value(text.to_owned())));
    let confirmed = |choice: Option<bool>| answered(choice.map_or(PiUiAnswer::Cancelled, PiUiAnswer::Confirmed));
    let label_answer = match pi_label_answer(updated_input, question) {
        Some(Value::Array(values)) => values.iter().find_map(Value::as_str),
        Some(Value::String(text)) => Some(text.as_str()),
        _ => None,
    };
    let selection = pi_question_selection(updated_input, 0);
    let position = selection.as_ref().map(|selection| match selection.options[..] {
        [position] => Some(position),
        _ => None,
    });
    match (&request.method, position) {
        (PiUiMethod::Select { options, .. }, Some(position)) => value(position.and_then(|position| options.get(position)).map(String::as_str)),
        (PiUiMethod::Confirm { .. }, Some(position)) => confirmed(match position {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        }),
        (PiUiMethod::Select { options, .. }, None) => {
            // A label-only answer: the card shows labels trimmed, so options that look alike there are never guessed between.
            let labels = options.iter().map(|option| (option.as_str(), option.as_str()));
            value(label_answer.and_then(|answer| match pi_label_value(labels, answer) {
                PiLabelMatch::Value(option) => Some(option),
                PiLabelMatch::None | PiLabelMatch::Ambiguous => None,
            }))
        }
        (PiUiMethod::Confirm { .. }, None) => confirmed(label_answer.and_then(|answer| match answer {
            _ if answer == host_t(locale, "是", &[]) => Some(true),
            _ if answer == host_t(locale, "否", &[]) => Some(false),
            _ => None,
        })),
        (PiUiMethod::Input { .. } | PiUiMethod::Editor { .. }, _) => value(selection.as_ref().and_then(|selection| selection.text.as_deref()).or(label_answer)),
        _ => answered(PiUiAnswer::Cancelled),
    }
}

/// A reply that failed or was cut off and carries no text is still listed by Pi's tree (tree-selector.ts:347-357); say how it ended.
fn failed_reply_preview(message: &Value) -> String {
    if message.str_prop("role") != Some("assistant") {
        return String::new();
    }
    let Some(reason) = message.prop("stopReason").filter(|reason| reason.truthy() && !matches!(reason.as_str(), Some("stop" | "toolUse"))) else {
        return String::new();
    };
    let detail = message.str_prop("errorMessage").filter(|detail| !trim(detail).is_empty()).map(|detail| format!(" {detail}")).unwrap_or_default();
    format!("[{}]{detail}", to_text(Some(reason)))
}

fn entry_preview(entry: &Value) -> String {
    const LIMIT: usize = 160;
    let message = entry.prop("message").filter(|message| message.truthy());
    let text = |key: &str| entry.prop(key).filter(|value| !value.is_null()).map_or_else(String::new, |value| to_text(Some(value)).into_owned());
    let command = message.filter(|message| message.str_prop("role") == Some("bashExecution")).and_then(|message| message.str_prop("command"));
    let raw = match (command, message, entry.str_prop("summary"), entry.str_prop("type")) {
        (Some(command), ..) => format!("!{command}"),
        (None, Some(message), ..) => Some(shown_text(message)).filter(|text| !text.is_empty()).unwrap_or_else(|| failed_reply_preview(message)),
        (_, _, Some(summary), _) => summary.to_owned(),
        (.., Some("model_change")) => format!("{}/{}", text("provider"), text("modelId")),
        (.., Some("thinking_level_change")) => text("thinkingLevel"),
        (.., Some("session_info")) => text("name"),
        _ => String::new(),
    };
    let line = one_line(&raw);
    if len16(&line) > LIMIT { format!("{}…", head16(&line, LIMIT - 1)) } else { line }
}

/// The nodes of a `get_tree` reply (see `pi_tree_reply`).
fn tree_nodes(data: &Value) -> &[Value] {
    data.arr_prop(PI_TREE_NODES).map_or(&[], Vec::as_slice)
}

/// Turn `get_tree` into nodes that are safe to hand to a UI, in the order
/// the entries were appended.
pub fn pi_native_tree(data: &Value) -> PiNativeTree {
    let mut nodes: Vec<PiNativeTreeNode> = Vec::new();
    // The place of each entry in `nodes`. Nothing below a damaged entry is shown.
    let mut places: Vec<Option<usize>> = Vec::new();
    for node in tree_nodes(data) {
        let parent = node.prop("parent").and_then(Value::as_u64).map(|parent| places.get(parent as usize).copied().flatten());
        let entry = node.prop("entry").filter(|entry| entry.truthy());
        let id = entry.and_then(|entry| entry.str_prop("id"));
        if let (Some(Some(parent)), Some(id)) = (parent, id) {
            nodes[parent].child_ids.push(id.to_owned());
        }
        let (Some(entry), Some(id), false) = (entry, id, parent == Some(None)) else {
            places.push(None);
            continue;
        };
        places.push(Some(nodes.len()));
        let text = |key: &str| entry.str_prop(key).map(str::to_owned);
        nodes.push(PiNativeTreeNode {
            id: id.to_owned(),
            parent_id: text("parentId"),
            kind: to_text(entry.prop("type")).into_owned(),
            role: entry.prop("message").and_then(|message| message.str_prop("role")).map(str::to_owned),
            preview: entry_preview(entry),
            label: node.prop("label").filter(|label| label.truthy()).map(|label| to_text(Some(label)).into_owned()),
            timestamp: text("timestamp"),
            child_ids: Vec::new(),
        });
    }
    // Depth-first order equals append order only without branches. Timestamps restore it; ties keep parent before child.
    if nodes.iter().all(|node| node.timestamp.as_deref().is_some_and(|timestamp| !timestamp.is_empty())) {
        nodes.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));
    }
    PiNativeTree { nodes, leaf_id: data.str_prop("leafId").map(str::to_owned) }
}

/// The user text stored at an entry, used to refill the composer after navigating to a user message.
pub fn pi_user_entry_text(data: &Value, entry_id: &str) -> Option<String> {
    let entry = tree_nodes(data).iter().filter_map(|node| node.prop("entry")).find(|entry| entry.str_prop("id") == Some(entry_id))?;
    let message = entry.prop("message").filter(|message| message.str_prop("role") == Some("user"))?;
    Some(shown_text(message))
}

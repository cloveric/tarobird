//! `src/codex/deepseek-assistant-stream.ts`
use std::rc::Rc;

use tb_js::json::ValueExt;
use tb_js::z::{self, Schema};
use tb_js::{Res, Value, schema};

use crate::shared_text::SharedText;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn safe() -> Schema {
    z::number().int().min(-MAX_SAFE_INTEGER).max(MAX_SAFE_INTEGER)
}

fn position() -> Schema {
    safe().nonnegative()
}

fn cursor() -> Schema {
    z::number().int().min(-1).max(MAX_SAFE_INTEGER)
}

fn is_delta(value: &Value) -> bool {
    matches!(value.str_prop("type"), Some("text-delta" | "reasoning-delta"))
}

fn run_length(record: &Value) -> usize {
    record.arr_prop("texts").or_else(|| record.arr_prop("args")).map_or(0, Vec::len)
}

schema! {
    fn chunk_schema() = z::object([("type", z::string())]).passthrough().super_refine(|value, ctx| {
        if is_delta(value) && value.str_prop("text").is_none() {
            ctx.add(&[], "Assistant delta text must be a string");
        }
    });
    fn record_schema() = z::tagged("type", [
        z::object([("type", z::literal("text-chunks")), ("time0", safe()), ("index", position()), ("dt", z::array(safe())), ("texts", z::array(z::string()).min(1))]),
        z::object([("type", z::literal("reasoning-chunks")), ("time0", safe()), ("index", position()), ("dt", z::array(safe())), ("texts", z::array(z::string()).min(1))]),
        z::object([
            ("type", z::literal("tool-call-chunks")), ("time0", safe()), ("index", position()), ("dt", z::array(safe())),
            ("id", z::string()), ("name", z::string().optional()), ("args", z::array(z::string()).min(1)),
        ]),
        z::object([("type", z::literal("chunk")), ("time", safe()), ("chunk", chunk_schema())]),
    ]).super_refine(|value, ctx| {
        if value.str_prop("type") != Some("chunk") && value.arr_prop("dt").map_or(0, Vec::len) + 1 != run_length(value) {
            ctx.add(&[], "Invalid compact assistant run length");
        }
    });
    fn attempt_schema() = z::object([
        ("attemptId", z::string().min(1)), ("startedAfterSeq", cursor()), ("turn", position()), ("step", position()),
        ("nextIndex", position()), ("stream", z::array(record_schema())),
    ]).super_refine(|value, ctx| {
        let count: usize = value.arr_prop("stream").into_iter().flatten()
            .map(|record| if record.str_prop("type") == Some("chunk") { 1 } else { run_length(record) }).sum();
        if value.f64_prop("nextIndex") != Some(count as f64) {
            ctx.add(&[], "Assistant baseline index does not match its stream");
        }
    });
    fn baseline_schema() = z::object([("revision", position()), ("activeAttempt", attempt_schema().optional())]);
    fn frame_schema() = z::tagged("type", [
        z::object([
            ("type", z::literal("start")), ("attemptId", z::string().min(1)), ("revision", position()),
            ("startedAfterSeq", cursor()), ("turn", position()), ("step", position()),
        ]),
        z::object([
            ("type", z::literal("chunk")), ("attemptId", z::string().min(1)), ("revision", position()),
            ("index", position()), ("time", safe()), ("chunk", chunk_schema()),
        ]),
        z::object([
            ("type", z::literal("end")), ("attemptId", z::string().min(1)), ("revision", position()), ("index", position()),
            ("outcome", z::tagged("kind", [
                z::object([("kind", z::literal("abandoned"))]),
                z::object([("kind", z::literal("committed")), ("eventType", z::choice(["assistant/message", "assistant/attempt"])), ("seq", cursor())]),
            ])),
        ]),
    ]);
}

/// What an attempt has said so far.
#[derive(Clone, Debug, PartialEq)]
pub struct DeepSeekAssistantPrefix {
    pub attempt_id: Rc<str>,
    pub started_after_seq: i64,
    pub turn: i64,
    pub step: i64,
    pub text: SharedText,
    pub reasoning: SharedText,
}

impl DeepSeekAssistantPrefix {
    /// `deepseekAssistantPrefixSchema`
    pub fn from_value(value: &Value) -> Option<Self> {
        let place = |key: &str| value.i64_prop(key).filter(|place| *place >= 0);
        Some(Self {
            attempt_id: value.str_prop("attemptId").filter(|id| !id.is_empty())?.into(),
            started_after_seq: value.i64_prop("startedAfterSeq").filter(|seq| *seq >= -1)?,
            turn: place("turn")?,
            step: place("step")?,
            text: SharedText::new(value.str_prop("text")?),
            reasoning: SharedText::new(value.str_prop("reasoning")?),
        })
    }
}

struct Active {
    prefix: DeepSeekAssistantPrefix,
    next_index: i64,
}

impl Active {
    fn new(value: &Value) -> Self {
        let number = |key| value.i64_prop(key).unwrap_or_default();
        Self {
            prefix: DeepSeekAssistantPrefix {
                attempt_id: value.str_prop("attemptId").unwrap_or_default().into(),
                started_after_seq: number("startedAfterSeq"),
                turn: number("turn"),
                step: number("step"),
                text: SharedText::default(),
                reasoning: SharedText::default(),
            },
            next_index: 0,
        }
    }

    fn append(&mut self, chunk: &Value) -> bool {
        let target = match chunk.str_prop("type") {
            Some("text-delta") => &mut self.prefix.text,
            Some("reasoning-delta") => &mut self.prefix.reasoning,
            _ => return false,
        };
        target.append(chunk.str_prop("text").unwrap_or_default());
        true
    }
}

/// Process-local presentation only: these frames never enter durable history or its cursor.
pub struct DeepSeekAssistantStream {
    revision: i64,
    active: Option<Active>,
}

impl Default for DeepSeekAssistantStream {
    fn default() -> Self {
        Self { revision: -1, active: None }
    }
}

impl DeepSeekAssistantStream {
    pub fn replace(&mut self, value: &Value) -> Res<Option<DeepSeekAssistantPrefix>> {
        let baseline = baseline_schema().parse(value)?;
        self.revision = baseline.i64_prop("revision").unwrap_or_default();
        self.active = None;
        let Some(attempt) = baseline.prop("activeAttempt") else { return Ok(None) };
        let mut active = Active::new(attempt);
        active.next_index = attempt.i64_prop("nextIndex").unwrap_or_default();
        for record in attempt.arr_prop("stream").into_iter().flatten() {
            let texts = || record.arr_prop("texts").into_iter().flatten().filter_map(Value::as_str);
            match record.str_prop("type") {
                Some("text-chunks") => texts().for_each(|text| active.prefix.text.append(text)),
                Some("reasoning-chunks") => texts().for_each(|text| active.prefix.reasoning.append(text)),
                Some("chunk") => {
                    record.prop("chunk").map(|chunk| active.append(chunk));
                }
                _ => {}
            }
        }
        let prefix = active.prefix.clone();
        self.active = Some(active);
        Ok(Some(prefix))
    }

    pub fn accept(&mut self, value: &Value) -> Res<Option<DeepSeekAssistantPrefix>> {
        let frame = frame_schema().parse(value)?;
        let revision = frame.i64_prop("revision").unwrap_or_default();
        if revision <= self.revision {
            return Ok(None);
        }
        let dense = revision == self.revision + 1;
        self.revision = revision;
        let kind = frame.str_prop("type");
        if kind == Some("start") {
            let active = Active::new(&frame);
            let prefix = active.prefix.clone();
            self.active = Some(active);
            return Ok(Some(prefix));
        }
        let expected = |active: &&mut Active| {
            dense && Some(&*active.prefix.attempt_id) == frame.str_prop("attemptId") && Some(active.next_index) == frame.i64_prop("index")
        };
        let Some(active) = self.active.as_mut().filter(expected).filter(|_| kind != Some("end")) else {
            // Do not concatenate around a missing frame. A reconnect baseline or the
            // authoritative assistant/message will reconcile the displayed prefix.
            self.active = None;
            return Ok(None);
        };
        active.next_index += 1;
        let changed = frame.prop("chunk").is_some_and(|chunk| active.append(chunk));
        Ok(changed.then(|| active.prefix.clone()))
    }
}

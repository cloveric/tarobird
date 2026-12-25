//! `src/tools/tool-registry.ts`: which tools exist and what each accepts.
//!
//! The original describes the parameters with JSON schemas and checks them with
//! a small interpreter of its own. This is the part of it the tools use, with
//! the same order of checks and the same texts.
use std::borrow::Cow;

use tb_js::string::len16;
use tb_js::{Regex, Value, re};
use tb_locale::host_t;

use super::cron_add_tool::{execute_cron_add_tool, render_cron_add_invalid_payload_message};
use super::cron_management_tools::{execute_cron_list_tool, execute_cron_remove_tool, execute_cron_run_tool, execute_cron_toggle_tool};
use super::{CoreToolContext, CoreToolResult};

enum Kind {
    Number,
    Text { min: usize, max: usize, pattern: Option<(&'static str, Regex)>, date_time: bool },
}

struct Schema {
    /// In the order in which they are checked. `None`: any key is allowed.
    properties: Option<Vec<(&'static str, Kind)>>,
    required: &'static [&'static str],
    /// Exactly one of these must be given.
    one_of: &'static [&'static str],
}

fn text(min: usize, max: usize) -> Kind {
    Kind::Text { min, max, pattern: None, date_time: false }
}

fn job_id() -> Kind {
    let pattern = "^[a-f0-9]{8}$";
    Kind::Text { min: 0, max: usize::MAX, pattern: Some((pattern, re!("^[a-f0-9]{8}$"))), date_time: false }
}

fn schema(name: &str) -> Option<Schema> {
    let selector = || Schema { properties: Some(vec![("id", job_id()), ("query", text(1, 200))]), required: &[], one_of: &["id", "query"] };
    Some(match name {
        "cron.add" => {
            let delay = Kind::Text { min: 0, max: usize::MAX, pattern: Some((r"^\d{1,6}(s|m|h|d)$", re!(r"^\d{1,6}(s|m|h|d)$"))), date_time: false };
            let moment = Kind::Text { min: 0, max: usize::MAX, pattern: None, date_time: true };
            let any = || text(0, usize::MAX);
            Schema {
                properties: Some(vec![
                    ("prompt", text(1, 4000)),
                    ("in", delay),
                    ("at", moment),
                    ("cron", text(0, 120)),
                    ("timezone", any()),
                    ("description", text(0, 200)),
                    ("deliveryMode", any()),
                    ("sessionMode", any()),
                    ("maxFailures", Kind::Number),
                    // Older prompts named the conversation; the current one is used.
                    ("chatId", Kind::Number),
                    ("userId", Kind::Number),
                    ("chatType", any()),
                ]),
                required: &["prompt"],
                one_of: &[],
            }
        }
        "cron.list" => Schema { properties: None, required: &[], one_of: &[] },
        "cron.remove" | "cron.toggle" => selector(),
        "cron.run" => Schema { properties: Some(vec![("id", job_id())]), required: &["id"], one_of: &[] },
        _ => return None,
    })
}

fn validate_text(key: &str, value: &str, kind: &Kind) -> Option<String> {
    let Kind::Text { min, max, pattern, date_time } = kind else { return None };
    let length = len16(value);
    if length < *min {
        return Some(format!("{key} must be at least {min} character(s)"));
    }
    if length > *max {
        return Some(format!("{key} must be at most {max} character(s)"));
    }
    if let Some((source, pattern)) = pattern
        && !pattern.test(value)
    {
        return Some(format!("{key} must match pattern {source}"));
    }
    (*date_time && tb_js::time::parse(value).is_none()).then(|| format!("{key} must be a valid date-time"))
}

fn validate<'a>(schema: &Schema, payload: &'a Value) -> Result<Cow<'a, Value>, String> {
    let parsed = match payload {
        Value::String(text) => Cow::Owned(tb_js::json::parse(text).map_err(|error| error.message().to_owned())?),
        other => Cow::Borrowed(other),
    };
    let Some(body) = parsed.as_object() else { return Err("payload must be a JSON object".to_owned()) };
    let given = |key: &str| body.get(key).filter(|value| !value.is_null() && value.as_str() != Some(""));
    if let Some(key) = schema.required.iter().find(|key| given(key).is_none()) {
        return Err(format!("missing required field: {key}"));
    }
    let properties = schema.properties.as_deref();
    if let Some(properties) = properties
        && let Some(extra) = body.keys().find(|key| !properties.iter().any(|(name, _)| name == key))
        // The original takes an empty name for none.
        && !extra.is_empty()
    {
        return Err(format!("unknown field: {extra}"));
    }
    for (key, kind) in properties.unwrap_or_default() {
        let Some(value) = body.get(*key).filter(|value| !value.is_null()) else { continue };
        match (kind, value) {
            (Kind::Number, Value::Number(_)) => {}
            (Kind::Number, _) => return Err(format!("{key} must be a number")),
            (_, Value::String(text)) => validate_text(key, text, kind).map_or(Ok(()), Err)?,
            _ => return Err(format!("{key} must be a string")),
        }
    }
    if !schema.one_of.is_empty() && schema.one_of.iter().filter(|key| given(key).is_some()).count() != 1 {
        return Err("payload must match exactly one schema branch".to_owned());
    }
    Ok(parsed)
}

pub(super) async fn execute_registered_tool(name: &str, payload: &Value, context: &CoreToolContext) -> CoreToolResult {
    let Some(schema) = schema(name) else {
        let detail = format!("unknown tool {name}");
        return CoreToolResult::rejected(host_t!(context.locale, "✗ 工具调用失败：{0}", detail.as_str()), detail);
    };
    let payload = match validate(&schema, payload) {
        Ok(payload) => payload,
        Err(detail) => {
            let error = format!("invalid payload for {name}: {detail}");
            let message = if name == "cron.add" { render_cron_add_invalid_payload_message(&detail, context.locale) } else { None };
            return CoreToolResult::rejected(message.unwrap_or_else(|| host_t!(context.locale, "✗ 工具参数无效：{0}", error.as_str())), error);
        }
    };
    match name {
        "cron.add" => execute_cron_add_tool(&payload, context).await,
        "cron.list" => execute_cron_list_tool(context).await,
        "cron.remove" => execute_cron_remove_tool(&payload, context).await,
        "cron.toggle" => execute_cron_toggle_tool(&payload, context).await,
        _ => execute_cron_run_tool(&payload, context).await,
    }
}

//! Standard MCP form mode from the installed Codex 0.159.3 generated schema.
//! URL/auth and OpenAI-specific forms have separate contracts and are declined.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::ApprovalDecision;
use tb_js::json::{ValueExt, safe_integer, stringify};
use tb_js::string::{len16, trim};
use tb_js::z::{self, Schema};
use tb_js::{Map, Value, json, obj, re, schema};

use crate::interaction::NativeQuestion;
use tb_js::object_order::entries as js_entries;

fn text() -> Schema {
    z::string().max(16_000)
}

fn option() -> Schema {
    z::strict([("const", text()), ("title", text())])
}

fn count() -> Schema {
    z::number().int().nonnegative().nullish()
}

schema! {
    fn property() = z::tagged("type", [
        z::strict([
            ("type", z::literal("string")), ("title", text().nullish()), ("description", text().nullish()),
            ("default", text().nullish()), ("enum", z::array(text()).max(100).optional()),
            ("enumNames", z::array(text()).max(100).nullish()), ("oneOf", z::array(option()).max(100).optional()),
            ("format", z::choice(["email", "uri", "date", "date-time"]).nullish()), ("minLength", count()), ("maxLength", count()),
        ]),
        z::strict([
            ("type", z::literal("boolean")), ("title", text().nullish()), ("description", text().nullish()),
            ("default", z::boolean().nullish()),
        ]),
        z::strict([
            ("type", z::literal("number")), ("title", text().nullish()), ("description", text().nullish()),
            ("default", z::number().nullish()), ("minimum", z::number().nullish()), ("maximum", z::number().nullish()),
        ]),
        z::strict([
            ("type", z::literal("integer")), ("title", text().nullish()), ("description", text().nullish()),
            ("default", z::number().int().nullish()), ("minimum", z::number().nullish()), ("maximum", z::number().nullish()),
        ]),
        z::strict([
            ("type", z::literal("array")), ("title", text().nullish()), ("description", text().nullish()),
            ("default", z::array(text()).nullish()), ("minItems", count()), ("maxItems", count()),
            ("items", z::union([
                z::strict([("type", z::literal("string")), ("enum", z::array(text()).max(100))]),
                z::strict([("anyOf", z::array(option()).max(100))]),
            ])),
        ]),
    ]);

    fn request_schema() = z::object([
        ("threadId", z::string().min(1)), ("turnId", z::string().min(1).nullish()), ("serverName", z::string().min(1).max(256)),
        ("mode", z::literal("form")), ("message", text()), ("_meta", z::unknown().optional()),
        ("requestedSchema", z::strict([
            ("type", z::literal("object")), ("$schema", text().nullish()),
            ("properties", z::record(z::string().min(1).max(256), property())), ("required", z::array(z::string()).nullish()),
        ])),
    ]);

    /// Codex 0.167.2 Computer Use emits an empty standard MCP form with these
    /// consent options in metadata. The response's _meta.persist belongs to Codex;
    /// it must come from an explicit choice, never the Bot's command approval mode.
    fn consent_metadata() = z::object([
        ("codex_approval_kind", z::literal("mcp_tool_call")),
        ("persist", z::array(z::choice(["session", "always"])).max(2).refine(|values| {
            let values = values.as_array().map(Vec::as_slice).unwrap_or_default();
            values.iter().filter_map(Value::as_str).collect::<HashSet<_>>().len() == values.len()
        }).default(json!([]))),
        ("connector_name", z::string().max(256).optional()), ("subtitle", text().optional()),
        ("tool_name", z::string().max(256).optional()), ("riskLevel", z::string().max(100).optional()),
        // Zod wants the key of an unknown value to be there.
        ("tool_params_display", z::array(z::object([("display_name", z::string().max(256)), ("value", z::unknown())]).refine(|item| item.prop("value").is_some())).max(20).optional()),
    ]);

    fn consent_answers() = z::object([("answers", z::record(z::string(), z::string()))]);
    fn form_answers() = z::object([("answers", z::record(z::string(), z::string().max(16_000)))]);

    fn email() = z::string().email();
    fn url() = z::string().url();
    fn date_time() = z::string().datetime(true);
}

/// `z.iso.date()`
fn is_date(answer: &str) -> bool {
    re!(r"^(?:(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|(?:02)-(?:0[1-9]|1\d|2[0-8])))$", "").test(answer)
}

#[derive(Clone)]
struct Choice {
    label: String,
    value: String,
}

fn kind(field: &Value) -> &str {
    field.str_prop("type").unwrap_or_default()
}

/// `value ?? undefined`
fn given<'a>(field: &'a Value, key: &str) -> Option<&'a Value> {
    field.prop(key).filter(|value| !value.is_null())
}

fn filled<'a>(field: &'a Value, key: &str) -> Option<&'a str> {
    field.str_prop(key).filter(|text| !text.is_empty())
}

fn native_options(list: &[Value]) -> Vec<Choice> {
    list.iter()
        .map(|option| {
            let value = option.str_prop("const").unwrap_or_default();
            Choice { label: filled(option, "title").unwrap_or(value).to_owned(), value: value.to_owned() }
        })
        .collect()
}

/// `Err` for a list that cannot be offered; `Ok(None)` for a free answer.
fn choices(field: &Value) -> Result<Option<Vec<Choice>>, ()> {
    let plain = |label: &str, value: &str| Choice { label: label.to_owned(), value: value.to_owned() };
    let source = match kind(field) {
        "boolean" => return Ok(Some(vec![plain("true", "true"), plain("false", "false")])),
        "array" => {
            let items = field.prop("items").unwrap_or(&Value::Null);
            Some(match items.arr_prop("anyOf") {
                Some(options) => native_options(options),
                None => items.arr_prop("enum").into_iter().flatten().filter_map(Value::as_str).map(|value| plain(value, value)).collect(),
            })
        }
        "string" => field.arr_prop("oneOf").map(|options| native_options(options)).or_else(|| {
            let names = field.arr_prop("enumNames");
            let name = |index: usize| names.and_then(|names| names.get(index)?.as_str()).filter(|name| !name.is_empty());
            let values = field.arr_prop("enum")?;
            Some(values.iter().filter_map(Value::as_str).enumerate().map(|(index, value)| plain(name(index).unwrap_or(value), value)).collect())
        }),
        _ => None,
    };
    let Some(source) = source else { return Ok(None) };
    let distinct = source.iter().map(|option| option.value.as_str()).collect::<HashSet<_>>().len();
    if source.is_empty() || distinct != source.len() || source.iter().any(|option| !(1..=1000).contains(&len16(trim(&option.label)))) {
        return Err(());
    }
    let normalized: Vec<Choice> = source.into_iter().map(|option| Choice { label: trim(&option.label).to_owned(), ..option }).collect();
    let mut labels = HashSet::new();
    let mut offered = Vec::with_capacity(normalized.len());
    for option in &normalized {
        let mut label = option.label.clone();
        if normalized.iter().filter(|other| other.label == label).count() > 1 {
            label += &format!(" ({})", option.value);
        }
        while labels.contains(&label) {
            label += &format!(" ({})", option.value);
        }
        labels.insert(label.clone());
        offered.push(Choice { label, value: option.value.clone() });
    }
    Ok(Some(offered))
}

/// The shared card currently returns selected labels joined with ", ". Recover
/// only an unambiguous segmentation; a comma inside a label is not a delimiter.
fn selected_choices<'a>(answer: &str, options: &'a [Choice]) -> Option<Vec<&'a Choice>> {
    let mut memo: Vec<Vec<Vec<usize>>> = vec![Vec::new(); answer.len() + 1];
    memo[answer.len()] = vec![Vec::new()];
    for (offset, _) in answer.char_indices().rev() {
        let mut results: Vec<Vec<usize>> = Vec::new();
        'options: for (index, option) in options.iter().enumerate() {
            if !answer[offset..].starts_with(&option.label) {
                continue;
            }
            let end = offset + option.label.len();
            if end < answer.len() && (!answer[end..].starts_with(", ") || end + 2 >= answer.len()) {
                continue;
            }
            for tail in &memo[if end < answer.len() { end + 2 } else { end }] {
                if tail.len() >= options.len() {
                    continue;
                }
                results.push(std::iter::once(index).chain(tail.iter().copied()).collect());
                if results.len() > 1 {
                    break 'options;
                }
            }
        }
        memo[offset] = results;
    }
    match memo[0].as_slice() {
        [only] => Some(only.iter().map(|index| &options[*index]).collect()),
        _ => None,
    }
}

fn scalar(answer: &str, field: &Value) -> Option<Value> {
    if matches!(kind(field), "number" | "integer") {
        // JSON number grammar: do not interpret empty, hex or whitespace as zero.
        if !re!(r"^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$", "").test(answer) {
            return None;
        }
        let value: f64 = answer.parse().ok()?;
        let out = !value.is_finite()
            || kind(field) == "integer" && safe_integer(&json!(value)).is_none()
            || field.f64_prop("minimum").is_some_and(|minimum| value < minimum)
            || field.f64_prop("maximum").is_some_and(|maximum| value > maximum);
        return (!out).then(|| json!(value));
    }
    if kind(field) != "string" {
        return None;
    }
    let length = answer.chars().count() as f64;
    if field.f64_prop("minLength").is_some_and(|least| length < least) || field.f64_prop("maxLength").is_some_and(|most| length > most) {
        return None;
    }
    let value = json!(answer);
    let accepted = match field.str_prop("format") {
        Some("email") => email().accepts(&value),
        Some("uri") => url().accepts(&value),
        Some("date") => is_date(answer),
        Some("date-time") => date_time().accepts(&value),
        _ => true,
    };
    accepted.then_some(value)
}

struct Field {
    key: String,
    field: Value,
    options: Option<Vec<Choice>>,
    answer_key: String,
    required: bool,
}

fn declined() -> Value {
    json!({ "action": "decline" })
}

pub fn normalize_codex_mcp_elicitation(value: &Value) -> Option<NativeQuestion> {
    // Zod's record skips this key.
    let mut value = std::borrow::Cow::Borrowed(value);
    if value.prop("requestedSchema").and_then(|form| form.obj_prop("properties")).is_some_and(|properties| properties.contains_key("__proto__")) {
        value.to_mut()["requestedSchema"]["properties"].as_object_mut()?.shift_remove("__proto__");
    }
    let request = request_schema().ok(&value)?;
    let form = request.prop("requestedSchema")?;
    let properties = form.obj_prop("properties")?;
    let entries = js_entries(properties);
    if entries.len() > 20 {
        return None;
    }
    let required: HashSet<&str> = form.arr_prop("required").into_iter().flatten().filter_map(Value::as_str).collect();
    if required.iter().any(|key| !properties.contains_key(*key)) {
        return None;
    }
    let owner = |tool_input: Value, response: Rc<dyn Fn(&ApprovalDecision) -> Value>| NativeQuestion {
        thread_id: request.str_prop("threadId").unwrap_or_default().to_owned(),
        turn_id: request.str_prop("turnId").map(str::to_owned),
        item_id: None,
        is_blocking: None,
        tool_input,
        response,
    };
    let (message, server) = (request.str_prop("message").unwrap_or_default(), request.str_prop("serverName").unwrap_or_default());
    // Codex also uses an empty standard form for an MCP tool-call confirmation.
    // Empty fields do not constitute consent. Preserve only native persistence
    // choices, with the requested target and warning visible before submission.
    if entries.is_empty() {
        let (tool_input, response) = consent(request.prop("_meta"), message, server)?;
        return Some(owner(tool_input, response));
    }
    let mut used_keys = HashSet::new();
    let mut fields = Vec::with_capacity(entries.len());
    for (key, field) in entries {
        let options = choices(field).ok()?;
        // Ambiguous MCP choices
        if kind(field) == "string" && field.prop("enum").is_some() && field.prop("oneOf").is_some() {
            return None;
        }
        let question = filled(field, "description").or(filled(field, "title")).unwrap_or(key);
        let mut answer_key = trim(&format!("{message}\n{question}")).to_owned();
        while used_keys.contains(&answer_key) {
            answer_key += &format!(" ({key})");
        }
        used_keys.insert(answer_key.clone());
        fields.push(Field { key: key.to_owned(), field: field.clone(), options, answer_key, required: required.contains(key) });
    }
    let questions: Vec<Value> = fields
        .iter()
        .map(|entry| {
            let labels: Vec<Value> = entry.options.iter().flatten().map(|option| json!({ "label": option.label })).collect();
            let many = kind(&entry.field) == "array";
            obj! {
                "question": entry.answer_key, "header": format!("{server} · {}", filled(&entry.field, "title").unwrap_or(&entry.key)),
                "options": labels, "allowFreeText": entry.options.is_none(), "required": entry.required, "multiSelect": many,
                "minSelections" ?: given(&entry.field, "minItems").filter(|_| many),
                "maxSelections" ?: given(&entry.field, "maxItems").filter(|_| many),
            }
        })
        .collect();
    let response = Rc::new(move |decision: &ApprovalDecision| form_response(&fields, decision));
    Some(owner(json!({ "questions": questions }), response))
}

fn consent(meta: Option<&Value>, message: &str, server: &str) -> Option<(Value, Rc<dyn Fn(&ApprovalDecision) -> Value>)> {
    let is_consent = meta.is_some_and(|meta| meta.str_prop("codex_approval_kind") == Some("mcp_tool_call"));
    let native = match meta.filter(|_| is_consent) {
        Some(meta) => Some(consent_metadata().ok(meta)?),
        None => None,
    };
    let persists = |scope: &str| {
        let list = native.as_ref().and_then(|native| native.arr_prop("persist"));
        list.into_iter().flatten().any(|value| value.as_str() == Some(scope))
    };
    let mut options: Vec<(&'static str, Option<&'static str>)> = vec![("允许本次", None)];
    if persists("session") {
        options.push(("本会话允许", Some("session")));
    }
    if persists("always") {
        options.push(("始终允许", Some("always")));
    }
    let field = |key: &str| native.as_ref().and_then(|native| filled(native, key));
    let asked = Some(trim(message)).filter(|text| !text.is_empty()).map(str::to_owned);
    let mut parts = vec![Some(asked.unwrap_or_else(|| format!("{server} 请求确认")))];
    parts.push(native.as_ref().map(|_| format!("MCP 服务: {server}")));
    parts.push(field("subtitle").map(str::to_owned));
    parts.push(field("tool_name").map(|name| format!("工具: {name}")));
    for item in native.as_ref().and_then(|native| native.arr_prop("tool_params_display")).into_iter().flatten() {
        let value = item.prop("value").unwrap_or(&Value::Null);
        let shown = value.as_str().map_or_else(|| stringify(value), str::to_owned);
        parts.push(Some(format!("{}: {shown}", item.str_prop("display_name").unwrap_or_default())));
    }
    parts.push(field("riskLevel").map(|level| format!("工具声明的风险级别: {level}")));
    parts.push(persists("always").then(|| "选择“始终允许”会将持续授权选择交给 Codex 保存和管理。".to_owned()));
    let question = trim(&parts.into_iter().flatten().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n")).to_owned();
    if len16(&question) > 16_000 {
        return None;
    }
    let labels: Vec<Value> = options.iter().map(|(label, _)| *label).chain(["拒绝"]).map(|label| json!({ "label": label })).collect();
    let tool_input = json!({ "questions": [{
        "question": question, "header": format!("{} · 确认", field("connector_name").unwrap_or(server)), "options": labels,
        "allowFreeText": false, "required": true, "multiSelect": false,
    }] });
    let response = move |decision: &ApprovalDecision| {
        let ApprovalDecision::Allow { updated_input, .. } = decision else { return json!({ "action": "cancel" }) };
        let input = updated_input.as_ref().and_then(|input| consent_answers().ok(input));
        let answer = input.as_ref().and_then(|input| input.obj_prop("answers")?.get(&question)?.as_str());
        let Some((_, persist)) = answer.and_then(|answer| options.iter().find(|(label, _)| *label == answer)) else { return declined() };
        obj! { "action": "accept", "content": json!({}), "_meta" ?: persist.map(|persist| json!({ "persist": persist })) }
    };
    Some((tool_input, Rc::new(response)))
}

fn form_response(fields: &[Field], decision: &ApprovalDecision) -> Value {
    let ApprovalDecision::Allow { updated_input, .. } = decision else { return json!({ "action": "cancel" }) };
    let Some(input) = updated_input.as_ref().and_then(|input| form_answers().ok(input)) else { return declined() };
    let mut content = Map::new();
    for entry in fields {
        let answer = input.obj_prop("answers").and_then(|answers| answers.get(&entry.answer_key)?.as_str());
        let answer = trim(answer.unwrap_or_default());
        if answer.is_empty() {
            if entry.required {
                return declined();
            }
            continue;
        }
        let result = match &entry.options {
            Some(options) if kind(&entry.field) == "array" => picked(answer, options, &entry.field),
            Some(options) => {
                let Some(choice) = options.iter().find(|option| option.label == answer) else { return declined() };
                if kind(&entry.field) == "boolean" { Some(json!(choice.value == "true")) } else { scalar(&choice.value, &entry.field) }
            }
            None => scalar(answer, &entry.field),
        };
        let Some(result) = result else { return declined() };
        content.insert(entry.key.clone(), result);
    }
    json!({ "action": "accept", "content": content })
}

fn picked(answer: &str, options: &[Choice], field: &Value) -> Option<Value> {
    let picks = selected_choices(answer, options)?;
    let count = picks.len() as f64;
    let distinct = picks.iter().map(|pick| pick.value.as_str()).collect::<HashSet<_>>().len();
    let out =
        distinct != picks.len() || field.f64_prop("minItems").is_some_and(|least| count < least) || field.f64_prop("maxItems").is_some_and(|most| count > most);
    (!out).then(|| picks.iter().map(|pick| json!(pick.value)).collect())
}

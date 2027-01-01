//! Kimi's questions and permission requests as the App shows them, and the
//! person's answers as Kimi expects them.
use std::collections::HashMap;

use indexmap::IndexSet;
use tb_engine_api::{ApprovalDecision, ApprovalScopes};
use tb_js::json::ValueExt;
use tb_js::string::{head16, len16, trim};
use tb_js::{Map, Value, json, obj, object_order, re};

use super::tools::tool_content_text;

fn lower(text: &str) -> String {
    text.to_lowercase()
}

/// `value.trim()` when it is text with something in it.
fn filled(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).map(trim).filter(|text| !text.is_empty())
}

fn question_rows(tool_input: Option<&Value>) -> &[Value] {
    tool_input.and_then(|input| input.arr_prop("questions")).map_or(&[], Vec::as_slice)
}

/// `questions[0]` of the tool input, when it is an object.
fn first_question(tool_input: Option<&Value>) -> Option<&Value> {
    question_rows(tool_input).first().filter(|question| question.is_object())
}

pub fn normalize_kimi_question_input(request: &Value, tool_input: Option<&Value>) -> Value {
    let first = first_question(tool_input);
    let field = |key: &str| filled(first.and_then(|question| question.get(key))).map(str::to_owned);
    let content = tool_content_text(request.prop("toolCall").and_then(|call| call.get("content")));
    let question = field("question")
        .or_else(|| content.map(|text| trim(&text).to_owned()).filter(|text| !text.is_empty()))
        .unwrap_or_else(|| "Choose an option.".to_owned());
    let mut descriptions = HashMap::new();
    for option in first.and_then(|question| question.arr_prop("options")).into_iter().flatten() {
        if let (Some(label), Some(description)) = (option.str_prop("label"), filled(option.get("description"))) {
            descriptions.insert(lower(trim(label)), description);
        }
    }
    let mut seen = IndexSet::new();
    let mut options = Vec::new();
    for option in request.arr_prop("options").into_iter().flatten() {
        if !matches!(option.str_prop("kind"), Some("allow_once" | "allow_always")) {
            continue;
        }
        let label = trim(option.str_prop("name").unwrap_or_default());
        let key = lower(label);
        if label.is_empty() || key == "skip" || !seen.insert(key.clone()) {
            continue;
        }
        options.push(obj! { "label": label, "description" ?: descriptions.get(&key).copied() });
    }
    json!({ "questions": [{
        "question": question,
        "header": field("header").unwrap_or_else(|| "Choice".to_owned()),
        "multi_select": false,
        "options": options,
    }] })
}

#[derive(Clone, Debug, PartialEq)]
pub struct ElicitationOption {
    label: String,
    value: String,
    description: Option<String>,
}

fn elicitation_options(schema: &Value) -> Option<Vec<ElicitationOption>> {
    let titled = |options: &Vec<Value>| -> Vec<ElicitationOption> {
        let option = |option: &Value| {
            let value = option.str_prop("const").unwrap_or_default().to_owned();
            let label = filled(option.get("title")).map_or_else(|| value.clone(), str::to_owned);
            ElicitationOption { label, value, description: filled(option.get("description")).map(str::to_owned) }
        };
        options.iter().map(option).collect()
    };
    let plain = |values: &Vec<Value>| -> Vec<ElicitationOption> {
        let values = values.iter().map(|value| value.as_str().unwrap_or_default().to_owned());
        values.map(|value| ElicitationOption { label: value.clone(), value, description: None }).collect()
    };
    let options = match schema.str_prop("type")? {
        "string" => schema.arr_prop("oneOf").map(titled).or_else(|| schema.arr_prop("enum").map(plain)),
        "array" => {
            let items = schema.prop("items").filter(|items| items.is_object())?;
            items.arr_prop("anyOf").map(titled).or_else(|| items.arr_prop("enum").map(plain))
        }
        _ => None,
    }?;
    if options.is_empty() || options.iter().any(|option| option.label.is_empty() || option.value.is_empty()) {
        return None;
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for option in &options {
        *counts.entry(lower(&option.label)).or_default() += 1;
    }
    let distinct = options.into_iter().map(|option| {
        if counts.get(&lower(&option.label)).is_some_and(|count| *count > 1) {
            ElicitationOption { label: format!("{} ({})", option.label, option.value), ..option }
        } else {
            option
        }
    });
    Some(distinct.collect())
}

struct ElicitationField {
    key: String,
    answer_key: String,
    other_key: Option<String>,
    multi_select: bool,
    required: bool,
    min_items: Option<f64>,
    max_items: Option<f64>,
    options: Vec<ElicitationOption>,
}

pub struct ElicitationForm {
    pub tool_input: Value,
    fields: Vec<ElicitationField>,
}

pub fn normalize_kimi_elicitation_form(request: &Value, raw_tool_input: Option<&Value>) -> Option<ElicitationForm> {
    if request.str_prop("mode") != Some("form") || request.get("sessionId").is_none() {
        return None;
    }
    let requested = request.prop("requestedSchema")?;
    let properties = requested.obj_prop("properties")?;
    let mut entries = object_order::entries(properties);
    if entries.is_empty() {
        return None;
    }
    let required: Vec<&str> = requested.arr_prop("required").into_iter().flatten().filter_map(Value::as_str).collect();
    // Kimi Code 2.12 sends a separate, optional text property for each
    // choice. Pair by key before indexing the original questions or message.
    // Do not swallow standalone inputs or guess from a translated title.
    let mut companions = HashMap::new();
    entries.retain(|&(key, schema)| {
        let Some(base) = key.strip_suffix("_other") else { return true };
        if !re!(r"^q(0|[1-9][0-9]*)$").test(base)
            || !properties.contains_key(base)
            || required.contains(&key)
            || required.contains(&base)
            || schema.str_prop("type") != Some("string")
            || !schema.as_object().is_some_and(|obj| obj.keys().all(|name| matches!(name.as_str(), "type" | "title" | "description")))
        {
            return true;
        }
        companions.insert(base, key);
        false
    });
    let mut answer_keys = IndexSet::new();
    let raw_questions = question_rows(raw_tool_input);
    let request_message = trim(request.str_prop("message").unwrap_or_default());
    let message_lines: Vec<&str> = re!(r"\r?\n").split(request_message).into_iter().map(trim).filter(|line| !line.is_empty()).collect();
    let (mut questions, mut fields) = (Vec::new(), Vec::new());
    for (index, (key, schema)) in entries.iter().enumerate() {
        let options = elicitation_options(schema)?;
        let other_key = companions.get(key).map(|key| (*key).to_owned());
        let raw = raw_questions.get(index).filter(|question| question.is_object());
        let raw_field = |field: &str| filled(raw.and_then(|question| question.get(field)));
        let header = raw_field("header")
            .or_else(|| filled(schema.get("title")))
            .or_else(|| filled(requested.get("title")))
            .map_or_else(|| format!("Question {}", index + 1), str::to_owned);
        let base_question = raw_field("question")
            .or_else(|| filled(schema.get("description")))
            .or_else(|| message_lines.get(index).copied().filter(|_| message_lines.len() == entries.len()))
            .map(str::to_owned)
            .or_else(|| match request_message {
                "" => None,
                message if entries.len() == 1 => Some(message.to_owned()),
                message => Some(format!("{message} ({header})")),
            })
            .unwrap_or_else(|| header.clone());
        let answer_key = if answer_keys.contains(&base_question) { format!("{base_question} ({})", index + 1) } else { base_question };
        answer_keys.insert(answer_key.clone());
        let multi_select = schema.str_prop("type") == Some("array");
        let bound = |name: &str| schema.f64_prop(name).filter(|_| multi_select);
        let required = required.contains(key);
        let rows: Vec<Value> = options.iter().map(|option| obj! { "label": option.label, "description" ?: option.description.as_deref() }).collect();
        questions.push(obj! {
            "question": answer_key,
            "header": header,
            "multi_select": multi_select,
            "required": required,
            "otherField" ?: other_key.as_deref(),
            "min_selections" ?: schema.get("minItems").filter(|_| bound("minItems").is_some()),
            "max_selections" ?: schema.get("maxItems").filter(|_| bound("maxItems").is_some()),
            "options": rows,
        });
        fields.push(ElicitationField {
            key: (*key).to_owned(),
            answer_key,
            other_key,
            multi_select,
            required,
            min_items: bound("minItems"),
            max_items: bound("maxItems"),
            options,
        });
    }
    let background = is_background_question_input("AskUserQuestion", raw_tool_input);
    Some(ElicitationForm { tool_input: obj! { "background" ?: background.then_some(true), "questions": questions }, fields })
}

fn approval_answers(updated_input: Option<&Value>) -> Option<&Map<String, Value>> {
    updated_input?.obj_prop("answers")
}

fn option_for_label<'a>(options: &'a [ElicitationOption], label: &str) -> Option<&'a ElicitationOption> {
    let normalized = lower(trim(label));
    options.iter().find(|option| lower(&option.label) == normalized)
}

fn parse_joined_options<'a>(answer: &str, options: &'a [ElicitationOption]) -> Option<Vec<&'a ElicitationOption>> {
    // For every start: the options the rest of the text names, if it does.
    fn visit<'a>(
        text: &str,
        options: &'a [ElicitationOption],
        known: &mut HashMap<usize, Option<Vec<&'a ElicitationOption>>>,
    ) -> Option<Vec<&'a ElicitationOption>> {
        if text.is_empty() {
            return Some(Vec::new());
        }
        if let Some(found) = known.get(&text.len()) {
            return found.clone();
        }
        let mut result = None;
        for option in options {
            let candidate = head16(text, len16(&option.label));
            if lower(candidate) != lower(&option.label) {
                continue;
            }
            let rest = &text[candidate.len()..];
            if rest.is_empty() {
                result = Some(vec![option]);
                break;
            }
            let Some(tail) = rest.strip_prefix(", ").and_then(|rest| visit(rest, options, known)) else { continue };
            result = Some(std::iter::once(option).chain(tail).collect());
            break;
        }
        known.insert(text.len(), result.clone());
        result
    }
    visit(trim(answer), options, &mut HashMap::new())
}

pub fn render_elicitation_response(form: &ElicitationForm, decision: &ApprovalDecision, aborted: bool) -> Value {
    if aborted {
        return json!({ "action": "cancel" });
    }
    accepted_content(form, decision).map_or_else(|| json!({ "action": "decline" }), |content| json!({ "action": "accept", "content": content }))
}

fn accepted_content(form: &ElicitationForm, decision: &ApprovalDecision) -> Option<Map<String, Value>> {
    let ApprovalDecision::Allow { updated_input, .. } = decision else { return None };
    let input = updated_input.as_ref()?;
    let answers = input.obj_prop("answers")?;
    let selections = input.arr_prop("selections");
    let mut content = Map::new();
    for (index, field) in form.fields.iter().enumerate() {
        let selected = if let (Some(other_key), Some(selections)) = (&field.other_key, selections) {
            // Preserve option positions and literal text separately. A custom
            // answer can contain commas or be identical to an option label.
            let pick = selections.get(index)?;
            if pick.str_prop("question")? != field.answer_key {
                return None;
            }
            let indices = pick.arr_prop("options")?;
            let choices = indices.iter().map(|i| field.options.get(usize::try_from(i.as_u64()?).ok()?)).collect::<Option<Vec<_>>>()?;
            if !field.multi_select && choices.len() > 1 {
                return None;
            }
            if let Some(text) = filled(pick.get("text")) {
                content.insert(other_key.clone(), text.into());
                if !field.multi_select {
                    continue;
                }
            }
            if choices.is_empty() {
                continue;
            }
            choices
        } else {
            // Older cards and workflow answers only carry option labels.
            let raw = answers.get(&field.answer_key).filter(|answer| !answer.is_null()).or_else(|| answers.get(&field.key));
            let Some(raw) = raw.filter(|answer| !answer.is_null() && answer.as_str() != Some("")) else {
                if field.required {
                    return None;
                }
                continue;
            };
            match raw {
                Value::String(text) if !field.multi_select => vec![option_for_label(&field.options, text)?],
                Value::Array(entries) if field.multi_select => {
                    entries.iter().map(|entry| option_for_label(&field.options, entry.as_str()?)).collect::<Option<_>>()?
                }
                Value::String(text) => parse_joined_options(text, &field.options)?,
                _ => return None,
            }
        };
        if !field.multi_select {
            content.insert(field.key.clone(), selected.first()?.value.as_str().into());
            continue;
        }
        let distinct: IndexSet<&str> = selected.iter().map(|option| option.value.as_str()).collect();
        let count = selected.len() as f64;
        if distinct.len() != selected.len()
            || (field.required || field.min_items.unwrap_or(0.0) > 0.0) && selected.is_empty()
            || field.min_items.is_some_and(|least| count < least)
            || field.max_items.is_some_and(|most| count > most)
        {
            return None;
        }
        content.insert(field.key.clone(), distinct.into_iter().collect::<Vec<_>>().into());
    }
    Some(content)
}

fn option_for_kind<'a>(request: &'a Value, kind: &str) -> Option<&'a Value> {
    request.arr_prop("options")?.iter().find(|option| option.str_prop("kind") == Some(kind))
}

fn first_answer(updated_input: Option<&Value>) -> Option<&str> {
    object_order::entries(approval_answers(updated_input)?).into_iter().find_map(|(_, value)| filled(Some(value)))
}

pub fn is_background_question_input(tool_name: &str, input: Option<&Value>) -> bool {
    tool_name == "AskUserQuestion" && input.and_then(|input| input.bool_prop("background")) == Some(true)
}

pub fn first_question_text(input: Option<&Value>) -> Option<String> {
    filled(first_question(input)?.get("question")).map(str::to_owned)
}

pub fn render_permission_response(request: &Value, tool_name: &str, decision: &ApprovalDecision) -> Value {
    let options = || request.arr_prop("options").into_iter().flatten();
    let name = |option: &Value| option.str_prop("name").unwrap_or_default().to_owned();
    let selected = |option: &Value| json!({ "outcome": { "outcome": "selected", "optionId": option.get("optionId") } });
    if let ApprovalDecision::Allow { session, updated_input, .. } = decision {
        let chosen = if tool_name == "AskUserQuestion" {
            first_answer(updated_input.as_ref()).and_then(|answer| options().find(|option| lower(trim(&name(option))) == lower(answer)))
        } else {
            let always = session.then(|| option_for_kind(request, "allow_always")).flatten();
            always.or_else(|| option_for_kind(request, "allow_once"))
        };
        if let Some(option) = chosen {
            return selected(option);
        }
    }
    option_for_kind(request, "reject_once")
        .or_else(|| option_for_kind(request, "reject_always"))
        .or_else(|| options().find(|option| lower(&name(option)) == "skip"))
        .map_or_else(|| json!({ "outcome": { "outcome": "cancelled" } }), selected)
}

pub fn kimi_approval_scopes(request: &Value) -> ApprovalScopes {
    ApprovalScopes { once: option_for_kind(request, "allow_once").map(|_| "once"), session: option_for_kind(request, "allow_always").map(|_| "always") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(input: Value) -> ApprovalDecision {
        ApprovalDecision::Allow { session: false, updated_input: Some(input), on_answer_progress: None }
    }

    #[test]
    fn kimi_212_pairs_optional_other_fields_by_key_and_returns_literal_text() {
        let request = json!({
            "mode":"form", "sessionId":"demo", "message":"Color?\nCities?",
            "requestedSchema":{"type":"object", "properties":{
                "q0": {"type":"string", "oneOf":[{"const":"red", "title":"Red"}]},
                "q1_other": {"type":"string","title":"其他", "description":"Add a city"},
                "q1": {"type":"array", "items":{"anyOf":[{"const":"pair","title":"A, B"},{"const":"c","title":"C"}]}},
                "q0_other": {"type":"string","title":"Other"}
            }}
        });
        let form = normalize_kimi_elicitation_form(&request, None).unwrap();
        assert_eq!(form.fields.len(), 2);
        assert_eq!(form.tool_input["questions"][0]["otherField"], "q0_other");
        assert_eq!(form.tool_input["questions"][1]["question"], "Cities?");
        let reply = |selections: Value| render_elicitation_response(&form, &answer(json!({"answers":{}, "selections":selections})), false);
        assert_eq!(
            reply(json!([
                {"question":"Color?","options":[0],"text":" Green "},
                {"question":"Cities?","options":[0,1],"text":"D, E"}
            ])),
            json!({"action":"accept","content":{"q0_other":"Green","q1":["pair","c"],"q1_other":"D, E"}})
        );
        assert_eq!(
            reply(json!([
                {"question":"Color?","options":[0]},
                {"question":"Cities?","options":[],"text":"C"}
            ])),
            json!({"action":"accept","content":{"q0":"red","q1_other":"C"}})
        );
        assert_eq!(
            reply(json!([
                {"question":"Color?","options":[]},
                {"question":"Cities?","options":[1]}
            ])),
            json!({"action":"accept","content":{"q1":["c"]}})
        );
        assert_eq!(
            reply(json!([
                {"question":"Color?","options":[7]},
                {"question":"Cities?","options":[]}
            ]))["action"],
            "decline"
        );
        assert_eq!(render_elicitation_response(&form, &ApprovalDecision::Deny, true)["action"], "cancel");
    }

    #[test]
    fn kimi_legacy_choices_are_strict_and_unsupported_text_is_not_dropped() {
        let mut request = json!({"sessionId":"demo", "mode":"form", "message":"Color?",
            "requestedSchema":{"properties":{"q0":{"type":"string","enum":["Red","Blue"]}}, "required":["q0"]}});
        let form = normalize_kimi_elicitation_form(&request, None).unwrap();
        assert!(form.tool_input["questions"][0].get("otherField").is_none());
        let respond = |value: &str| render_elicitation_response(&form, &answer(json!({"answers":{"Color?":value}})), false);
        assert_eq!(respond("Blue"), json!({"action":"accept","content":{"q0":"Blue"}}));
        assert_eq!(respond("Green")["action"], "decline");
        request["requestedSchema"]["required"] = json!(["q0_other"]);
        request["requestedSchema"]["properties"]["q0_other"] = json!({"type":"string"});
        assert!(normalize_kimi_elicitation_form(&request, None).is_none());
        request["requestedSchema"]["required"] = json!([]);
        request["requestedSchema"]["properties"]["q0_other"]["pattern"] = "^a".into();
        assert!(normalize_kimi_elicitation_form(&request, None).is_none());
        request["requestedSchema"]["properties"] = json!({"q1_other":{"type":"string"}});
        assert!(normalize_kimi_elicitation_form(&request, None).is_none());
    }
}

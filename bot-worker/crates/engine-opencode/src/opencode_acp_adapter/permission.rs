//! What OpenCode asks the person: permission for a tool call, and forms
//! (`elicitation/create`), shown as question cards.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, ApprovalHandler, ApprovalRequest, ApprovalScopes, Engine, EngineStreamEvent, Locale, ScopedEvent, ToolUse};
use tb_engine_kit::abort_race::race_abort;
use tb_js::json::{Map, ValueExt, to_text};
use tb_js::object_order::entries;
use tb_js::string::trim;
use tb_js::{Promise, Res, Value, json, obj};
use tb_protocol::approval_mode::ApprovalMode;

use super::OpenCodeAcpAdapter;
use super::parse::tool_name_of;
use super::types::{Subagent, Turn, Worker};
use crate::js_values::{first, non_empty_string, number_of};

fn cancelled() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

/// `optionId ? selected(optionId) : cancelled`
fn select(option_id: Option<&str>) -> Value {
    match option_id.filter(|id| !id.is_empty()) {
        Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
        None => cancelled(),
    }
}

/// The id of the first option of one of these kinds.
pub fn option_of_kind<'a>(request: &'a Value, kinds: &[&str]) -> Option<&'a str> {
    let mut options = request.arr_prop("options").into_iter().flatten();
    options.find(|option| option.str_prop("kind").is_some_and(|kind| kinds.contains(&kind)))?.str_prop("optionId")
}

impl Worker {
    /// The child session a permission request is about, if it is one's.
    fn subagent_of_request(&self, request: &Value, tool_call_id: Option<&str>) -> Option<Rc<Subagent>> {
        let session_id = request.str_prop("sessionId").filter(|id| !id.is_empty() && !self.is_session(id));
        let by_session = match session_id {
            Some(id) => self.subagent(id),
            None => {
                let meta = request.prop("toolCall").and_then(|call| call.prop("_meta")).filter(|meta| meta.is_object());
                let of_meta = |key: &str| meta.and_then(|meta| meta.prop(key));
                let child = first([of_meta("opencode/child-session"), of_meta("childSession")]).filter(|child| child.is_object());
                let child_id = first([child.and_then(|child| child.prop("id")), of_meta("opencode/childSessionId"), of_meta("childSessionId")]);
                non_empty_string(child_id).and_then(|id| self.subagent(id))
            }
        };
        by_session.or_else(|| {
            let id = tool_call_id?;
            self.all_subagents().into_iter().find(|sub| {
                let state = sub.state.borrow();
                !state.closed && state.tools.contains_key(id)
            })
        })
    }

    /// Shows what the person is asked about, and the tool call itself if it
    /// has not been announced yet.
    fn announce_permission(&self, turn: &Turn, sub: Option<&Rc<Subagent>>, tool_call_id: &str, tool_name: &str, tool_input: &Value) {
        let event = |session_id: String| ToolUse {
            tool_name: tool_name.to_owned(),
            tool_input: Some(tool_input.clone()),
            tool_use_id: Some(tool_call_id.to_owned()),
            session_id: Some(session_id),
        };
        let first_use = |tool: &mut super::types::ToolState| {
            if tool.emitted_use {
                return false;
            }
            tool.name = tool_name.to_owned();
            tool.raw_input = Some(tool_input.clone());
            tool.emitted_use = true;
            true
        };
        match sub.filter(|sub| !sub.state.borrow().closed) {
            Some(sub) => {
                let unannounced = sub.state.borrow_mut().tools.get_mut(tool_call_id).is_some_and(first_use);
                if unannounced {
                    self.emit_subagent_event(sub, ScopedEvent::ToolUse(event(sub.child_session_id.clone())));
                }
                self.emit_subagent_event(sub, ScopedEvent::PermissionRequest(event(sub.child_session_id.clone())));
            }
            None => {
                let session_id = self.session().unwrap_or_default();
                let unannounced = self.tools.borrow_mut().get_mut(tool_call_id).is_some_and(first_use);
                if unannounced {
                    turn.emit(EngineStreamEvent::ToolUse(event(session_id.clone())));
                }
                turn.emit(EngineStreamEvent::PermissionRequest(event(session_id)));
            }
        }
    }

    /// The running turn, if it can ask the person anything.
    fn asking_turn(&self) -> Option<(Rc<Turn>, ApprovalHandler)> {
        let turn = self.active_turn().filter(|turn| !turn.stop_requested.get())?;
        let ask = turn.on_approval_request.clone()?;
        Some((turn, ask))
    }
}

impl OpenCodeAcpAdapter {
    /// Asks the person; the wait does not count as inactivity. `None` when the
    /// turn ended meanwhile, so that nobody waits for the answer any more.
    async fn ask(&self, worker: &Rc<Worker>, turn: &Rc<Turn>, ask: ApprovalHandler, request: ApprovalRequest) -> Option<ApprovalDecision> {
        worker.pending_permissions.set(worker.pending_permissions.get() + 1);
        self.reset_inactivity_watchdog(worker, turn);
        let decision = race_abort(|| Promise::start(ask(request)), &turn.approvals.signal(), || ApprovalDecision::Deny).await;
        worker.pending_permissions.set(worker.pending_permissions.get().saturating_sub(1));
        if worker.is_current_turn(turn) && !turn.done.get() {
            self.reset_inactivity_watchdog(worker, turn);
        }
        let over = turn.done.get() || turn.stop_requested.get() || worker.removed.get() || worker.is_closing();
        (!over).then(|| decision.unwrap_or(ApprovalDecision::Deny))
    }

    fn approval_request(worker: &Worker, turn: &Turn, tool_name: String, tool_input: Value, scopes: Option<ApprovalScopes>) -> ApprovalRequest {
        ApprovalRequest {
            engine: Engine::Opencode,
            tool_name,
            tool_input,
            worker_name: None,
            cwd: Some(worker.workspace_path.clone()),
            session_id: worker.session(),
            abort_signal: Some(turn.approvals.signal()),
            permission_suggestions: None,
            approval_scopes: scopes,
            supports_answer_progress: false,
        }
    }

    pub(super) async fn handle_permission(self, worker: Rc<Worker>, request: Value) -> Res<Value> {
        let empty = Value::Null;
        let tool_call = request.prop("toolCall").unwrap_or(&empty);
        let tool_call_id = tool_call.str_prop("toolCallId").filter(|id| !id.is_empty());
        let sub = worker.subagent_of_request(&request, tool_call_id);
        let own = request.str_prop("sessionId").is_some_and(|id| worker.is_session(id));
        if worker.removed.get() || worker.session().is_none() || (!own && sub.is_none()) {
            return Ok(cancelled());
        }
        let allow_once = option_of_kind(&request, &["allow_once"]);
        let allow_always = option_of_kind(&request, &["allow_always"]);
        let reject = option_of_kind(&request, &["reject_once", "reject_always"]);

        if worker.approval_mode == ApprovalMode::Bypass {
            return Ok(select(allow_always.or(allow_once)));
        }
        let Some((turn, ask)) = worker.asking_turn() else { return Ok(select(reject)) };

        let tool_name = tool_name_of(tool_call);
        let tool_input = first([tool_call.prop("rawInput")]).cloned().unwrap_or_else(|| {
            obj! { "title" ?: tool_call.str_prop("title").filter(|title| !title.is_empty()) }
        });
        if let Some(id) = tool_call_id {
            worker.announce_permission(&turn, sub.as_ref(), id, &tool_name, &tool_input);
        }

        let offered = |option: Option<&str>| option.is_some_and(|id| !id.is_empty());
        let scopes = ApprovalScopes { once: offered(allow_once).then_some("once"), session: offered(allow_always).then_some("always") };
        let approval = Self::approval_request(&worker, &turn, tool_name, tool_input, Some(scopes));
        let Some(decision) = self.ask(&worker, &turn, ask, approval).await else { return Ok(cancelled()) };
        if let ApprovalDecision::Allow { session, .. } = decision {
            let selected = if session { allow_always.or(allow_once) } else { allow_once.or(allow_always) };
            if offered(selected) {
                return Ok(select(selected));
            }
        } else {
            turn.declined.set(true);
        }
        Ok(select(reject))
    }

    pub(super) async fn handle_elicitation(self, worker: Rc<Worker>, request: Value) -> Res<Value> {
        let answer = |action: &str| Ok(json!({ "action": action }));
        let own = request.str_prop("sessionId").is_some_and(|id| worker.is_session(id));
        if worker.removed.get() || request.str_prop("mode") != Some("form") || !own {
            return answer("cancel");
        }
        let Some((turn, ask)) = worker.asking_turn() else { return answer("decline") };

        worker.touch();
        let Some((fields, questions)) = question_card(&request, turn.locale) else { return answer("decline") };
        let approval = Self::approval_request(&worker, &turn, "AskUserQuestion".to_owned(), json!({ "questions": questions }), None);
        let Some(decision) = self.ask(&worker, &turn, ask, approval).await else { return answer("cancel") };
        let ApprovalDecision::Allow { updated_input, .. } = decision else { return answer("decline") };
        let answers = updated_input.as_ref().and_then(|input| input.obj_prop("answers"));
        match form_content(&fields, answers) {
            Some(content) => Ok(json!({ "action": "accept", "content": content })),
            None => answer("decline"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Choice {
    label: String,
    value: String,
    description: Option<String>,
}

impl Choice {
    fn plain(value: &str) -> Self {
        Self { label: value.to_owned(), value: value.to_owned(), description: None }
    }

    /// `{ const, title, description }`
    fn titled(option: &Value) -> Self {
        let value = option.str_prop("const").unwrap_or_default();
        Self {
            label: non_empty_string(option.prop("title")).unwrap_or(value).to_owned(),
            value: value.to_owned(),
            description: non_empty_string(option.prop("description")).map(str::to_owned),
        }
    }
}

/// One field of a form and the question it became.
pub struct FormField {
    key: String,
    /// The text field next to a choice that takes any other answer.
    other_key: Option<String>,
    answer_key: String,
    kind: String,
    required: bool,
    constrained: bool,
    options: Vec<Choice>,
}

fn is_plain_text(schema: &Value) -> bool {
    schema.str_prop("type") == Some("string") && schema.arr_prop("oneOf").is_none() && schema.arr_prop("enum").is_none()
}

/// The field named `<key>_custom` or `<key>_other` that belongs to a choice.
fn companion_field(entries: &[(&str, &Value)], key: &str, schema: &Value) -> Option<String> {
    let is_choice = match schema.str_prop("type") {
        Some("string") => !is_plain_text(schema),
        Some("array") => schema.prop("items").is_some_and(|items| items.is_object() || items.is_array()),
        _ => false,
    };
    if !is_choice {
        return None;
    }
    let mut candidates = ["_custom", "_other"].iter().map(|suffix| format!("{key}{suffix}"));
    candidates.find(|candidate| entries.iter().any(|(name, other)| name == candidate && is_plain_text(other)))
}

/// Whether the answers are limited to these choices; `None` for a list that
/// does not say what may be in it.
fn choices(schema: &Value, zh: bool) -> Option<(bool, Vec<Choice>)> {
    let listed = |titled: Option<&Vec<Value>>, plain: Option<&Vec<Value>>| -> Option<Vec<Choice>> {
        titled
            .map(|options| options.iter().map(Choice::titled).collect())
            .or_else(|| plain.map(|options| options.iter().filter_map(Value::as_str).map(Choice::plain).collect()))
    };
    match schema.str_prop("type") {
        Some("string") => {
            let options = listed(schema.arr_prop("oneOf"), schema.arr_prop("enum"));
            Some((options.is_some(), options.unwrap_or_default()))
        }
        Some("boolean") => {
            let choice = |label: &str, value: &str| Choice { label: label.to_owned(), value: value.to_owned(), description: None };
            Some((true, vec![choice(if zh { "是" } else { "Yes" }, "true"), choice(if zh { "否" } else { "No" }, "false")]))
        }
        Some("array") => {
            let items = schema.prop("items")?;
            Some((true, listed(items.arr_prop("anyOf"), items.arr_prop("enum"))?))
        }
        _ => Some((false, Vec::new())),
    }
}

/// The form as questions for the App. `None` for a form it cannot show.
fn question_card(request: &Value, locale: Option<Locale>) -> Option<(Vec<FormField>, Vec<Value>)> {
    let form = request.prop("requestedSchema")?;
    let entries = entries(form.obj_prop("properties")?);
    if entries.is_empty() {
        return None;
    }
    let required: HashSet<&str> = form.arr_prop("required").into_iter().flatten().filter_map(Value::as_str).collect();
    let companions: Vec<Option<String>> = entries.iter().map(|(key, schema)| companion_field(&entries, key, schema)).collect();
    let mut answer_keys = HashSet::new();
    let (mut fields, mut questions) = (Vec::new(), Vec::new());

    for ((key, schema), other_key) in entries.iter().zip(&companions) {
        if companions.iter().flatten().any(|companion| companion == key) {
            continue;
        }
        let kind = schema.str_prop("type").filter(|kind| matches!(*kind, "string" | "number" | "integer" | "boolean" | "array"))?;
        let number = questions.len() + 1;
        let header =
            non_empty_string(schema.prop("title")).or_else(|| non_empty_string(form.prop("title"))).map_or_else(|| format!("Question {number}"), str::to_owned);
        let question = non_empty_string(schema.prop("description"))
            .or_else(|| non_empty_string(request.prop("message")).filter(|_| other_key.is_none() && entries.len() == 1))
            .unwrap_or(&header);
        let mut answer_key = question.to_owned();
        if answer_keys.contains(&answer_key) {
            answer_key = format!("{question} ({number})");
        }
        while answer_keys.contains(&answer_key) {
            answer_key = format!("{answer_key} ({key})");
        }
        answer_keys.insert(answer_key.clone());

        let (constrained, options) = choices(schema, locale == Some(Locale::Zh))?;
        let required = required.contains(key);
        let shown = options.iter().filter(|option| !trim(&option.label).is_empty());
        let shown: Vec<Value> = shown.map(|option| obj! { "label": option.label, "description" ?: option.description.as_ref() }).collect();
        questions.push(json!({
            "question": answer_key,
            "header": header,
            "multi_select": kind == "array",
            "required": required,
            "allowFreeText": !constrained || other_key.is_some(),
            "options": shown,
        }));
        fields.push(FormField { key: (*key).to_owned(), other_key: other_key.clone(), answer_key, kind: kind.to_owned(), required, constrained, options });
    }
    Some((fields, questions))
}

fn match_option<'a>(options: &'a [Choice], input: &str) -> Option<&'a Choice> {
    let plain = |text: &str| trim(text).to_lowercase();
    let wanted = plain(input);
    if wanted.is_empty() {
        return None;
    }
    let mut by_value = options.iter();
    by_value.find(|option| plain(&option.value) == wanted).or_else(|| options.iter().find(|option| plain(&option.label) == wanted))
}

/// The answers as the content of the form. `None` when one is missing or is
/// not what the field takes.
fn form_content(fields: &[FormField], answers: Option<&Map<String, Value>>) -> Option<Map<String, Value>> {
    let mut content = Map::new();
    for field in fields {
        let raw = answers.and_then(|answers| answers.get(&field.answer_key).or_else(|| answers.get(&field.key)));
        let Some(raw) = raw.filter(|raw| !raw.is_null() && !raw.as_str().is_some_and(|text| trim(text).is_empty())) else {
            if field.required {
                return None;
            }
            continue;
        };
        let value = match field.kind.as_str() {
            "boolean" => match trim(&to_text(Some(raw))).to_lowercase().as_str() {
                "true" | "yes" | "1" | "是" => json!(true),
                "false" | "no" | "0" | "否" => json!(false),
                _ => return None,
            },
            kind @ ("number" | "integer") => {
                let number = number_of(raw);
                if !number.is_finite() || (kind == "integer" && number.fract() != 0.0) {
                    return None;
                }
                json!(number)
            }
            "array" => {
                let parts: Vec<String> = match raw {
                    Value::Array(items) => items.iter().map(|item| to_text(Some(item)).into_owned()).collect(),
                    other => {
                        let text = to_text(Some(other));
                        let parts = text.split([',', '，', '\n']).map(trim).filter(|part| !part.is_empty());
                        parts.map(str::to_owned).collect()
                    }
                };
                let (mut matched, mut custom) = (Vec::new(), Vec::new());
                for part in parts {
                    match match_option(&field.options, &part) {
                        Some(option) => matched.push(option.value.clone()),
                        None if field.other_key.is_some() => custom.push(part),
                        None => return None,
                    }
                }
                if let Some(other_key) = field.other_key.clone().filter(|_| !custom.is_empty()) {
                    content.insert(other_key, custom.join(", ").into());
                }
                if matched.is_empty() {
                    continue;
                }
                json!(matched)
            }
            _ => {
                let text = to_text(Some(raw));
                let text = trim(&text);
                match match_option(&field.options, text).filter(|_| field.constrained) {
                    Some(option) => json!(option.value),
                    None if !field.constrained => json!(text),
                    None => {
                        content.insert(field.other_key.clone()?, text.into());
                        continue;
                    }
                }
            }
        };
        content.insert(field.key.clone(), value);
    }
    Some(content)
}

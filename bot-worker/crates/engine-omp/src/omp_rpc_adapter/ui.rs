//! Dialogs that OMP and its extensions open: shown as the shared question card
//! or approval, and answered in the shape each kind expects.
use std::cell::Cell;

use tb_engine_api::{ApprovalDecision, ApprovalHandler, ApprovalRequest, Engine, Locale};
use tb_js::json::ValueExt;
use tb_js::string::len16;
use tb_js::timer::set_timeout;
use tb_js::{AbortController, AbortSignal, Map, Res, Value, number, obj};

use super::config::HumanWait;
use super::types::Worker;
use super::wire::{AskResponse, extract_ask_response_selections, filled};
use super::*;
use crate::omp_form::{OmpFieldKind, OmpParsedFormField, parse_omp_form_request};
use crate::omp_rpc_protocol::omp_extension_ui_needs_response;
use tb_engine_pi::pi_question_identity::{PiQuestionSelection, pi_label_answer, pi_question_selection, pi_question_text};
use tb_engine_pi::pi_turn_mapper::pi_question_with_detail;

const EDITOR_PREFILL_LIMIT: usize = 16_000;

/// One dialog that waits for an answer.
struct Dialog {
    worker: Worker,
    /// `OmpExtensionUiRequest`
    request: Value,
    id: String,
    turn: Option<Rc<ActiveOmpTurn>>,
    ask: ApprovalHandler,
    abort_signal: AbortSignal,
    timed_out: Rc<Cell<bool>>,
}

/// What the owner decided on a question card, or `None` when nothing may be answered.
type Answered = Option<Value>;

/// The start of an `extension_ui_response`.
fn response_to(request: &Value) -> Map<String, Value> {
    let mut response = Map::new();
    response.insert("type".to_owned(), "extension_ui_response".into());
    if let Some(id) = request.prop("id") {
        response.insert("id".to_owned(), id.clone());
    }
    response
}

impl Dialog {
    fn respond(&self, key: &str, answer: Value) {
        let mut response = response_to(&self.request);
        response.insert(key.to_owned(), answer);
        self.worker.client.send_extension_ui_response(&Value::Object(response));
    }

    fn send_cancelled(&self) {
        let mut response = response_to(&self.request);
        response.insert("cancelled".to_owned(), true.into());
        if self.timed_out.get() {
            response.insert("timedOut".to_owned(), true.into());
        }
        self.worker.client.send_extension_ui_response(&Value::Object(response));
    }

    fn respond_or_cancel(&self, key: &str, answer: Option<Value>) {
        match answer {
            Some(answer) => self.respond(key, answer),
            None => self.send_cancelled(),
        }
    }

    /// Core splits the native reply card after a blocking AskUserQuestion
    /// whenever the turn/request is not aborted. Track the post-ask segment
    /// boundary so subsequent assistant message_end replies keep
    /// finalTextScope: "segment" and never lose repeated headings.
    fn mark_ask_split_if_active(&self) {
        if let Some(turn) = self.turn.as_ref().filter(|turn| !turn.settled.get() && !self.abort_signal.is_aborted()) {
            turn.start_segment();
        }
    }

    async fn decide(&self, tool_name: &str, tool_input: Value) -> Res<ApprovalDecision> {
        (self.ask)(ApprovalRequest {
            engine: Engine::Omp,
            tool_name: tool_name.to_owned(),
            tool_input,
            worker_name: None,
            cwd: Some(self.worker.cwd.clone()),
            session_id: Some(self.worker.session_key.clone()),
            abort_signal: Some(self.abort_signal.clone()),
            permission_suggestions: None,
            approval_scopes: None,
            supports_answer_progress: false,
        })
        .await
    }

    /// Shows a question card. `None`: it was cancelled, and OMP knows.
    async fn ask(&self, questions: Vec<Value>) -> Res<Option<Answered>> {
        let decision = self.decide("AskUserQuestion", obj! { "questions": questions }).await?;
        self.mark_ask_split_if_active();
        let is_pending = self.worker.take_pending_ui(&self.id);
        match decision {
            ApprovalDecision::Allow { updated_input, .. } if is_pending && !self.abort_signal.is_aborted() => Ok(Some(updated_input)),
            _ => {
                self.send_cancelled();
                Ok(None)
            }
        }
    }

    /// Cancel explicitly so omp never hangs.
    fn give_up(&self) {
        self.worker.take_pending_ui(&self.id);
        self.send_cancelled();
    }

    async fn run(&self) -> Res {
        let request = &self.request;
        let has_items = |key: &str| request.arr_prop(key).is_some_and(|items| !items.is_empty());
        match request.str_prop("method").unwrap_or_default() {
            "confirm" => self.confirm().await,
            "input" => self.free_text(false).await,
            "editor" => self.free_text(true).await,
            "ask" if has_items("questions") => self.questions().await,
            "select" if has_items("options") => self.select().await,
            "form" => self.form().await,
            // Unsupported interactive dialog method.
            _ => {
                self.give_up();
                Ok(())
            }
        }
    }

    async fn confirm(&self) -> Res {
        let request = &self.request;
        let message = request.str_prop("message").unwrap_or_default();
        let decision = self.decide(filled(request, "title").unwrap_or("omp_confirm"), obj! { "message": message }).await?;
        if !self.worker.take_pending_ui(&self.id) || self.abort_signal.is_aborted() {
            if self.timed_out.get() {
                self.send_cancelled();
            }
            return Ok(());
        }
        self.respond("confirmed", Value::from(matches!(decision, ApprovalDecision::Allow { .. })));
        Ok(())
    }

    async fn free_text(&self, is_editor: bool) -> Res {
        let request = &self.request;
        if is_editor && request.str_prop("prefill").is_some_and(|prefill| len16(prefill) > EDITOR_PREFILL_LIMIT) {
            self.give_up();
            return Ok(());
        }
        let title = filled(request, "title");
        let question = pi_question_with_detail(pi_question_text(title.unwrap_or_default(), "omp"), request.str_prop("message"));
        let asked = obj! {
            "header": title.unwrap_or(if is_editor { "Editor" } else { "Input" }),
            "question": question,
            "options": Vec::<Value>::new(),
            "multiSelect": false,
            "allowFreeText": true,
            "required": false,
            "input": obj! {
                "kind": if is_editor { "multiline" } else { "text" },
                "placeholder" ?: filled(request, "placeholder"),
                "prefill" ?: filled(request, "prefill"),
            },
        };
        let Some(input) = self.ask(vec![asked]).await? else { return Ok(()) };
        let selection = pi_question_selection(input.as_ref(), 0).and_then(|selection| selection.text);
        let value = selection.map(Value::from).or_else(|| match pi_label_answer(input.as_ref(), &question)? {
            Value::Array(answers) => answers.iter().find(|answer| answer.is_string()).cloned(),
            answer => Some(answer.clone()).filter(Value::is_string),
        });
        self.respond_or_cancel("value", value);
        Ok(())
    }

    async fn questions(&self) -> Res {
        let questions = self.request.arr_prop("questions").map_or(&[][..], Vec::as_slice);
        let text = |value: &Value, key: &str| value.str_prop(key).unwrap_or_default().to_owned();
        let shown_text = |question: &Value| pi_question_text(&text(question, "question"), &text(question, "id")).to_owned();
        let options = |question: &Value| question.arr_prop("options").cloned().unwrap_or_default();
        let shown = questions.iter().map(|question| {
            let options = options(question).into_iter().map(|option| {
                obj! {
                    "label": pi_question_text(&text(&option, "label"), "(empty)"),
                    "description" ?: filled(&option, "description"),
                }
            });
            obj! {
                "header": filled(question, "header").unwrap_or(&text(question, "id")),
                "question": shown_text(question),
                "multiSelect": question.prop("multi").is_some_and(ValueExt::truthy),
                "allowFreeText": true,
                "options": options.collect::<Vec<_>>(),
            }
        });
        let Some(input) = self.ask(shown.collect()).await? else { return Ok(()) };
        let response = extract_ask_response_selections(input.as_ref());
        let answers = questions.iter().enumerate().map(|(index, question)| {
            let options = options(question);
            let labels: Vec<Option<&str>> = options.iter().map(|option| option.str_prop("label")).collect();
            let position = pi_question_selection(input.as_ref(), index);
            let answer = QuestionAnswer::read(position, &response, question, &shown_text(question), &labels);
            obj! { "id" ?: question.prop("id"), "selectedOptions": answer.selected, "customInput" ?: answer.custom }
        });
        self.respond("answers", answers.collect());
        Ok(())
    }

    async fn select(&self) -> Res {
        let request = &self.request;
        let options = request.arr_prop("options").map_or(&[][..], Vec::as_slice);
        let details = request.arr_prop("optionDetails");
        let is_zh = self.turn.as_ref().and_then(|turn| turn.input.locale) == Some(Locale::Zh);
        let title = filled(request, "title").or_else(|| filled(request, "message")).unwrap_or_default();
        let title = trim(pi_question_text(title, if is_zh { "请选择一项" } else { "Choose an option" }));
        // omp puts all it has to show into the title: the first line asks, what follows is the plan to approve.
        let (header, question) = title.split_once('\n').map_or((title, title), |(line, below)| (trim(line), trim(below)));
        let shown = options.iter().enumerate().map(|(index, label)| {
            let detail = details.and_then(|details| details.get(index));
            obj! {
                "label": pi_question_text(label.as_str().unwrap_or_default(), "(empty)"),
                "description" ?: detail.and_then(|detail| filled(detail, "description")),
            }
        });
        let asked = obj! {
            "header": header,
            "question": question,
            "multiSelect": false,
            "allowFreeText": false,
            "options": shown.collect::<Vec<_>>(),
        };
        let Some(input) = self.ask(vec![asked]).await? else { return Ok(()) };
        if let Some(PiQuestionSelection { options: picked, .. }) = pi_question_selection(input.as_ref(), 0)
            && let [picked] = picked[..]
            && let Some(option) = options.get(picked)
        {
            self.respond("value", option.clone());
            return Ok(());
        }
        let response = extract_ask_response_selections(input.as_ref());
        let chosen = response.answer(question).map(trim).filter(|chosen| !chosen.is_empty());
        self.respond_or_cancel("value", chosen.map(Value::from));
        Ok(())
    }

    async fn form(&self) -> Res {
        let fields = parse_omp_form_request(&self.request);
        if fields.is_empty() {
            self.give_up();
            return Ok(());
        }
        let Some(input) = self.ask(fields.iter().map(shown_field).collect()).await? else { return Ok(()) };
        let response = extract_ask_response_selections(input.as_ref());
        let mut data = Map::new();
        for (index, field) in fields.iter().enumerate() {
            let label = response.answer(pi_question_text(&field.label, &field.name)).unwrap_or_default();
            if let Some(answer) = field_answer(field, pi_question_selection(input.as_ref(), index), label) {
                data.insert(field.name.clone(), answer);
            }
        }
        self.respond("data", Value::Object(data));
        Ok(())
    }
}

/// The options picked for one question of an `ask` dialog.
struct QuestionAnswer {
    selected: Vec<String>,
    custom: Option<String>,
}

impl QuestionAnswer {
    fn read(position: Option<PiQuestionSelection>, response: &AskResponse, question: &Value, shown: &str, labels: &[Option<&str>]) -> Self {
        // 1. Positional selections from card-actions (`askFormPiSelections`) — lossless even when labels contain commas.
        if let Some(PiQuestionSelection { options, text }) = position {
            let selected = options.into_iter().filter_map(|index| labels.get(index).copied().flatten()).map(str::to_owned).collect();
            return Self { selected, custom: text.map(|text| trim(&text).to_owned()).filter(|text| !text.is_empty()) };
        }
        // 2. Object-keyed selections (programmatic / test callers).
        let asked = question.str_prop("question").unwrap_or_default();
        if let Some(selection) = response.object_selections.get(asked) {
            return Self { selected: selection.selected_options.clone(), custom: selection.custom_input.clone() };
        }
        // 3. Label-only fallback.
        let raw = trim(response.answer(asked).or_else(|| response.answer(shown)).unwrap_or_default());
        let is_label = |text: &str| labels.contains(&Some(text));
        if !raw.is_empty() && question.prop("multi").is_some_and(ValueExt::truthy) {
            let parts = raw.split(',').map(trim).filter(|part| !part.is_empty());
            let (selected, custom): (Vec<&str>, Vec<&str>) = parts.partition(|part| is_label(part));
            let custom = Some(custom.join(", ")).filter(|custom| !custom.is_empty());
            return Self { selected: selected.into_iter().map(str::to_owned).collect(), custom };
        }
        match raw {
            "" => Self { selected: Vec::new(), custom: None },
            raw if is_label(raw) => Self { selected: vec![raw.to_owned()], custom: None },
            raw => Self { selected: Vec::new(), custom: Some(raw.to_owned()) },
        }
    }
}

fn is_free_text(kind: OmpFieldKind) -> bool {
    matches!(kind, OmpFieldKind::Text | OmpFieldKind::Textarea | OmpFieldKind::Number)
}

/// One field of a form as a question of the card.
fn shown_field(field: &OmpParsedFormField) -> Value {
    let text = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let free_text = is_free_text(field.kind);
    let options = field.options.iter().filter(|_| !free_text).map(|option| {
        obj! { "label": pi_question_text(&option.label, &option.value), "description" ?: text(&option.description) }
    });
    let input = free_text.then(|| {
        obj! {
            "kind": if field.kind == OmpFieldKind::Textarea { "multiline" } else { "text" },
            "placeholder" ?: text(&field.placeholder),
            "prefill" ?: text(&field.prefill),
        }
    });
    obj! {
        "header": text(&field.header).unwrap_or_else(|| field.name.clone()),
        "question": pi_question_text(&field.label, &field.name),
        "multiSelect": field.kind == OmpFieldKind::Checkbox,
        "allowFreeText": true,
        "required" ?: (!field.required).then_some(false),
        "options": options.collect::<Vec<_>>(),
        "input" ?: input,
    }
}

/// The value of one form field; `None` leaves it out.
fn field_answer(field: &OmpParsedFormField, position: Option<PiQuestionSelection>, label: &str) -> Option<Value> {
    let value_at = |index: &usize| field.options.get(*index).map(|option| option.value.clone());
    let value_of = |text: &str| field.options.iter().find(|option| option.label == text || option.value == text).map(|option| option.value.clone());
    let own_text = |position: &PiQuestionSelection| position.text.as_deref().map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
    let raw = trim(label);
    let not_empty = |text: &str| Some(text.to_owned()).filter(|text| !text.is_empty());
    match field.kind {
        OmpFieldKind::Checkbox => {
            let values: Vec<String> = match &position {
                Some(position) => position.options.iter().filter_map(value_at).chain(own_text(position)).collect(),
                None => {
                    let parts = raw.split(',').map(trim).filter(|part| !part.is_empty());
                    parts.map(|part| value_of(part).unwrap_or_else(|| part.to_owned())).collect()
                }
            };
            Some(Value::from(values))
        }
        OmpFieldKind::Radio | OmpFieldKind::Select => {
            let picked = position.as_ref().and_then(|position| position.options.first().and_then(value_at).or_else(|| own_text(position)));
            picked.or_else(|| value_of(raw)).or_else(|| not_empty(raw)).map(Value::from)
        }
        OmpFieldKind::Number => {
            let text = position.and_then(|position| position.text);
            let raw = text.as_deref().map_or(raw, trim);
            not_empty(raw).map(|raw| Some(number::from_text(&raw)).filter(|number| number.is_finite()).map_or_else(|| raw.into(), Value::from))
        }
        _ => Some(Value::from(position.and_then(|position| position.text).unwrap_or_else(|| label.to_owned()))),
    }
}

impl OmpRpcAdapter {
    /// `request` is an `OmpExtensionUiRequest`.
    pub(super) async fn handle_extension_ui(self, worker: Worker, request: Value) {
        let method = request.str_prop("method").unwrap_or_default();
        if method == "cancel" {
            let target = filled(&request, "targetId").unwrap_or_default();
            let pending = worker.pending_ui.borrow_mut().shift_remove(target);
            if let Some(dialog) = pending {
                dialog.abort();
            }
            return;
        }
        if !omp_extension_ui_needs_response(method) {
            return;
        }

        let id = request.str_prop("id").unwrap_or_default().to_owned();
        let turn = worker.unsettled_turn();
        let ask = match &turn {
            Some(turn) => turn.input.on_approval_request.clone().filter(|_| !turn.aborting.get()),
            None => worker.unsettled_watcher().and_then(|watcher| watcher.on_approval_request.clone()),
        };
        let Some(ask) = ask else {
            let mut response = response_to(&request);
            response.insert("cancelled".to_owned(), true.into());
            worker.client.send_extension_ui_response(&Value::Object(response));
            return;
        };

        let cancel = Rc::new(AbortController::new());
        let timed_out = Rc::new(Cell::new(false));
        let signals = [Some(cancel.signal()), turn.as_ref().map(|turn| turn.abort_scope.signal()), worker.goal_abort_signal()];
        let abort_signal = AbortSignal::any(signals.into_iter().flatten());
        let _timeout = request.f64_prop("timeout").filter(|timeout| *timeout > 0.0).map(|timeout| {
            let (cancel, timed_out) = (cancel.clone(), timed_out.clone());
            set_timeout(timeout as u64, move || {
                timed_out.set(true);
                cancel.abort();
            })
        });
        worker.pending_ui.borrow_mut().insert(id.clone(), cancel);
        let _wait = HumanWait::begin(&self, &worker, turn.clone());
        let dialog = Dialog { worker: worker.clone(), request, id, turn, ask, abort_signal, timed_out };
        if dialog.run().await.is_err() {
            dialog.give_up();
        }
    }
}

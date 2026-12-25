//! What the owner is asked: tool approvals, a command's questions, and the
//! calls the bridge extension makes.
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{ApprovalDecision, ApprovalScopes, ToolCall};
use tb_js::json::ValueExt;
use tb_js::promise::spawn_quiet;
use tb_js::{AbortSignal, Res, Value, hash, json, obj, re};

use super::events::{approval_request, permission_request, question_request, questions};
use super::state::{Turn, Worker};
use super::workers::Slot;
use super::{AUTO_ALLOWED_TOOLS, Adapter, SESSION_GRANT_LIMIT, until_aborted};
use crate::pi_bridge_host::{PiAppToolCall, PiAppToolResult, PiApprovalAnswer, PiApprovalRequest, PiBridgeEvent, PiBridgeHandler};
use crate::pi_native_commands::{PiCommandAnswer, PiCommandQuestion};
use crate::pi_question_identity::{PiLabelMatch, pi_label_answer, pi_label_value, pi_question_selection, pi_question_text};
use crate::pi_rpc_protocol::{PI_ERROR_TEXT_LIMIT, sanitize_pi_error_text};
use crate::pi_turn_mapper::pi_question_with_detail;

const NO_APP_TURN: &str = "No matching active App turn; nothing was sent. Follow this turn's channel instructions and never claim delivery without a receipt.";

/// Ends a wait for the owner however the wait ends.
struct HumanWait(Rc<Adapter>, Rc<Turn>);

impl HumanWait {
    fn begin(adapter: &Rc<Adapter>, turn: &Rc<Turn>) -> Self {
        turn.begin_wait();
        Self(adapter.clone(), turn.clone())
    }
}

impl Drop for HumanWait {
    fn drop(&mut self) {
        self.1.end_wait();
        self.0.note_activity(&self.1);
    }
}

fn command_form(question: &PiCommandQuestion) -> Value {
    let filled = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let options = question.options.iter().map(|option| {
        obj! { "label": pi_question_text(&option.label, &option.value), "description" ?: filled(&option.description) }
    });
    let input = question.text.as_ref().map(|text| {
        obj! {
            "kind": if text.multiline == Some(true) { "multiline" } else { "text" },
            "placeholder" ?: filled(&text.placeholder),
            "prefill" ?: filled(&text.prefill),
        }
    });
    obj! {
        // Non-blank, so the card keeps every option and its answer positions line up with `question.options`.
        // The explanation goes into the text the card shows: what is being confirmed has to be readable there.
        "question": pi_question_with_detail(pi_question_text(&question.title, "Pi"), question.message.as_deref()),
        "options": options.collect::<Vec<_>>(),
        "multiSelect": question.multiple,
        // Stated either way: the shared card offers a free-text box by default, and a typed answer to a pure choice would only cancel it.
        "allowFreeText": question.text.is_some(),
        "input" ?: input,
    }
}

fn command_answer(question: &PiCommandQuestion, asked: &str, updated_input: Option<&Value>) -> PiCommandAnswer {
    // Picked options by position: two fork points or tree entries may share their text.
    if let Some(selection) = pi_question_selection(updated_input, 0) {
        let picked: Option<Vec<String>> = selection.options.iter().map(|position| Some(question.options.get(*position)?.value.clone())).collect();
        return match picked {
            None => PiCommandAnswer::Cancelled,
            Some(picked) if picked.is_empty() => {
                if question.text.is_some() {
                    PiCommandAnswer::Text(selection.text.unwrap_or_default())
                } else {
                    PiCommandAnswer::Cancelled
                }
            }
            Some(picked) if question.multiple => PiCommandAnswer::Values(picked),
            Some(picked) => match <[String; 1]>::try_from(picked) {
                Ok([value]) => PiCommandAnswer::Value(value),
                Err(_) => PiCommandAnswer::Cancelled,
            },
        };
    }
    // A label-only answer (a surface without positions): labels that look alike on the card are never guessed between.
    let raw = pi_label_answer(updated_input, asked);
    let shown = || question.options.iter().map(|option| (pi_question_text(&option.label, &option.value), option.value.as_str()));
    let typed = |text: &str| if question.text.is_some() { PiCommandAnswer::Text(text.to_owned()) } else { PiCommandAnswer::Cancelled };
    if question.multiple {
        // The shared form returns several choices as an array, or as one comma-separated string.
        let labels: Vec<&str> = match raw {
            Some(Value::Array(values)) => values.iter().filter_map(Value::as_str).collect(),
            Some(Value::String(text)) => re!(r"\s*[,，]\s*", "g").split(text).into_iter().filter(|label| !label.is_empty()).collect(),
            _ => return PiCommandAnswer::Cancelled,
        };
        let matches: Vec<_> = labels.iter().map(|label| pi_label_value(shown(), label)).collect();
        if matches.iter().any(|found| matches!(found, PiLabelMatch::Ambiguous)) {
            return PiCommandAnswer::Cancelled;
        }
        let values: Option<Vec<String>> = matches
            .into_iter()
            .map(|found| match found {
                PiLabelMatch::Value(value) => Some(value.to_owned()),
                PiLabelMatch::None | PiLabelMatch::Ambiguous => None,
            })
            .collect();
        return match (values, raw) {
            (Some(values), _) => PiCommandAnswer::Values(values),
            (None, Some(Value::String(text))) => typed(text),
            _ => PiCommandAnswer::Cancelled,
        };
    }
    let answer = match raw {
        Some(Value::Array(values)) => values.iter().find_map(Value::as_str),
        Some(Value::String(text)) => Some(text.as_str()),
        _ => None,
    };
    let Some(answer) = answer else { return PiCommandAnswer::Cancelled };
    match pi_label_value(shown(), answer) {
        PiLabelMatch::Value(value) => PiCommandAnswer::Value(value.to_owned()),
        PiLabelMatch::Ambiguous => PiCommandAnswer::Cancelled,
        PiLabelMatch::None => typed(answer),
    }
}

impl Adapter {
    pub(super) async fn ask_command_question(self: &Rc<Self>, turn: &Rc<Turn>, question: PiCommandQuestion) -> PiCommandAnswer {
        let worker = turn.worker();
        let Some(ask) = turn.input.on_approval_request.clone().filter(|_| !turn.stop_requested.get()) else { return PiCommandAnswer::Cancelled };
        let form = command_form(&question);
        let input = questions(&form);
        let _waiting = HumanWait::begin(self, turn);
        let _ = turn.emit(permission_request("AskUserQuestion", &input, None, &worker.session_id())).await;
        match ask(question_request(&worker, input, turn.signal())).await {
            Ok(ApprovalDecision::Allow { updated_input, .. }) if !turn.stop_requested.get() => {
                command_answer(&question, form.str_prop("question").unwrap_or_default(), updated_input.as_ref())
            }
            _ => PiCommandAnswer::Cancelled,
        }
    }

    pub(super) async fn approve_user_bash(self: &Rc<Self>, turn: &Rc<Turn>, command: &str) -> bool {
        // The owner typed this command; in normal mode it is still confirmed, each time.
        let request = PiApprovalRequest {
            tool_name: "bash".to_owned(),
            tool_call_id: format!("user-bash-{}", hash::uuid()),
            origin: "builtin".to_owned(),
            input: json!({ "command": command }),
            input_truncated: false,
        };
        self.request_approval(&turn.worker(), Some(turn), request, &turn.signal(), false).await.allow
    }

    /// Per-tool approval for `normal` mode. Anything that cannot be asked is denied.
    async fn request_approval(
        self: &Rc<Self>,
        worker: &Rc<Worker>,
        turn: Option<&Rc<Turn>>,
        request: PiApprovalRequest,
        signal: &AbortSignal,
        use_grants: bool,
    ) -> PiApprovalAnswer {
        let (name, origin) = (request.tool_name.as_str(), request.origin.as_str());
        if use_grants {
            // A name alone proves nothing: an extension may register its own `read`. Only Pi's built-in tool and tools this bridge installed pass unasked.
            if origin == "builtin" && AUTO_ALLOWED_TOOLS.contains(&name) {
                return PiApprovalAnswer::allow();
            }
            let installed =
                || turn.is_some_and(|turn| turn.app_tools.borrow().as_ref().is_some_and(|tools| tools.definitions.iter().any(|tool| tool.name == name)));
            if origin == "bridge" && installed() {
                return PiApprovalAnswer::allow();
            }
            // The Host's own search server, registered for this process and not shadowed by one of the owner's.
            let managed = worker.managed_search_prefix.borrow().as_ref().is_some_and(|prefix| !prefix.is_empty() && name.starts_with(prefix.as_str()));
            if managed && origin == "other" {
                return PiApprovalAnswer::allow();
            }
        }
        // A session grant covers the tool it was given for, not a later look-alike from another source.
        let grant = format!("{origin}:{name}");
        let known = self.grants.borrow().get(&worker.session_id()).map(|granted| granted.contains(&grant));
        if use_grants && known == Some(true) {
            return PiApprovalAnswer::allow();
        }
        let asked = turn.filter(|turn| !turn.stop_requested.get()).and_then(|turn| Some((turn, turn.input.on_approval_request.clone()?)));
        let Some((turn, ask)) = asked else { return PiApprovalAnswer::deny("No one is available to approve this tool call") };
        let signal = AbortSignal::any([signal.clone(), turn.signal()]);
        let waiting = HumanWait::begin(self, turn);
        let decision = {
            let (turn, worker, signal, request) = (turn.clone(), worker.clone(), signal.clone(), request.clone());
            async move {
                let event = permission_request(&request.tool_name, &request.input, Some(&request.tool_call_id), &worker.session_id());
                let _ = turn.emit(event).await;
                if signal.is_aborted() {
                    return Ok(ApprovalDecision::Deny);
                }
                let mut question = approval_request(&worker, &request.tool_name, request.input, signal);
                question.approval_scopes = Some(ApprovalScopes { once: Some("once"), session: use_grants.then_some("session") });
                ask(question).await
            }
        };
        let decision = until_aborted(decision, Some(&signal)).await;
        drop(waiting);
        match decision {
            _ if signal.is_aborted() => PiApprovalAnswer::deny("Cancelled"),
            Ok(ApprovalDecision::Allow { session, .. }) => {
                if use_grants && session {
                    let mut grants = self.grants.borrow_mut();
                    let granted = grants.entry(worker.session_id()).or_default();
                    if known.is_none() {
                        // As in the original: of two first grants asked for at once, the later answer is the one kept.
                        granted.clear();
                    }
                    if !granted.contains(&grant) {
                        granted.push(grant);
                    }
                    // Eviction only causes a fresh approval, never a broader permission.
                    while granted.len() > SESSION_GRANT_LIMIT {
                        granted.remove(0);
                    }
                }
                PiApprovalAnswer::allow()
            }
            _ => PiApprovalAnswer::deny("Denied by the owner"),
        }
    }

    fn handle_bridge_event(self: &Rc<Self>, worker: &Rc<Worker>, event: PiBridgeEvent) {
        let (adapter, worker) = (self.clone(), worker.clone());
        match event {
            PiBridgeEvent::SessionStart { trusted, .. } => {
                if trusted.is_some() {
                    worker.trusted.set(trusted);
                }
                // Outside a turn nobody else would notice an extension replacing the session.
                if worker.turn().is_none() && worker.exclusive.get().is_none() {
                    spawn_quiet(async move { adapter.reconcile_session(&worker).await.map(drop) });
                }
            }
            PiBridgeEvent::ModelSelect { .. } => spawn_quiet(async move {
                adapter.refresh_state(&worker).await?;
                adapter.publish_state(&worker);
                Ok(())
            }),
            _ => {}
        }
    }
}

/// Answers the bridge extension of one process.
pub(super) struct BridgeHandler {
    pub adapter: Rc<Adapter>,
    pub slot: Rc<Slot>,
    pub cwd: String,
}

#[async_trait(?Send)]
impl PiBridgeHandler for BridgeHandler {
    async fn trust(&self, _cwd: String) -> Res<String> {
        Ok(self.adapter.store.trust_decision(&self.cwd).await?.unwrap_or_else(|| "undecided".to_owned()))
    }

    async fn instructions(&self) -> Res<Option<String>> {
        let turn = self.slot.worker().and_then(|worker| worker.turn());
        Ok(turn.and_then(|turn| turn.instructions.borrow().clone()))
    }

    async fn approve(&self, request: PiApprovalRequest, signal: AbortSignal) -> Res<PiApprovalAnswer> {
        // The extension starts gated and asks until told otherwise; before the first turn nothing may run unasked.
        let Some(worker) = self.slot.worker() else { return Ok(PiApprovalAnswer::deny("The session is still starting")) };
        if worker.gate.get() == Some(false) {
            return Ok(PiApprovalAnswer::allow());
        }
        let turn = worker.turn();
        let command = request.input.str_prop("command").map(|_| request.tool_call_id.clone());
        let answer = self.adapter.request_approval(&worker, turn.as_ref(), request, &signal, true).await;
        if let Some(id) = command.filter(|_| answer.allow) {
            worker.children.started(&id, false);
        }
        Ok(answer)
    }

    async fn call_tool(&self, call: PiAppToolCall, signal: AbortSignal) -> Res<PiAppToolResult> {
        let turn = self.slot.worker().and_then(|worker| Some((worker.turn().filter(|turn| !turn.stop_requested.get())?, worker)));
        let matching = turn.and_then(|(turn, worker)| {
            let tools = turn.app_tools.borrow().clone().filter(|tools| tools.definitions.iter().any(|tool| tool.name == call.name))?;
            Some((worker, turn, tools))
        });
        let Some((worker, turn, tools)) = matching else { return Ok(PiAppToolResult { text: NO_APP_TURN.to_owned(), is_error: true }) };
        let abort_signal = AbortSignal::any([signal, turn.signal()]);
        let on_activity: Rc<dyn Fn()> = {
            let (adapter, turn) = (self.adapter.clone(), Rc::downgrade(&turn));
            Rc::new(move || {
                if let Some(turn) = turn.upgrade() {
                    adapter.note_activity(&turn);
                }
            })
        };
        let called = (tools.call)(ToolCall {
            name: call.name,
            arguments: call.arguments,
            call_id: call.call_id,
            session_id: worker.session_id(),
            abort_signal: abort_signal.clone(),
            on_activity: Some(on_activity),
        });
        Ok(match called.await {
            Ok(result) => PiAppToolResult { text: result.text, is_error: result.is_error },
            Err(_) if abort_signal.is_aborted() => {
                PiAppToolResult { text: "The App tool call was cancelled; check receipts before retrying.".to_owned(), is_error: true }
            }
            Err(error) => {
                PiAppToolResult { text: format!("App tool failed: {}", sanitize_pi_error_text(error.message(), PI_ERROR_TEXT_LIMIT)), is_error: true }
            }
        })
    }

    fn on_event(&self, event: PiBridgeEvent) {
        // Pi reports session_start before it reads its first command, which is before the worker exists here.
        match self.slot.worker() {
            Some(worker) => self.adapter.handle_bridge_event(&worker, event),
            None => self.slot.keep_event(event),
        }
    }
}

//! Requests that wait for a person: approvals and questions, how they end, and
//! the decision by button or by text.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{ApprovalInput, Channel, PendingApproval, SendInput, ServiceRuntime};
use tb_engine_api::{ApprovalDecision, ApprovalRequest, Engine, Locale};
use tb_js::abort::ListenerGuard;
use tb_js::json::{stringify, stringify_pretty};
use tb_js::promise::spawn_quiet;
use tb_js::string::trim;
use tb_js::timer::set_timeout;
use tb_js::{AbortSignal, Deferred, Map, Promise, Res, Value, hash, obj, re};
use tb_locale::core_locale::render_core_approval_expired;
use tb_locale::host_t;

use super::CardActionInput;
use super::approval_timeouts::CORE_APPROVAL_TIMEOUT_MS;
use super::common::{ActionEvent, object};
use super::questions::{
    QuestionCard, explain_secret_questions, is_ask_user_question_request, normalize_ask_user_questions, pi_selections, questions_value,
    render_core_ask_user_question_card, render_core_ask_user_question_fallback_text, render_core_pending_interrupted_card, render_core_pending_timed_out_card,
};
use tb_cards::approval_scopes::{ApprovalChoice, approval_scope, approval_scope_label, unsupported_approval_scope};
use tb_cards::card_renderer::{ApprovalCardInput, render_core_approval_card};
use tb_cards::managed_card::{send_managed_card, settle_then_update_managed_card, update_managed_card};
use tb_cards::teamwork_question::{
    ResolveContext, TEAMWORK_AUTO_RESOLVE_ANSWER_NOTE, format_autonomous_question_audit_markdown, get_teamwork_autonomous_turn,
    is_side_effect_confirmation_card, resolve_autonomous_ask_user_question,
};
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::{reply_options, send_core_markdown};
use tb_protocol::teamwork::TeamworkQuestionPolicy;

/// Answers a routine question of an autonomous workflow; `None` when a person
/// has to.
///
/// Team work autonomous workflows (`auto_resolve`) auto-resolve routine
/// AskUserQuestion cards deterministically and post an audit note. Cards the Bot
/// marked for the owner's own confirmation (and the conservative fallback's
/// side-effect and tool-consent cards) are never auto-answered.
/// (`upstream_resolve` lets other cards surface so the client orchestrator can
/// consult the live upstream Bot.)
fn auto_resolve(input: &ApprovalInput) -> Option<ApprovalDecision> {
    let request = &input.request;
    let turn = get_teamwork_autonomous_turn(input.conversation_key.as_deref(), input.reply_to.as_deref())?;
    if turn.policy != TeamworkQuestionPolicy::AutoResolve || is_side_effect_confirmation_card(&request.tool_input) {
        return None;
    }
    let resolution = resolve_autonomous_ask_user_question(&request.tool_input, ResolveContext::from(&*turn));
    if resolution.records.is_empty() {
        return None;
    }
    let mut root = object(request.tool_input.clone());
    let locale = input.locale.unwrap_or(Locale::Zh);
    let questions = normalize_ask_user_questions(Some(&request.tool_input), locale);
    let audit = format_autonomous_question_audit_markdown(&resolution.records, locale);
    if let Some(question) = &input.async_question
        && let Some(answer) = question.answer_active_turn.as_ref().filter(|_| !resolution.answers.is_empty())
    {
        let payload = stringify(&obj! {
            "requestId" ?: question.native_request_id.as_deref().filter(|id| !id.is_empty()),
            "answers": answer_list(&resolution.answers),
        });
        let text = format!("Team work auto-resolve answers to request_user_input_async ({TEAMWORK_AUTO_RESOLVE_ANSWER_NOTE}):\n{payload}");
        spawn_quiet(answer(text, None));
    }
    if let Some(on_presented) = &input.on_presented {
        on_presented(None);
    }
    if !audit.is_empty() {
        let (channel, chat_id) = (input.channel.clone(), input.chat_id.clone());
        let options = reply_options(input.reply_to.as_deref(), input.reply_in_thread);
        spawn_quiet(async move { send_core_markdown(&channel, &chat_id, &audit, options).await });
    }
    // The Bot must not take a workflow pick for the owner's answer. Claude reads
    // answers as free text, so the provenance goes inline. Other engines map
    // answers back to exact option labels; they rely on the node prompt's rule
    // that unmarked cards may be auto-answered by the workflow.
    let answers = if request.engine == Engine::Claude {
        let noted = |answer: &Value| Value::from(format!("{} [{TEAMWORK_AUTO_RESOLVE_ANSWER_NOTE}]", answer.as_str().unwrap_or_default()));
        resolution.answers.iter().map(|(question, answer)| (question.clone(), noted(answer))).collect()
    } else {
        resolution.answers
    };
    if !root.get("questions").is_some_and(Value::is_array) {
        root.insert("questions".to_owned(), questions_value(&questions));
    }
    root.insert("answers".to_owned(), Value::Object(answers));
    if matches!(request.engine, Engine::Pi | Engine::Omp) {
        root.insert("selections".to_owned(), pi_selections(&questions, &resolution.form_values));
    }
    Some(ApprovalDecision::Allow { session: false, updated_input: Some(Value::Object(root)), on_answer_progress: None })
}

/// `[{ question, answer }]`
pub(super) fn answer_list(answers: &Map<String, Value>) -> Vec<Value> {
    answers.iter().map(|(question, answer)| obj! { "question": question.as_str(), "answer": answer }).collect()
}

/// Shows the request and waits for its answer. The request is registered as
/// soon as the returned future is first polled, before anything is awaited.
pub async fn request_core_approval(mut input: ApprovalInput) -> Res<ApprovalDecision> {
    if input.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted) {
        return Ok(ApprovalDecision::Deny);
    }
    let is_ask = is_ask_user_question_request(input.request.engine, &input.request.tool_name);
    if is_ask {
        explain_secret_questions(&mut input.request.tool_input, input.locale.unwrap_or(Locale::Zh));
    }
    if is_ask && let Some(decision) = auto_resolve(&input) {
        return Ok(decision);
    }
    let decision = Deferred::new();
    let answered = decision.promise();
    present_request(input, is_ask, decision);
    answered.await
}

/// Registers the request, arms its timeout and its abort, and sends its card.
fn present_request(input: ApprovalInput, is_ask: bool, decision: Deferred<ApprovalDecision>) {
    let request_id = hash::uuid();
    let ApprovalInput { channel, runtime, request, .. } = &input;
    let locale = input.locale.unwrap_or(Locale::Zh);
    let timer = {
        let (channel, runtime, id) = (channel.clone(), runtime.clone(), request_id.clone());
        let (chat_id, options) = (input.chat_id.clone(), reply_options(input.reply_to.as_deref(), input.reply_in_thread));
        set_timeout(CORE_APPROVAL_TIMEOUT_MS, move || {
            let Some(pending) = runtime.pending_approvals.get(&id) else { return };
            pending.cancelled.set(true);
            cleanup_pending_approval(&runtime, &id);
            let unanswered = if is_ask {
                "Nobody answered this question within 29 minutes. The user did not decline it."
            } else {
                "Nobody answered this approval request within 29 minutes, so it was not allowed. The user did not deny it."
            };
            pending.decision.resolve(ApprovalDecision::DenyWith(unanswered.to_owned()));
            let closed = render_core_pending_timed_out_card(pending.ask_user_question_input.is_some(), pending.approval_tool_name.as_deref(), locale);
            let expired = if is_ask {
                host_t!(locale, "问题已过期（29 分钟未提交），没有代你选择答案。仍需回答时可以直接发消息。")
            } else {
                render_core_approval_expired(locale)
            };
            let notice = {
                let channel = channel.clone();
                async move { channel.send(&chat_id, SendInput::Text(expired), options).await }
            };
            spawn_quiet(notice);
            // Flip the pending card read-only IN PLACE so it stops looking
            // answerable (a silent in-place edit doesn't push-notify, so the text
            // notice above still goes out as the audible signal).
            close_card(&channel, &pending, closed);
        })
    };
    let present = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let pending = Rc::new(PendingApproval {
        decision,
        async_question: input.async_question.clone(),
        on_submitted: input.on_submitted.clone(),
        async_task_id: RefCell::new(None),
        submitting: Cell::new(false),
        cancelled: Cell::new(false),
        request_id: request_id.clone(),
        chat_id: input.chat_id.clone(),
        conversation_key: present(&input.conversation_key),
        group: input.group,
        requester_user_id: input.requester_user_id,
        reply_to: present(&input.reply_to),
        reply_in_thread: input.reply_in_thread,
        ask_user_question_input: is_ask.then(|| request.tool_input.clone()),
        approval_engine: Some(request.engine),
        approval_worker_name: present(&request.worker_name),
        approval_tool_name: Some(request.tool_name.clone()),
        approval_tool_input: Some(request.tool_input.clone()),
        approval_scopes: request.approval_scopes,
        supports_answer_progress: request.supports_answer_progress,
        managed_card: RefCell::new(None),
        presentation: RefCell::new(None),
        closed_card: RefCell::new(None),
        timer: RefCell::new(Some(timer)),
        abort_signal: input.abort_signal.clone(),
        abort_handler: RefCell::new(None),
    });

    if input.abort_signal.is_some() || input.async_question.is_some() {
        // The handler owns its listener: `cleanup_pending_approval` takes the
        // handler, which removes the listener, so a request that has ended
        // cannot be ended again by its turn.
        let listener: Rc<RefCell<Option<ListenerGuard>>> = Rc::default();
        let (channel, runtime, weak, own) = (channel.clone(), runtime.clone(), Rc::downgrade(&pending), listener.clone());
        let handler: Rc<dyn Fn()> = Rc::new(move || {
            let _own = &own;
            let Some(pending) = weak.upgrade() else { return };
            pending.cancelled.set(true);
            let closed = render_core_pending_interrupted_card(pending.ask_user_question_input.is_some(), pending.approval_tool_name.as_deref(), locale);
            *pending.closed_card.borrow_mut() = Some(closed.clone());
            cleanup_pending_approval(&runtime, &pending.request_id);
            pending.decision.resolve(ApprovalDecision::Deny);
            // Same treatment as the timeout: flip the pending card read-only IN
            // PLACE so it visibly dies with the turn (/stop, stop button,
            // preempt, goal abort) instead of lingering fully answerable. No
            // extra text notice here — the stop flow already posts its own
            // confirmation.
            close_card(&channel, &pending, closed);
        });
        if let Some(signal) = &input.abort_signal {
            let weak = Rc::downgrade(&handler);
            let guard = signal.on_abort(move |_| {
                if let Some(handler) = weak.upgrade() {
                    handler();
                }
            });
            *listener.borrow_mut() = Some(guard);
        }
        *pending.abort_handler.borrow_mut() = Some(handler);
    }

    runtime.pending_approvals.set(request_id, pending.clone());
    let shown = pending.clone();
    let presentation = Promise::start(async move {
        let sent = if is_ask { present_question(&input, &pending, locale).await } else { present_approval(&input, &pending, locale).await };
        match sent {
            Ok(message_id) if is_ask => {
                if let Some(on_presented) = &input.on_presented {
                    on_presented(message_id.as_deref());
                }
            }
            Ok(_) => {}
            Err(error) => {
                cleanup_pending_approval(&input.runtime, &pending.request_id);
                pending.decision.reject(error);
            }
        }
        Ok(())
    });
    *shown.presentation.borrow_mut() = Some(presentation);
}

/// Shows the final state of a request on its card, if it has one already;
/// otherwise a late receipt of the card does it.
pub(super) fn close_card(channel: &Channel, pending: &PendingApproval, closed: Value) {
    *pending.closed_card.borrow_mut() = Some(closed.clone());
    let handle = pending.managed_card.borrow().clone();
    if let Some(handle) = handle {
        settle_then_update_managed_card(channel, &handle, closed.into(), None);
    }
}

/// A card whose receipt arrived after its request had ended.
pub(super) async fn retire_late_card(channel: &Channel, pending: &PendingApproval, handle: &tb_core_api::ManagedCard) -> Res {
    let closed = pending.closed_card.borrow().clone();
    match closed {
        Some(closed) => {
            update_managed_card(channel, handle, closed.into(), false).await;
            Ok(())
        }
        None => channel.recall_message(handle.message_id()).await,
    }
}

/// Sends the card and binds its handle to the request, so that the submit
/// handler can turn it read-only IN PLACE. `None`: no such card could be sent.
async fn present_card(input: &ApprovalInput, pending: &PendingApproval, card: Value) -> Res<Option<String>> {
    let options = tb_core_api::SendOptions { reply_to: pending.reply_to.clone(), reply_in_thread: input.reply_in_thread };
    let Some(handle) = send_managed_card(&input.channel, &input.chat_id, card.into(), options).await? else { return Ok(None) };
    *pending.managed_card.borrow_mut() = Some(handle.clone());
    if !input.runtime.pending_approvals.has(&pending.request_id) {
        retire_late_card(&input.channel, pending, &handle).await?;
    }
    Ok(Some(handle.message_id().to_owned()))
}

async fn present_question(input: &ApprovalInput, pending: &PendingApproval, locale: Locale) -> Res<Option<String>> {
    let request = &input.request;
    let card = render_core_ask_user_question_card(&QuestionCard {
        request_id: &pending.request_id,
        tool_input: Some(&request.tool_input),
        engine: Some(request.engine),
        worker_name: request.worker_name.as_deref(),
        reply_in_thread: input.reply_in_thread,
        locale,
        selections: None,
        notice: None,
    });
    if let Some(message_id) = present_card(input, pending, card.clone()).await? {
        return Ok(Some(message_id));
    }
    if !input.runtime.pending_approvals.has(&pending.request_id) {
        return Ok(None);
    }
    let sent = send_core_card_with_fallback(CardWithFallback {
        channel: &input.channel,
        chat_id: &input.chat_id,
        card: card.into(),
        fallback_text: &render_core_ask_user_question_fallback_text(Some(&request.tool_input), locale, Some(request.engine), request.worker_name.as_deref()),
        options: reply_options(input.reply_to.as_deref(), input.reply_in_thread),
        locale,
    })
    .await?;
    Ok(Some(sent.message_id).filter(|id| !id.is_empty()))
}

async fn present_approval(input: &ApprovalInput, pending: &PendingApproval, locale: Locale) -> Res<Option<String>> {
    let request = &input.request;
    let card = render_core_approval_card(&ApprovalCardInput {
        request_id: &pending.request_id,
        tool_name: &request.tool_name,
        tool_input: Some(&request.tool_input),
        worker_name: request.worker_name.as_deref(),
        approval_scopes: request.approval_scopes.as_ref(),
        reply_in_thread: input.reply_in_thread,
        locale,
        decided_status: None,
    });
    if present_card(input, pending, card.clone()).await?.is_some() || !input.runtime.pending_approvals.has(&pending.request_id) {
        return Ok(None);
    }
    send_core_card_with_fallback(CardWithFallback {
        channel: &input.channel,
        chat_id: &input.chat_id,
        card: card.into(),
        fallback_text: &render_core_approval_fallback_text(&pending.request_id, request, locale),
        options: reply_options(input.reply_to.as_deref(), input.reply_in_thread),
        locale,
    })
    .await?;
    Ok(None)
}

fn render_core_approval_fallback_text(request_id: &str, request: &ApprovalRequest, locale: Locale) -> String {
    let tool_input = request.tool_input.as_str().map_or_else(|| stringify_pretty(&request.tool_input), str::to_owned);
    let scopes = request.approval_scopes.as_ref();
    let commands = [(ApprovalChoice::Once, "/approve"), (ApprovalChoice::Session, "/approve-session"), (ApprovalChoice::Deny, "/deny")];
    let choices: Vec<String> = commands
        .into_iter()
        .filter(|(choice, _)| approval_scope(scopes, *choice).is_some())
        .map(|(choice, command)| format!("{command} {request_id} ({})", approval_scope_label(scopes, choice, locale, false)))
        .collect();
    let worker_tag = match request.worker_name.as_deref().map(trim).filter(|name| !name.is_empty()) {
        Some(worker) => host_t!(locale, "（来自 @{0}）", worker),
        None => String::new(),
    };
    host_t!(locale, "需要审批{0}：{1}\n\n{2}\n\n请回复 {3}。", worker_tag, request.tool_name.as_str(), tool_input, choices.join(&host_t!(locale, "、")))
}

/// Ends the request for everybody else: its map entry is what makes it live.
pub(super) fn cleanup_pending_approval(runtime: &ServiceRuntime, request_id: &str) {
    let Some(pending) = runtime.pending_approvals.take(request_id) else { return };
    let timer = pending.timer.borrow_mut().take();
    let handler = pending.abort_handler.borrow_mut().take();
    drop((timer, handler));
}

enum Target {
    Id(String),
    Chat,
}

/// The request, the choice, and the reason of a denial.
fn parse_core_approval_text_command(text: &str) -> Option<(Target, ApprovalChoice, Option<String>)> {
    use ApprovalChoice::{Deny, Once, Session};
    let trimmed = trim(text);
    if let Some(internal) = re!(r"^\/approval\s+([A-Za-z0-9_-]+)\s+(once|session|deny)$", "i").exec(trimmed) {
        let choice = match internal.at(2).to_ascii_lowercase().as_str() {
            "once" => Once,
            "session" => Session,
            _ => Deny,
        };
        return Some((Target::Id(internal.at(1).to_owned()), choice, None));
    }
    if let Some(found) = re!(r"^\/approve-session\s+([A-Za-z0-9_-]+)$", "i").exec(trimmed) {
        return Some((Target::Id(found.at(1).to_owned()), Session, None));
    }
    if re!(r"^\/approve-session(?:\s|$)", "i").test(trimmed) {
        return Some((Target::Chat, Session, None));
    }
    if let Some(found) = re!(r"^\/approve\s+([A-Za-z0-9_-]+)$", "i").exec(trimmed)
        && !re!(r"^(?:session|turn|always)$", "i").test(found.at(1))
    {
        return Some((Target::Id(found.at(1).to_owned()), Once, None));
    }
    if let Some(approve) = re!(r"^\/approve(?:\s+(.+))?$", "i").exec(trimmed) {
        let args = approve.at(1).to_lowercase();
        return Some((Target::Chat, if re!(r"\b(?:session|turn|always)\b", "i").test(&args) { Session } else { Once }, None));
    }
    // Only the shape of a request id names a request; any other words are the reason.
    let deny = re!(r"^\/deny(?:\s+([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}))?(?:\s+([\s\S]+))?$", "i").exec(trimmed)?;
    let given = |group| Some(deny.at(group)).filter(|text| !text.is_empty());
    Some((given(1).map_or(Target::Chat, |id| Target::Id(id.to_lowercase())), Deny, given(2).map(str::to_owned)))
}

pub fn is_core_approval_text_command(text: &str) -> bool {
    parse_core_approval_text_command(text).is_some()
}

/// Input of `handleCoreApprovalTextCommand`.
#[derive(Clone)]
pub struct ApprovalTextCommand {
    pub channel: Channel,
    pub runtime: ServiceRuntime,
    pub chat_id: String,
    pub message_id: String,
    pub conversation_key: String,
    pub group: bool,
    pub user_id: Option<i64>,
    pub reply_in_thread: bool,
    pub text: String,
    pub locale: Option<Locale>,
}

/// `CoreApprovalTextCommandResult` of a handled command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalTextOutcome {
    /// `outcome === "success"`; otherwise `noop`.
    pub success: bool,
    /// `once`, `session` or `deny`.
    pub choice: &'static str,
    pub request_id: Option<String>,
    pub reason: Option<&'static str>,
}

fn pending_matches_core_conversation(pending: &PendingApproval, input: &ApprovalTextCommand) -> bool {
    let same = match &pending.conversation_key {
        Some(key) => *key == input.conversation_key,
        None => pending.chat_id == input.chat_id,
    };
    same && pending.group.is_none_or(|group| group == input.group)
}

/// `None`: not such a command.
pub async fn handle_core_approval_text_command(input: ApprovalTextCommand) -> Res<Option<ApprovalTextOutcome>> {
    let Some((target, choice, reason)) = parse_core_approval_text_command(&input.text) else { return Ok(None) };
    let locale = input.locale.unwrap_or(Locale::Zh);
    let options = reply_options(Some(&input.message_id), input.reply_in_thread);
    let choice_name = match choice {
        ApprovalChoice::Once => "once",
        ApprovalChoice::Session => "session",
        ApprovalChoice::Deny => "deny",
    };
    let of_this_user = |pending: &PendingApproval| pending.requester_user_id.is_none() || pending.requester_user_id == input.user_id;
    let pending = match target {
        Target::Id(id) => input.runtime.pending_approvals.get(&id),
        // The oldest one that is this person's to decide.
        Target::Chat => {
            input.runtime.pending_approvals.values().into_iter().find(|pending| pending_matches_core_conversation(pending, &input) && of_this_user(pending))
        }
    };
    let Some(pending) = pending else {
        input.channel.send(&input.chat_id, SendInput::Text(render_approval_no_pending(locale)), options).await?;
        return Ok(Some(ApprovalTextOutcome { success: false, choice: choice_name, request_id: None, reason: Some("no-pending") }));
    };
    let refusal = if !pending_matches_core_conversation(&pending, &input) {
        Some((host_t!(locale, "这个审批请求属于另一个会话。"), "different-conversation"))
    } else if !of_this_user(&pending) {
        Some((host_t!(locale, "这个审批请求属于另一位用户。"), "different-user"))
    } else if pending.ask_user_question_input.is_some() && choice != ApprovalChoice::Deny {
        Some((host_t!(locale, "这个是问题卡片，请在卡片里选择答案，不能用 /approve 代替。"), "ask-user-question"))
    } else if approval_scope(pending.approval_scopes.as_ref(), choice).is_none() {
        Some((unsupported_approval_scope(locale), "unsupported-scope"))
    } else {
        None
    };
    let outcome = |success, reason| Some(ApprovalTextOutcome { success, choice: choice_name, request_id: Some(pending.request_id.clone()), reason });
    if let Some((text, reason)) = refusal {
        input.channel.send(&input.chat_id, SendInput::Text(text), options).await?;
        return Ok(outcome(false, Some(reason)));
    }
    let reply = decide(&input.runtime, &pending, choice, reason.as_deref(), locale);
    let post_reply = {
        let (channel, chat_id, reply) = (input.channel.clone(), input.chat_id.clone(), reply.clone());
        async move { channel.send(&chat_id, SendInput::Text(reply), options).await.map(drop) }
    };
    // Resolve the approval card in place too — so the card reflects the decision
    // whether the operator tapped a button or typed /approve · /deny. Without a
    // card just post the reply.
    show_decision(&input.channel, &pending, choice, &reply, pending.reply_in_thread, locale, post_reply).await?;
    Ok(outcome(true, None))
}

/// Takes the request and gives the engine its answer. Returns the text about it.
fn decide(runtime: &ServiceRuntime, pending: &PendingApproval, choice: ApprovalChoice, reason: Option<&str>, locale: Locale) -> String {
    cleanup_pending_approval(runtime, &pending.request_id);
    pending.decision.resolve(match choice {
        ApprovalChoice::Deny => match reason {
            Some(reason) => ApprovalDecision::DenyWith(format!("Denied by the user. Reason: {reason}")),
            None => ApprovalDecision::Deny,
        },
        _ => ApprovalDecision::Allow { session: choice == ApprovalChoice::Session, updated_input: None, on_answer_progress: None },
    });
    match reason {
        None => approval_scope_label(pending.approval_scopes.as_ref(), choice, locale, true),
        // Of the engines, only Claude takes words with a denial.
        Some(_) if pending.approval_engine == Some(Engine::Claude) => host_t!(locale, "已拒绝，理由已转给 Claude。"),
        Some(_) => host_t!(locale, "已拒绝。当前引擎收不到理由，需要的话请另发一条消息说明。"),
    }
}

/// Flips the card to its decided state IN PLACE (buttons removed). `post_reply`
/// is only needed without a card or when that update fails.
async fn show_decision(
    channel: &Channel,
    pending: &PendingApproval,
    choice: ApprovalChoice,
    reply: &str,
    reply_in_thread: bool,
    locale: Locale,
    post_reply: impl Future<Output = Res> + 'static,
) -> Res {
    let handle = pending.managed_card.borrow().clone();
    let Some(handle) = handle else { return post_reply.await };
    // The card status carries an emoji marker; the plain reply text stays as-is.
    let status = format!("{} {reply}", if choice == ApprovalChoice::Deny { "⛔" } else { "✅" });
    let card = render_core_approval_card(&ApprovalCardInput {
        request_id: &pending.request_id,
        tool_name: pending.approval_tool_name.as_deref().unwrap_or_default(),
        tool_input: pending.approval_tool_input.as_ref(),
        worker_name: pending.approval_worker_name.as_deref(),
        approval_scopes: pending.approval_scopes.as_ref(),
        reply_in_thread,
        locale,
        decided_status: Some(&status),
    });
    settle_then_update_managed_card(channel, &handle, card.into(), Some(Box::new(move || Box::pin(post_reply))));
    Ok(())
}

pub(super) fn render_approval_no_pending(locale: Locale) -> String {
    host_t!(locale, "没有待处理的审批。")
}

/// The conversation a request belongs to, for the access check of its answer.
pub(super) fn conversation_of(pending: &PendingApproval) -> String {
    pending.conversation_key.clone().unwrap_or_else(|| format!("lark:{}", pending.chat_id))
}

/// Whether the action comes from this request's card, chat and person.
pub(super) fn pending_core_approval_matches_event(pending: &PendingApproval, input: &CardActionInput, conversation_key: &str) -> bool {
    let event = &input.event;
    let expected_chat_id = conversation_key.strip_prefix("lark:").unwrap_or(&pending.chat_id);
    let same_card = pending.managed_card.borrow().as_ref().is_none_or(|card| card.message_id().is_empty() || card.message_id() == event.message_id);
    (event.chat_id == pending.chat_id || event.chat_id == expected_chat_id)
        && same_card
        && pending.requester_user_id.is_none_or(|user_id| user_id == input.user_id())
}

/// Waits until the receipt of the request's card has bound its handle.
pub(super) async fn presented(pending: &PendingApproval) {
    let presentation = pending.presentation.borrow().clone();
    if let Some(presentation) = presentation {
        let _ = presentation.await;
    }
}

/// A button of an approval card. `decision` is `allow_once`, `allow_session` or
/// `deny`.
pub(super) async fn handle_approval(
    input: &CardActionInput,
    value: &Map<String, Value>,
    request_id: &str,
    decision: &str,
    locale: Locale,
    reply_in_thread: bool,
) -> Res<bool> {
    let metadata = |reason: Option<&str>| object(obj! { "decision": decision, "requestId": request_id, "reason" ?: reason });
    let event = |outcome, metadata| ActionEvent { action: "approval", outcome: Some(outcome), detail: Some("approval".to_owned()), metadata };
    let no_pending = || input.reply(render_approval_no_pending(locale), reply_in_thread);
    let Some(pending) = input.runtime.pending_approvals.get(request_id) else {
        let group = value.get("bridgeChatType").and_then(Value::as_str) == Some("group");
        if let Some(scope) = input.scope(&format!("lark:{}", input.event.chat_id), group) {
            scope.turn_completed(event("noop", metadata(Some("no-pending")))).await;
        }
        no_pending().await?;
        return Ok(true);
    };
    let (conversation_key, group) = (conversation_of(&pending), pending.group.unwrap_or(false));
    let in_thread = pending.reply_in_thread || reply_in_thread;
    if !pending_core_approval_matches_event(&pending, input, &conversation_key) {
        no_pending().await?;
        return Ok(true);
    }
    if !input.ensure_access(&conversation_key, group, in_thread, "approval").await? {
        return Ok(true);
    }
    presented(&pending).await;
    // Same race guard as the AskUserQuestion form submit: if the timeout or an
    // abort settled this approval during the access-check awaits, don't flip the
    // card to a decided state the engine never received.
    if !input.runtime.pending_approvals.has(request_id) {
        no_pending().await?;
        return Ok(true);
    }
    let choice = match decision {
        "allow_once" => ApprovalChoice::Once,
        "allow_session" => ApprovalChoice::Session,
        _ => ApprovalChoice::Deny,
    };
    if approval_scope(pending.approval_scopes.as_ref(), choice).is_none() {
        input.reply(unsupported_approval_scope(locale), reply_in_thread).await?;
        return Ok(true);
    }
    let reply = decide(&input.runtime, &pending, choice, None, locale);
    let post_reply = {
        let (input, reply) = (input.clone(), reply.clone());
        async move { input.reply(reply, in_thread).await }
    };
    show_decision(&input.channel, &pending, choice, &reply, in_thread, locale, post_reply).await?;
    if let Some(scope) = input.scope(&conversation_key, group) {
        scope.turn_completed(event("success", metadata(None))).await;
    }
    Ok(true)
}

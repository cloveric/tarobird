//! A submitted question form: what was answered, and how the answer reaches the
//! turn that asked, or a follow-up when that turn has ended.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{ContinuationAnchor, InactiveQuestion, PendingApproval, QueueCard, SendInput, SendOptions};
use tb_delivery::delivery::reply_options;
use tb_engine_api::errors::STEERING_REJECTED;
use tb_engine_api::{AnswerPhase, AnswerProgress, ApprovalDecision, Engine, Locale};
use tb_js::json::stringify;
use tb_js::string::{compare_code_units, trim};
use tb_js::time::now_ms;
use tb_js::{Map, Promise, Res, Value, obj, path, spawn};
use tb_locale::host_t;
use tb_media::chat_queue::EnqueueOptions;
use tb_media::message_normalizer::ChatMode;
use tb_state::session_store::SessionStore;

use super::CardActionInput;
use super::approval::{
    answer_list, cleanup_pending_approval, close_card, conversation_of, pending_core_approval_matches_event, presented, render_approval_no_pending,
    retire_late_card,
};
use super::choice::run_core_card_choice;
use super::common::{ActionEvent, chat_type, object};
use super::form_value::{FormInspection, inspect_core_card_action_form_value};
use super::questions::{
    Question, QuestionCard, answer_text, elicitation_selections, normalize_ask_user_questions, pi_selections, questions_value,
    render_core_ask_user_question_card, render_core_ask_user_question_retry_sent_card, render_core_ask_user_question_submitted_card,
    render_core_pending_closed_card, selected_count, selected_values,
};
use super::turn::CardTurn;
use tb_cards::managed_card::{send_managed_card, settle_then_update_managed_card, update_managed_card};
use tb_cards::question_feedback::{AsyncAnswerPhase, async_answer_feedback, question_feedback};
use tb_cards::teamwork_question::is_side_effect_confirmation_card;
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};

/// Reports how a queued or delivered answer goes on.
pub(super) type OnAnswerPhase = Rc<dyn Fn(AsyncAnswerPhase)>;

/// Cause-neutral notice for a submit on a choice card that is no longer
/// pending. Deliberately does NOT claim "expired / the task continued with the
/// default option": the pending entry is also gone after a /stop-style abort,
/// where neither is true.
fn render_core_choice_no_longer_active(locale: Locale) -> String {
    host_t!(locale, "该选择已失效（超时或任务已结束/停止）。想继续的话，直接发消息说明你的选择即可。")
}

fn inactive_question_card(locale: Locale) -> Value {
    render_core_pending_closed_card("", &host_t!(locale, "问题已失效"), render_core_choice_no_longer_active(locale))
}

/// A late submit on a dead form: say what actually happened instead of the
/// terse "no pending approval" (which reads as a broken button). The copy stays
/// cause-neutral — this handler can't tell a 29-minute timeout from a
/// /stop-style abort, and claiming "expired, task continued with the default
/// option" is a fabrication when the turn was stopped.
async fn close_dead_form(input: &CardActionInput, request_id: &str, locale: Locale, reply_in_thread: bool) -> Res {
    let event = &input.event;
    let group = input.channel.get_chat_mode(&event.chat_id).await? == ChatMode::Group;
    if input.ensure_access(&format!("lark:{}", event.chat_id), group, reply_in_thread, "approval").await? {
        let question = InactiveQuestion {
            chat_id: event.chat_id.clone(),
            message_id: event.message_id.clone(),
            request_id: request_id.to_owned(),
            card: inactive_question_card(locale).into(),
        };
        let _ = input.channel.close_inactive_question(question).await;
    }
    input.reply(render_core_choice_no_longer_active(locale), reply_in_thread).await
}

/// One submit of a form that is still open.
struct Submit<'a> {
    input: &'a CardActionInput,
    pending: &'a Rc<PendingApproval>,
    questions: Vec<Question>,
    form: FormInspection,
    conversation_key: String,
    group: bool,
    reply_in_thread: bool,
    locale: Locale,
}

fn sorted(mut keys: Vec<String>) -> Vec<String> {
    keys.sort_by(|a, b| compare_code_units(a, b));
    keys
}

impl Submit<'_> {
    fn is_live(&self) -> bool {
        self.input.runtime.pending_approvals.has(&self.pending.request_id)
    }

    /// Record that the submit ARRIVED, before any of the branches below can
    /// swallow it. Only the stop button was writing a timeline entry, so a "I
    /// pressed submit and nothing happened" report could not be told apart from
    /// "the click never reached the bridge" — the logs were silent either way.
    /// Field names only: the values are the operator's own answers.
    async fn log(&self, outcome: &str, detail: &str) {
        let Some(scope) = self.input.scope(&self.conversation_key, self.group) else { return };
        let form = &self.form.value;
        let answered: Vec<&str> = form.iter().filter(|(_, value)| !selected_values(Some(value)).is_empty()).map(|(key, _)| key.as_str()).collect();
        let action_fields = self.input.event.action.as_object().map(|action| action.keys().cloned().collect()).unwrap_or_default();
        let metadata = object(obj! {
            "requestId": self.pending.request_id.as_str(),
            "questions": self.questions.len(),
            "answeredFields": answered,
            "formFields": sorted(form.keys().cloned().collect()),
            "formValueSource" ?: self.form.source.as_deref(),
            "formValueCandidates": self.form.candidate_paths,
            "normalizedActionFields": sorted(action_fields),
            "rawTopLevelFields": ["action", "event"],
        });
        scope.engine_event(ActionEvent { action: "choice", outcome: Some(outcome), detail: Some(detail.to_owned()), metadata }).await;
    }

    /// Re-prompting with a plain text message is NOT enough, and a submitted
    /// card can remain client-locked even after an in-place update: the retry
    /// looks editable, but a second click never emits a callback. Do not reuse
    /// it. Send a brand-new card that carries over any picks we received, then
    /// retire the old one.
    async fn retry(&self, notice: &str) -> Res {
        let (input, pending) = (self.input, self.pending);
        let card = render_core_ask_user_question_card(&QuestionCard {
            request_id: &pending.request_id,
            tool_input: pending.ask_user_question_input.as_ref(),
            engine: pending.approval_engine,
            worker_name: pending.approval_worker_name.as_deref(),
            reply_in_thread: self.reply_in_thread,
            locale: self.locale,
            selections: Some(&self.form.value),
            notice: Some(notice),
        });
        let previous = pending.managed_card.borrow().clone();
        let options = SendOptions { reply_to: pending.reply_to.clone(), reply_in_thread: self.reply_in_thread };
        let retry = send_managed_card(&input.channel, &input.event.chat_id, card.clone().into(), options).await?;
        if let Some(retry) = &retry {
            *pending.managed_card.borrow_mut() = Some(retry.clone());
            if !self.is_live() {
                retire_late_card(&input.channel, pending, retry).await?;
                self.log("rejected", "choice_no_longer_active").await;
                return Ok(());
            }
        } else {
            send_core_card_with_fallback(CardWithFallback {
                channel: &input.channel,
                chat_id: &input.event.chat_id,
                card: card.into(),
                fallback_text: notice,
                options: reply_options(pending.reply_to.as_deref(), self.reply_in_thread),
                locale: self.locale,
            })
            .await?;
            *pending.managed_card.borrow_mut() = None;
        }
        if let Some(previous) = previous {
            let mut retired = object(render_core_ask_user_question_retry_sent_card(notice, self.locale));
            let confirmation = pending.ask_user_question_input.as_ref().is_some_and(is_side_effect_confirmation_card);
            if let Some(retry) = retry.filter(|_| confirmation) {
                retired.insert("teamworkConfirmationReplacedBy".to_owned(), retry.message_id().into());
            }
            settle_then_update_managed_card(&input.channel, &previous, Value::Object(retired).into(), None);
        }
        Ok(())
    }

    /// Backstop for clients that don't enforce the form's `required`: a required
    /// question must have an answer, including a required multi-select. `None`
    /// when the answers are complete.
    fn rejection(&self, answers: &Map<String, Value>) -> Option<String> {
        let locale = self.locale;
        let counts: Vec<usize> =
            (0..self.questions.len()).map(|index| selected_count(&self.questions[index], self.pending.approval_engine, &self.form.value, index)).collect();
        let counted = || self.questions.iter().zip(&counts).map(|(question, count)| (question, *count as f64));
        let unanswered = |question: &Question| answers.get(&question.question).and_then(Value::as_str).is_none_or(|answer| trim(answer).is_empty());
        let missing: Vec<&str> = counted()
            .filter(|(question, count)| question.required && *count == 0.0 && unanswered(question))
            .map(|(question, _)| question.header.as_str())
            .collect();
        let mut notices = Vec::new();
        if !missing.is_empty() {
            notices.push(host_t!(locale, "请先选择：{0}", missing.join(&host_t!(locale, "、"))));
        }
        for (question, count) in counted() {
            if let Some(minimum) = question.min_selections.filter(|minimum| question.multi_select && count > 0.0 && count < *minimum) {
                notices.push(host_t!(locale, "{0}：请至少选择 {1} 项", question.header.as_str(), minimum));
            }
        }
        for (question, count) in counted() {
            if let Some(maximum) = question.max_selections.filter(|maximum| question.multi_select && count > *maximum) {
                notices.push(host_t!(locale, "{0}：最多选择 {1} 项", question.header.as_str(), maximum));
            }
        }
        (!notices.is_empty()).then(|| notices.join(&host_t!(locale, "；")))
    }

    fn decision_input(&self, answers: &Map<String, Value>) -> Value {
        let mut root = self.pending.ask_user_question_input.clone().map(object).unwrap_or_default();
        if !root.get("questions").is_some_and(Value::is_array) {
            root.insert("questions".to_owned(), questions_value(&self.questions));
        }
        root.insert("answers".to_owned(), Value::Object(answers.clone()));
        let selections = match self.pending.approval_engine {
            Some(Engine::Pi | Engine::Omp) => Some(pi_selections(&self.questions, &self.form.value)),
            Some(Engine::Antigravity) => Some(elicitation_selections(&self.questions, Engine::Antigravity, &self.form.value)),
            Some(Engine::Kimi) if self.questions.iter().any(|q| q.has_other_field) => {
                Some(elicitation_selections(&self.questions, Engine::Kimi, &self.form.value))
            }
            _ => None,
        };
        if let Some(selections) = selections {
            root.insert("selections".to_owned(), selections);
        }
        Value::Object(root)
    }
}

/// Whether nothing may still follow a phase.
fn ends_answer(phase: AsyncAnswerPhase) -> bool {
    use AsyncAnswerPhase::*;
    matches!(phase, Finished | Interrupted | Failed | Skipped | Blocked)
}

/// The receipt of an asynchronous answer, which follows the answer through the
/// queue and its follow-up turn.
struct AsyncReceipt {
    input: CardActionInput,
    pending: Rc<PendingApproval>,
    answers: Map<String, Value>,
    locale: Locale,
    started_at: i64,
    phase: Cell<Option<AsyncAnswerPhase>>,
    ready: Cell<bool>,
    closed: Cell<bool>,
}

impl AsyncReceipt {
    fn followup(&self) -> Option<Value> {
        let phase = self.phase.get()?;
        Some(obj! { "version": 1, "startedAt": self.started_at, "phase": phase.as_str(), "locale": self.locale.as_str() })
    }

    fn cancel_value(&self) -> Option<Value> {
        let pending = &self.pending;
        let task_id = pending.async_task_id.borrow().clone().filter(|_| self.phase.get() == Some(AsyncAnswerPhase::Queued))?;
        Some(obj! {
            "cctb_lark": "stop",
            "taskId": task_id,
            "conversationKey": conversation_of(pending),
            "bridgeChatType": chat_type(pending.group.unwrap_or(false)),
            "replyInThread" ?: pending.reply_in_thread.then_some(true),
        })
    }

    fn card(&self, feedback: &str) -> Value {
        let (followup, cancel) = (self.followup(), self.cancel_value());
        render_core_ask_user_question_submitted_card(
            self.pending.ask_user_question_input.as_ref(),
            &self.answers,
            self.locale,
            Some(feedback),
            followup.as_ref(),
            cancel.as_ref(),
        )
    }

    fn report(&self, phase: AsyncAnswerPhase) {
        if self.closed.get() || self.phase.get() == Some(phase) {
            return;
        }
        self.phase.set(Some(phase));
        self.closed.set(ends_answer(phase));
        // Queue admission can start/finish before submit returns. Buffer that
        // state until the initial receipt is enqueued so it cannot overwrite it.
        if self.ready.get() {
            close_card(&self.input.channel, &self.pending, self.card(&async_answer_feedback(phase, self.locale)));
        }
    }
}

/// The form was submitted.
pub(super) async fn handle_question_submit(input: &CardActionInput, request_id: &str, locale: Locale, reply_in_thread: bool) -> Res<bool> {
    let runtime = &input.runtime;
    let Some(pending) = runtime.pending_approvals.get(request_id) else {
        close_dead_form(input, request_id, locale, reply_in_thread).await?;
        return Ok(true);
    };
    let (conversation_key, group) = (conversation_of(&pending), pending.group.unwrap_or(false));
    let in_thread = pending.reply_in_thread || reply_in_thread;
    if !pending_core_approval_matches_event(&pending, input, &conversation_key) {
        input.reply(render_approval_no_pending(locale), reply_in_thread).await?;
        return Ok(true);
    }
    if !input.ensure_access(&conversation_key, group, in_thread, "approval").await? {
        return Ok(true);
    }

    // The published card may be clicked before its send acknowledgement binds
    // the handle. Wait for that receipt before choosing an in-place update or a
    // fallback message, and respect cancellation while the receipt was pending.
    presented(&pending).await;
    if !runtime.pending_approvals.get(request_id).is_some_and(|current| Rc::ptr_eq(&current, &pending)) {
        input.reply(render_core_choice_no_longer_active(locale), in_thread).await?;
        return Ok(true);
    }
    let other_card = || pending.managed_card.borrow().as_ref().is_some_and(|card| card.message_id() != input.event.message_id);
    if pending.submitting.get() || (pending.async_question.is_some() && other_card()) {
        return Ok(true);
    }
    let submit = Submit {
        input,
        pending: &pending,
        questions: normalize_ask_user_questions(pending.ask_user_question_input.as_ref(), locale),
        form: inspect_core_card_action_form_value(&input.event.action),
        conversation_key,
        group,
        reply_in_thread: in_thread,
        locale,
    };
    // The whole form arrives in one submit.
    let answers: Map<String, Value> = submit
        .questions
        .iter()
        .enumerate()
        .map(|(index, question)| (question.question.clone(), answer_text(question, pending.approval_engine, &submit.form.value, index).into()))
        .collect();
    if let Some(notice) = submit.rejection(&answers) {
        pending.submitting.set(true);
        let _submitting = Submitting(&pending);
        submit.retry(&notice).await?;
        submit.log("rejected", "choice_invalid_selection_count").await;
        return Ok(true);
    }
    submit.log("received", "choice_submit").await;

    // Re-check AFTER the access-check awaits: the 29-minute timer or a turn abort
    // may have settled this approval inside that window (both delete the entry
    // via cleanup). The resolve below would then be a silent no-op — flipping the
    // card to "已提交" would acknowledge a decision the engine never received.
    // Treat it as the no-pending case instead.
    if !submit.is_live() {
        let handle = pending.managed_card.borrow().clone();
        if let Some(handle) = handle {
            update_managed_card(&input.channel, &handle, inactive_question_card(locale).into(), false).await;
        }
        input.reply(render_core_choice_no_longer_active(locale), in_thread).await?;
        return Ok(true);
    }

    let receipt = Rc::new(AsyncReceipt {
        input: input.clone(),
        pending: pending.clone(),
        answers: answers.clone(),
        locale,
        started_at: now_ms(),
        phase: Cell::new(None),
        ready: Cell::new(false),
        closed: Cell::new(false),
    });
    if pending.async_question.is_some() {
        if pending.submitting.replace(true) {
            return Ok(true);
        }
        let _submitting = Submitting(&pending);
        let on_phase = pending.managed_card.borrow().is_some().then(|| -> OnAnswerPhase {
            let receipt = receipt.clone();
            Rc::new(move |phase| receipt.report(phase))
        });
        // Validation/binding reads happen before delivery; failures are safe to
        // retry.
        let delivery = submit_async_question(input, &pending, &answers, locale, on_phase).await.unwrap_or(Submission::Retry);
        // A stop/timeout while the transport was in flight owns the terminal UI.
        if !submit.is_live() {
            return Ok(true);
        }
        let (title, text) = match delivery {
            Submission::Accepted => (None, ""),
            Submission::Retry => {
                submit.retry(&host_t!(locale, "当前任务尚未接收答案，请重试。")).await?;
                return Ok(true);
            }
            Submission::Unknown => (Some("答案提交结果未确认"), "暂时无法确认任务是否收到，请查看后续回复再决定是否重发。你的答案：\n\n{0}"),
            Submission::Expired => (Some("问题已失效"), "任务或会话已变化，本次没有发送答案。\n\n{0}"),
        };
        if let Some(title) = title {
            cleanup_pending_approval(runtime, request_id);
            pending.decision.resolve(ApprovalDecision::Deny);
            let given = |question: &Question| format!("{}\n{}", question.question, answers.str_or_empty(&question.question));
            let summary = submit.questions.iter().map(given).collect::<Vec<_>>().join("\n\n");
            let closed = render_core_pending_closed_card("", &host_t!(locale, title), host_t!(locale, text, summary));
            *pending.closed_card.borrow_mut() = Some(closed.clone());
            let handle = pending.managed_card.borrow().clone();
            if let Some(handle) = handle {
                update_managed_card(&input.channel, &handle, closed.into(), false).await;
            }
            return Ok(true);
        }
    }

    accept(submit, receipt, answers).await?;
    Ok(true)
}

/// `finally { pending.submitting = false; }`
struct Submitting<'a>(&'a PendingApproval);

impl Drop for Submitting<'_> {
    fn drop(&mut self) {
        self.0.submitting.set(false);
    }
}

trait Texts {
    fn str_or_empty(&self, key: &str) -> &str;
}

impl Texts for Map<String, Value> {
    fn str_or_empty(&self, key: &str) -> &str {
        self.get(key).and_then(Value::as_str).unwrap_or_default()
    }
}

/// Takes the request, gives the engine its answer and turns the form into a
/// receipt.
async fn accept(submit: Submit<'_>, receipt: Rc<AsyncReceipt>, answers: Map<String, Value>) -> Res {
    let (input, pending, locale) = (submit.input, submit.pending.clone(), submit.locale);
    cleanup_pending_approval(&input.runtime, &pending.request_id);
    if let Some(on_submitted) = &pending.on_submitted {
        on_submitted(input.event.receipt_id.as_deref());
    }
    let feedback = receipt.phase.get().map_or_else(|| question_feedback(None, locale), |phase| async_answer_feedback(phase, locale));
    // The request keeps its decision and with it this callback, which therefore
    // must not hold the request: neither would ever be freed.
    let on_answer_progress = pending.supports_answer_progress.then(|| {
        let (channel, answers, asked) = (input.channel.clone(), answers.clone(), pending.ask_user_question_input.clone());
        let handle = pending.managed_card.borrow().clone();
        let (closed, previous) = (Cell::new(false), RefCell::new(feedback.clone()));
        Rc::new(move |progress: AnswerProgress| {
            use AnswerPhase::*;
            if closed.get() {
                return;
            }
            closed.set(matches!(progress.phase, Finished | Interrupted | Unknown | WaitingInput));
            let feedback = question_feedback(Some(&progress), locale);
            if previous.replace(feedback.clone()) == feedback {
                return;
            }
            let card = render_core_ask_user_question_submitted_card(asked.as_ref(), &answers, locale, Some(&feedback), None, None);
            if let Some(handle) = &handle {
                settle_then_update_managed_card(&channel, handle, card.into(), None);
            }
        }) as Rc<dyn Fn(AnswerProgress)>
    });
    let decision = ApprovalDecision::Allow { session: false, updated_input: Some(submit.decision_input(&answers)), on_answer_progress };
    let submitted = receipt.card(&feedback);
    *pending.closed_card.borrow_mut() = Some(submitted.clone());

    // Fallback (this form could not be sent as a managed card, or the in-place
    // update is rejected): post a compact read-only summary (keeps the record of
    // what was picked) and recall the now-useless interactive form.
    let post_summary = {
        let (input, pending, receipt, card) = (input.clone(), pending.clone(), receipt.clone(), submitted.clone());
        let (questions, reply_in_thread) = (submit.questions, submit.reply_in_thread);
        async move {
            receipt.closed.set(true);
            receipt.ready.set(false);
            // Drain previously enqueued patches before retiring the old form.
            let handle = pending.managed_card.borrow().clone();
            if let Some(handle) = handle {
                handle.0.updates.idle().await;
            }
            let chosen = |question: &Question| match answers.str_or_empty(&question.question) {
                "" => format!("{}: {}", question.header, host_t!(locale, "（未选）")),
                answer => format!("{}: {answer}", question.header),
            };
            let summary = questions.iter().map(chosen).collect::<Vec<_>>().join("\n");
            // A fallback creates a different message without an update handle.
            // Keep a truthful submission receipt, not orphaned live metadata.
            let card = if pending.async_question.is_some() {
                let received = question_feedback(None, locale);
                render_core_ask_user_question_submitted_card(pending.ask_user_question_input.as_ref(), &answers, locale, Some(&received), None, None)
            } else {
                card
            };
            send_core_card_with_fallback(CardWithFallback {
                channel: &input.channel,
                chat_id: &input.event.chat_id,
                card: card.into(),
                fallback_text: &host_t!(locale, "已提交：\n{0}", summary),
                options: SendOptions { reply_to: None, reply_in_thread },
                locale,
            })
            .await?;
            // Best-effort: if recall fails the read-only summary above still
            // records the choice; the form lingers.
            let _ = input.channel.recall_message(&input.event.message_id).await;
            Ok(())
        }
    };

    // Preferred: flip the form read-only IN PLACE — no recall, no second message,
    // and without making this callback wait.
    let handle = pending.managed_card.borrow().clone();
    if let Some(handle) = handle {
        settle_then_update_managed_card(&input.channel, &handle, submitted.into(), Some(Box::new(move || Box::pin(post_summary))));
        receipt.ready.set(true);
        // Enqueue the receipt first. A synchronous engine response must not be
        // overwritten later by the initial "received" state.
        pending.decision.resolve(decision);
        return Ok(());
    }
    pending.decision.resolve(decision);
    post_summary.await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Submission {
    Accepted,
    Retry,
    Unknown,
    Expired,
}

/// Whether the turn, the conversation and the engine session that asked are
/// still the ones that would get the answer.
async fn still_valid(input: &CardActionInput, pending: &PendingApproval, state_dir: &str, conversation_key: &str) -> Res<bool> {
    let cancelled = || pending.cancelled.get() || pending.abort_signal.as_ref().is_some_and(|signal| signal.is_aborted());
    if cancelled() || !input.channel.can_steer_conversation(&pending.chat_id).await? {
        return Ok(false);
    }
    let native = pending.async_question.as_ref().and_then(|question| question.native_session_id.as_deref()).filter(|id| !id.is_empty());
    if let Some(native) = native {
        let current = SessionStore::new(&path::join(&[state_dir, "session.json"])).find_by_conversation_key(conversation_key).await?;
        if current.is_none_or(|current| current.codex_session_id != native) {
            return Ok(false);
        }
    }
    Ok(!cancelled())
}

/// Native async answers bypass their own live queue. A completed origin instead
/// admits one follow-up; an uncertain steer must never also enqueue a duplicate.
async fn submit_async_question(
    input: &CardActionInput,
    pending: &Rc<PendingApproval>,
    answers: &Map<String, Value>,
    locale: Locale,
    on_phase: Option<OnAnswerPhase>,
) -> Res<Submission> {
    let (Some(bridge), Some(state_dir), Some(question)) = (&input.bridge, &input.state_dir, &pending.async_question) else { return Ok(Submission::Expired) };
    if pending.abort_signal.as_ref().is_some_and(|signal| signal.is_aborted()) {
        return Ok(Submission::Expired);
    }
    let conversation_key = conversation_of(pending);
    if !still_valid(input, pending, state_dir, &conversation_key).await? {
        return Ok(Submission::Expired);
    }
    let report = {
        let on_phase = on_phase.clone();
        Rc::new(move |phase| {
            if let Some(on_phase) = &on_phase {
                on_phase(phase);
            }
        })
    };
    let payload = stringify(&obj! { "requestId" ?: question.native_request_id.as_deref(), "answers": answer_list(answers) });
    let text = format!("User answers to request_user_input_async:\n{payload}");
    if let Some(is_current_turn) = question.is_current_turn.as_ref().filter(|is_current| is_current()) {
        let Some(answer_active_turn) = &question.answer_active_turn else { return Ok(Submission::Retry) };
        // Anchor to the Hub-recorded submission action receipt (created when the
        // user tapped submit) so continuations stay ordered strictly after prior
        // steers and strictly before later steers even if card creation is
        // delayed.
        match answer_active_turn(text.clone(), receipt_anchor(input.event.receipt_id.as_deref())).await {
            Ok(true) => {
                report(AsyncAnswerPhase::Sent);
                return Ok(Submission::Accepted);
            }
            // A false return is a definite rejection. Retry only if the origin is
            // still running; if it just finished, normal queue admission is safe.
            Ok(false) if is_current_turn() => return Ok(Submission::Retry),
            Ok(false) => {}
            Err(error) if error.is(STEERING_REJECTED) => return Ok(Submission::Retry),
            Err(_) => return Ok(Submission::Unknown),
        }
    }
    if !still_valid(input, pending, state_dir, &conversation_key).await? {
        return Ok(Submission::Expired);
    }
    let task_id = format!("answer:{}", pending.request_id);
    *pending.async_task_id.borrow_mut() = Some(task_id.clone());
    let notify_skipped = {
        let (channel, chat_id, report) = (input.channel.clone(), pending.chat_id.clone(), report.clone());
        Rc::new(move || {
            let (channel, chat_id) = (channel.clone(), chat_id.clone());
            let text = host_t!(locale, "排队中的答案未送达，任务或会话已变化。如需继续，请重新发消息。");
            // The notice is on its way before the receipt changes.
            let sent = Promise::start(async move { channel.send(&chat_id, SendInput::Text(text), SendOptions::default()).await.map(drop) });
            report(AsyncAnswerPhase::Skipped);
            sent
        })
    };
    let queue_cards = input.runtime.queue_cards.clone();
    if let (Some(on_phase), Some(handle)) = (&on_phase, pending.managed_card.borrow().clone()) {
        let on_phase = on_phase.clone();
        let on_cancelled: Rc<dyn Fn()> = Rc::new(move || on_phase(AsyncAnswerPhase::Interrupted));
        queue_cards.set(task_id.clone(), QueueCard { message_id: input.event.message_id.clone(), handle: Some(handle), on_cancelled: Some(on_cancelled) });
    }
    report(AsyncAnswerPhase::Queued);
    let group = pending.group.unwrap_or(false);
    let mut scope = input.scope(&conversation_key, group);
    if let Some(scope) = &mut scope {
        scope.chat_id = pending.chat_id.clone();
    }
    let Some(scope) = scope else { return Ok(Submission::Expired) };
    let job = {
        let (input, pending, state_dir, conversation_key) = (input.clone(), pending.clone(), state_dir.clone(), conversation_key.clone());
        let (task_id, notify_skipped, queue_cards) = (task_id.clone(), notify_skipped.clone(), queue_cards.clone());
        let turn = CardTurn {
            scope: scope.clone(),
            channel: input.channel.clone(),
            bridge: bridge.clone(),
            runtime: input.runtime.clone(),
            reply_in_thread: pending.reply_in_thread,
            locale,
            instance_name: input.instance_name.clone(),
            create_run_card: input.create_run_card.clone(),
        };
        move || async move {
            queue_cards.delete(&task_id);
            if !still_valid(&input, &pending, &state_dir, &conversation_key).await? {
                return notify_skipped().await;
            }
            run_core_card_choice(turn, text, on_phase).await;
            Ok(())
        }
    };
    let on_skipped = {
        let (runtime, task_id, report) = (input.runtime.clone(), task_id.clone(), report.clone());
        move || async move {
            runtime.queue_cards.delete(&task_id);
            let cancelled = runtime.cancelled_queue_task_ids.borrow_mut().remove(&task_id);
            if !cancelled {
                return notify_skipped().await;
            }
            report(AsyncAnswerPhase::Interrupted);
            let metadata = object(obj! { "phase": "queue", "taskId": task_id.as_str() });
            scope
                .turn_completed(ActionEvent {
                    action: "choice",
                    outcome: Some("skipped"),
                    detail: Some("queued answer cancelled by user".to_owned()),
                    metadata,
                })
                .await;
            Ok(())
        }
    };
    let options = EnqueueOptions { task_id: Some(task_id.clone()), on_skipped: Some(Box::new(move || Box::pin(on_skipped()))), ..EnqueueOptions::default() };
    let queued = input.runtime.chat_queue.enqueue(&conversation_key, job, options);
    let (channel, runtime, chat_id) = (input.channel.clone(), input.runtime.clone(), pending.chat_id.clone());
    spawn(async move {
        let ended = queued.await;
        runtime.queue_cards.delete(&task_id);
        runtime.cancelled_queue_task_ids.borrow_mut().remove(&task_id);
        if ended.is_err() {
            report(AsyncAnswerPhase::Failed);
            let text = host_t!(locale, "答案的后续处理失败，请查看对话后再决定是否重发。");
            let _ = channel.send(&chat_id, SendInput::Text(text), SendOptions::default()).await;
        }
    });
    Ok(Submission::Accepted)
}

/// Continues the run card below the action that carried the answer.
pub(super) fn receipt_anchor(receipt_id: Option<&str>) -> Option<ContinuationAnchor> {
    let after_action_id = receipt_id.filter(|id| !id.is_empty())?.to_owned();
    Some(ContinuationAnchor { after_action_id: Some(after_action_id), ..ContinuationAnchor::default() })
}

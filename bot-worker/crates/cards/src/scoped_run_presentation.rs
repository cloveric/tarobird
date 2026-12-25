//! `src/core/scoped-run-presentation.ts`: read-only cards for the work of
//! sub-agents and background reviews.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use indexmap::IndexMap;
use tb_core_api::{Card, Channel, CoreChannel, RunBundle, SendInput, SendOptions};
use tb_engine_api::{EngineStreamEvent, Locale, Origin, RunScope, ScopeKind, Scoped, ScopedEvent, TaskNotification, ToolResult};
use tb_js::promise::{Chain, LocalFuture};
use tb_js::string::{head16, join_present, tail16, trim};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Promise, Res, hash, re, time};
use tb_locale::background_task_header::render_background_task_header;
use tb_locale::host_t;
use tb_protocol::run::RunPhase;

use crate::background_task_notice::{background_task_body, background_task_context};
use crate::card_renderer::{BackgroundNotice, RunStatus, render_core_notification_card};
use crate::elements::{node, with};
use crate::run_record::{RunRecord, create_run_record, record_run_event, summarize_run};

// Retained callbacks can outlive their foreground turns by hours. Bound both
// their number and captured evidence; the durable journal owns published rows.
const MAX_SCOPES: usize = 32;
const MAX_SCOPE_BYTES: usize = 512 * 1024;
const RETAIN_MS: i64 = 30 * 60_000;
const BODY_UNITS: usize = 12_000;

/// Where the cards of a callback go.
#[derive(Clone)]
pub struct ScopedRunContext {
    pub channel: Channel,
    pub chat_id: String,
    pub conversation_key: String,
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
    pub locale: Locale,
}

/// The run card of the turn that started the work.
pub trait Foreground {
    fn apply(&self, event: EngineStreamEvent) -> LocalFuture<'static, Res>;
    fn is_finished(&self) -> bool {
        false
    }
}

#[derive(Default)]
pub struct ScopedRunOptions {
    pub foreground: Option<Rc<dyn Foreground>>,
    /// `foregroundActive: false`
    pub foreground_inactive: bool,
}

struct Live {
    record: RunRecord,
    status: RunStatus,
    body: String,
    detached: bool,
    background: bool,
    closed: bool,
    message_id: Option<String>,
    timer: Option<Timer>,
    touched_at: i64,
}

struct ScopeState {
    owner: Rc<()>,
    group_id: String,
    context: ScopedRunContext,
    scope: RunScope,
    origin: Origin,
    conversation_work: bool,
    live: RefCell<Live>,
    tail: Chain,
}

struct Forgotten {
    owner: Rc<()>,
    foreground_only: bool,
}

/// By `conversation key \0 scope id`.
#[derive(Default)]
struct Registry {
    states: IndexMap<String, Rc<ScopeState>>,
    forgotten: IndexMap<String, Forgotten>,
}

/// The original keeps this in a `WeakMap` by channel.
fn registry(channel: &Channel) -> Rc<RefCell<Registry>> {
    type Known = (Weak<dyn CoreChannel>, Rc<RefCell<Registry>>);
    thread_local!(static REGISTRIES: RefCell<Vec<Known>> = RefCell::default());
    REGISTRIES.with_borrow_mut(|known| {
        known.retain(|(channel, _)| channel.strong_count() > 0);
        let same = |weak: &Weak<dyn CoreChannel>| std::ptr::addr_eq(weak.as_ptr(), Rc::as_ptr(channel));
        if let Some((_, found)) = known.iter().find(|(weak, _)| same(weak)) {
            return found.clone();
        }
        let created = Rc::default();
        known.push((Rc::downgrade(channel), Rc::clone(&created)));
        created
    })
}

fn key(conversation_key: &str, scope_id: &str) -> String {
    format!("{conversation_key}\0{scope_id}")
}

impl Registry {
    fn remember_skipped(&mut self, id: &str, owner: &Rc<()>, foreground_only: bool) {
        self.forgotten.insert(id.to_owned(), Forgotten { owner: owner.clone(), foreground_only });
        while self.forgotten.len() > MAX_SCOPES * 8 {
            self.forgotten.shift_remove_index(0);
        }
    }

    fn forget(&mut self, id: &str) {
        if let Some(state) = self.states.shift_remove(id) {
            state.live.borrow_mut().timer = None;
            self.remember_skipped(id, &state.owner, false);
        }
    }

    fn prune(&mut self) {
        let now = time::now_ms();
        // An engine-sealed review still awaiting its final report is live
        // ownership.
        let reclaimable = |state: &ScopeState| {
            let live = state.live.borrow();
            (live.closed && !matches!(live.status, RunStatus::Running | RunStatus::Delivering)).then_some(live.touched_at)
        };
        let old = self.states.iter().filter(|(_, state)| reclaimable(state).is_some_and(|touched| now - touched > RETAIN_MS));
        for id in old.map(|(id, _)| id.clone()).collect::<Vec<_>>() {
            self.forget(&id);
        }
        while self.states.len() >= MAX_SCOPES {
            let Some(id) = self.states.iter().find(|(_, state)| reclaimable(state).is_some()).map(|(id, _)| id.clone()) else { break };
            self.forget(&id);
        }
    }
}

impl ScopeState {
    fn status_text(&self, status: RunStatus) -> String {
        let key = match status {
            RunStatus::Done => "后续处理已结束。",
            RunStatus::Interrupted => "后续处理已中断。",
            RunStatus::Error => "后续处理未完成。",
            RunStatus::Partial => "引擎未确认最终状态。",
            _ if self.conversation_work => "正在继续处理。",
            _ => "正在继续处理，可在过程详情查看公开步骤。",
        };
        host_t!(self.context.locale, key)
    }

    /// `finished` is the text, status and `contentKind` of the final report.
    fn card(&self, finished: Option<(&str, &str, Option<&str>)>) -> Option<Card> {
        let (locale, mut live) = (self.context.locale, self.live.borrow_mut());
        let live = &mut *live;
        let body = match finished {
            Some((body, ..)) => body.to_owned(),
            None if live.body.is_empty() => self.status_text(live.status),
            None => live.body.clone(),
        };
        let status = finished.map_or(if live.closed { live.status.as_str() } else { "running" }, |(_, status, _)| status);
        let header = if live.background { render_background_task_header(locale, Some(status)) } else { host_t!(locale, "子代理过程") };
        let background = live.background.then(|| BackgroundNotice {
            origin: self.origin,
            context: background_task_context(Some(self.origin), locale).unwrap_or_default(),
            status: Some(status.to_owned()),
            command_output: finished.is_some_and(|(.., kind)| kind == Some("command_output")),
            conversation_work: self.conversation_work,
        });
        let mut rendered = render_core_notification_card(&header, &body, locale, background.as_ref())?;
        if let Some(label) = self.scope.label.as_deref().map(trim).filter(|label| !label.is_empty()) {
            rendered = with(rendered, "appScopedTask", node! { "version": 1, "label": head16(label, 500), "kind": self.scope.kind.as_str() });
        }
        // Only bound background subagents share a parent-turn group. Review
        // scopes carry the final report and remain standalone, as do
        // unattributed scopes.
        if live.background && self.origin == Origin::Bound && self.scope.kind == ScopeKind::Subagent {
            let group = node! { "version": 1, "groupId": self.group_id.as_str(), "scopeId": self.scope.id.as_str() };
            rendered = with(rendered, "appScopedGroup", group);
        }
        let run = RunBundle {
            summary: summarize_run(&mut live.record, live.status),
            entries: live.record.entries().to_vec(),
            background: true,
            goal_turn_ended: false,
            run_outcome: None,
        };
        Some(Card { body: rendered, run: Some(run) })
    }

    async fn publish(&self, final_card: Option<Card>) -> bool {
        // Older Hubs treat static fallback cards as completed messages. Never
        // publish live standalone progress there or trigger an early completion
        // notification.
        if !self.context.channel.supports_scoped_run_presentation() {
            return false;
        }
        let Some(card) = final_card.or_else(|| self.card(None)) else { return false };
        let (channel, message_id) = (&self.context.channel, self.live.borrow().message_id.clone());
        if let Some(message_id) = message_id {
            return channel.update_card(&message_id, card, false).await.is_ok();
        }
        let reply_to = self.context.reply_to.clone().filter(|reply| self.origin == Origin::Bound && !reply.is_empty());
        let options = SendOptions { reply_in_thread: reply_to.is_some() && self.context.reply_in_thread, reply_to };
        let sent = channel.send(&self.context.chat_id, SendInput::Card(card), options).await;
        sent.map(|message_id| self.live.borrow_mut().message_id = Some(message_id)).is_ok()
    }
}

/// Runs `work` after everything queued for this scope, and never within the
/// caller's own step: events that arrive together are in the first card.
fn serial(state: &Rc<ScopeState>, work: impl Future<Output = bool> + 'static) -> Promise<bool> {
    state.tail.push(async move {
        tb_js::next_turn().await;
        Ok(work.await)
    })
}

fn publish(state: &Rc<ScopeState>) -> Promise<bool> {
    let shared = state.clone();
    serial(state, async move { shared.publish(None).await })
}

fn schedule(state: &Rc<ScopeState>) {
    let mut live = state.live.borrow_mut();
    if live.timer.is_some() || live.closed {
        return;
    }
    let shared = state.clone();
    live.timer = Some(set_timeout(100, move || {
        // The timer has fired; dropping its handle must not stop this callback.
        if let Some(timer) = shared.live.borrow_mut().timer.take() {
            timer.forget();
        }
        drop(publish(&shared));
    }));
}

fn capture(record: &mut RunRecord, event: &EngineStreamEvent, scoped: &Scoped) {
    if record.bytes() < MAX_SCOPE_BYTES {
        record_run_event(record, event);
        return;
    }
    record.truncated = true;
    // Preserve real terminal receipts without retaining more output at the cap.
    let short = match &scoped.event {
        ScopedEvent::ScopeStatus { status, .. } => ScopedEvent::ScopeStatus { status: status.clone(), text: None },
        ScopedEvent::ToolResult(result) => {
            let id = result.tool_use_id.as_ref().filter(|id| !id.is_empty());
            let known = |id: &String| {
                record.entries().iter().any(|entry| entry.scope.as_ref().is_some_and(|scope| scope.id == scoped.scope.id) && entry.call_id.as_ref() == Some(id))
            };
            if !id.is_some_and(known) {
                return;
            }
            ScopedEvent::ToolResult(ToolResult {
                tool_use_id: result.tool_use_id.clone(),
                is_error: result.is_error,
                exit_code: result.exit_code,
                duration_ms: result.duration_ms,
                ..ToolResult::default()
            })
        }
        _ => return,
    };
    record_run_event(record, &EngineStreamEvent::Scoped(Box::new(Scoped { event: short, ..scoped.clone() })));
}

/// A callback owns its scope records for its whole lifetime. Foreground child
/// events enter only that run's journal; detached/review events get a read-only
/// card and never acquire the conversation's active-run or stop controls.
pub struct ScopedRunPresentation {
    owner: Rc<()>,
    /// One group per callback; a request message can start several callbacks.
    group_id: String,
    context: ScopedRunContext,
    foreground_ended: Cell<bool>,
}

pub fn create_scoped_run_presentation(context: ScopedRunContext) -> ScopedRunPresentation {
    ScopedRunPresentation { owner: Rc::new(()), group_id: hash::uuid(), context, foreground_ended: Cell::new(false) }
}

impl ScopedRunPresentation {
    pub fn mark_foreground_ended(&self) {
        self.foreground_ended.set(true);
    }

    /// Whether the event was one of a scope; every other event belongs to the
    /// caller. Fails only when the foreground card does.
    pub async fn apply(&self, event: &EngineStreamEvent, options: ScopedRunOptions) -> Res<bool> {
        let EngineStreamEvent::Scoped(scoped) = event else { return Ok(false) };
        let registry = registry(&self.context.channel);
        let scope = scoped.root_scope.as_ref().unwrap_or(&scoped.scope);
        let id = key(&self.context.conversation_key, &scope.id);
        let foreground = options.foreground.as_ref();
        let active = foreground.filter(|foreground| !self.foreground_ended.get() && !options.foreground_inactive && !foreground.is_finished());
        let attach = active.filter(|_| scope.kind != ScopeKind::Background && !scoped.detached);
        let is_root = scoped.scope.id == scope.id;
        let root_status = match &scoped.event {
            ScopedEvent::ScopeStatus { status, .. } if is_root && status != "running" => Some(status.as_str()),
            _ => None,
        };

        let known = {
            let registry = registry.borrow();
            registry.forgotten.get(&id).map(|known| known.foreground_only && Rc::ptr_eq(&known.owner, &self.owner))
        };
        if let Some(mine) = known {
            if let Some(foreground) = attach.filter(|_| mine) {
                if root_status.is_some() {
                    registry.borrow_mut().remember_skipped(&id, &self.owner, false);
                }
                foreground.apply(event.clone()).await?;
            }
            return Ok(true);
        }
        let found = registry.borrow().states.get(&id).cloned();
        let state = match found {
            Some(state) if !Rc::ptr_eq(&state.owner, &self.owner) || state.origin != scoped.origin => return Ok(true),
            Some(state) => state,
            None => {
                let created = {
                    let mut registry = registry.borrow_mut();
                    registry.prune();
                    // Capacity limits may suppress a new standalone detail
                    // card, never an existing live root or the original
                    // foreground controller's journal.
                    if registry.states.len() >= MAX_SCOPES {
                        registry.remember_skipped(&id, &self.owner, attach.is_some() && root_status.is_none());
                        None
                    } else {
                        // Claim before any asynchronous publication: one stdout
                        // batch can invoke this callback repeatedly without
                        // awaiting the first invocation.
                        let state = Rc::new(self.new_state(scoped, scope));
                        registry.states.insert(id.clone(), state.clone());
                        Some(state)
                    }
                };
                match created {
                    Some(state) => state,
                    None => {
                        if let Some(foreground) = attach {
                            foreground.apply(event.clone()).await?;
                        }
                        return Ok(true);
                    }
                }
            }
        };
        {
            let mut live = state.live.borrow_mut();
            if live.closed {
                return Ok(true);
            }
            live.touched_at = time::now_ms();
            capture(&mut live.record, event, scoped);
        }
        if let Some(foreground) = attach.filter(|_| !state.live.borrow().detached) {
            let pending = Promise::start(foreground.apply(event.clone()));
            if root_status.is_some() {
                state.live.borrow_mut().closed = true;
                registry.borrow_mut().forget(&id);
            }
            pending.await?;
            return Ok(true);
        }
        let publish_now = {
            let mut live = state.live.borrow_mut();
            let first_detached = !std::mem::replace(&mut live.detached, true);
            live.background |=
                scoped.detached || scope.kind == ScopeKind::Background || self.foreground_ended.get() || foreground.is_some() && active.is_none();
            if is_root {
                state.apply_root(&mut live, &scoped.event);
            }
            first_detached || live.closed || is_root && matches!(scoped.event, ScopedEvent::Result(_))
        };
        if publish_now {
            state.live.borrow_mut().timer = None;
            let _ = publish(&state).await;
        } else {
            schedule(&state);
        }
        Ok(true)
    }

    fn new_state(&self, scoped: &Scoped, scope: &RunScope) -> ScopeState {
        let mut record = create_run_record(None, None);
        record.root_scope_id = Some(scope.id.clone());
        ScopeState {
            owner: self.owner.clone(),
            group_id: self.group_id.clone(),
            context: self.context.clone(),
            scope: scope.clone(),
            origin: scoped.origin,
            conversation_work: scoped.conversation_work,
            live: RefCell::new(Live {
                record,
                status: RunStatus::Running,
                body: String::new(),
                detached: false,
                background: scope.kind == ScopeKind::Background || scoped.detached,
                closed: false,
                message_id: None,
                timer: None,
                touched_at: time::now_ms(),
            }),
            tail: Chain::new(),
        }
    }
}

impl ScopeState {
    fn apply_root(&self, live: &mut Live, event: &ScopedEvent) {
        match event {
            ScopedEvent::AssistantText(text) => {
                live.record.phase = RunPhase::Answering;
                if !text.delta && !live.body.is_empty() && !text.text.is_empty() {
                    live.body.push_str("\n\n");
                }
                live.body.push_str(&text.text);
                let kept = tail16(&live.body, BODY_UNITS).len();
                live.body.drain(..live.body.len() - kept);
            }
            ScopedEvent::Thinking(_) => live.record.phase = RunPhase::Thinking,
            ScopedEvent::PermissionRequest(tool) => {
                let question = re!("AskUserQuestion|request_user_input").test(&tool.tool_name);
                live.record.phase = if question { RunPhase::WaitingAnswer } else { RunPhase::WaitingApproval };
            }
            ScopedEvent::ToolUse(_) | ScopedEvent::ToolResult(_) | ScopedEvent::ToolProgress(_) => live.record.phase = RunPhase::Working,
            ScopedEvent::Result(result) => {
                // Result carries text, not success/failure. The following
                // scope_status owns execution termination (including a failed
                // result's error).
                live.status = RunStatus::Delivering;
                if !result.text.is_empty() {
                    live.body = tail16(&result.text, BODY_UNITS).to_owned();
                }
            }
            ScopedEvent::ScopeStatus { status, .. } if status != "running" => {
                live.closed = true;
                live.status = match status.as_str() {
                    "done" if self.scope.kind == ScopeKind::Background && !self.conversation_work => RunStatus::Delivering,
                    "done" => RunStatus::Done,
                    "stopped" => RunStatus::Interrupted,
                    "unknown" => RunStatus::Partial,
                    _ => RunStatus::Error,
                };
                let note = host_t!(self.context.locale, "子代理执行已结束。");
                if self.scope.kind == ScopeKind::Subagent && status == "done" && !live.body.contains(&note) {
                    live.body = join_present([std::mem::take(&mut live.body), note], "\n\n");
                }
            }
            ScopedEvent::ScopeStatus { .. } => {}
        }
    }

    async fn finish(&self, event: &TaskNotification, delivery_confirmed: bool) -> bool {
        let locale = self.context.locale;
        let status = event.status.as_deref().map(|status| trim(status).to_lowercase()).unwrap_or_default();
        let completed = matches!(status.as_str(), "done" | "completed" | "success" | "succeeded");
        let interrupted = event.reason.as_deref() == Some("engine_exit")
            || event.note.as_deref() == Some("review_interrupted")
            || matches!(status.as_str(), "stopped" | "interrupted" | "cancelled" | "canceled" | "aborted" | "killed");
        let status = match status.as_str() {
            _ if !delivery_confirmed => RunStatus::Partial,
            _ if interrupted => RunStatus::Interrupted,
            "failed" | "error" => RunStatus::Error,
            _ if completed => RunStatus::Done,
            _ => RunStatus::Partial,
        };
        self.live.borrow_mut().status = status;
        let (settles, suppressed) = (event.settles_current_turn == Some(true), event.suppress_user_delivery == Some(true));
        let body = if settles {
            host_t!(locale, "结果已并入本轮回复。")
        } else if !suppressed {
            background_task_body(event, locale)
        } else if !delivery_confirmed {
            host_t!(locale, "回报未能完整交付，公开过程已保留。")
        } else if completed && status == RunStatus::Done {
            let silent = event.reason.as_deref() == Some("no_result");
            host_t!(locale, if silent { "未生成单独回复，公开过程已保留。" } else { "结果已由主任务收集，公开过程已保留。" })
        } else {
            self.status_text(status)
        };
        if (settles || suppressed) && self.live.borrow().message_id.is_none() {
            return false;
        }
        let final_status = match status {
            RunStatus::Done => "completed",
            RunStatus::Error => "failed",
            RunStatus::Interrupted => "interrupted",
            _ => "unknown",
        };
        let content_kind = event.content_kind.as_deref().filter(|_| !settles && !suppressed);
        let Some(mut card) = self.card(Some((&body, final_status, content_kind))) else {
            let text = self.status_text(status);
            self.live.borrow_mut().body = text;
            self.publish(None).await;
            return false;
        };
        if let Some(body) = card.body.as_object_mut() {
            // A card carrying the user-facing report never collapses into a
            // group row.
            if !settles && !suppressed {
                body.shift_remove("appScopedGroup");
            }
            if let Some(task) = body.get_mut("appBackgroundTask").filter(|_| !delivery_confirmed) {
                *task = with(task.take(), "delivery", "unconfirmed");
            }
        }
        self.publish(Some(card)).await
    }
}

/// Final text/files retain their established delivery path. Reuse a process
/// card only when its callback, conversation and provenance agree exactly.
/// Returns whether that card shows the result.
pub async fn finish_scoped_run_presentation(
    channel: &Channel,
    conversation_key: &str,
    reply_to: Option<&str>,
    event: &TaskNotification,
    delivery_confirmed: bool,
) -> bool {
    let Some(scope_id) = event.scope_id.as_deref().filter(|id| !id.is_empty()) else { return false };
    let state = registry(channel).borrow().states.get(&key(conversation_key, scope_id)).cloned();
    let Some(state) = state.filter(|state| {
        state.live.borrow().detached && Some(state.origin) == event.origin && (state.origin != Origin::Bound || state.context.reply_to.as_deref() == reply_to)
    }) else {
        return false;
    };
    // Seal capture now, even while the first publication is awaiting its
    // receipt. Otherwise a late delta can arm a timer behind the queued final
    // and replace the final body with an obsolete progress snapshot.
    let delivery_confirmed = delivery_confirmed && event.note.as_deref() != Some("artifact_delivery_unconfirmed");
    {
        let mut live = state.live.borrow_mut();
        live.closed = true;
        live.touched_at = time::now_ms();
        live.timer = None;
    }
    let (shared, event) = (state.clone(), event.clone());
    serial(&state, async move { shared.finish(&event, delivery_confirmed).await }).await.unwrap_or(false)
}

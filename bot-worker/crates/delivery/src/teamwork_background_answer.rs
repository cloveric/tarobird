//! `src/core/teamwork-background-answer.ts`: a Team work step whose real result
//! comes from a background task of Claude.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tb_core_api::{TurnInput, TurnResponse};
use tb_engine_api::errors::{INCOMPLETE_RESPONSE, Incomplete, with_failed_turn_usage};
use tb_engine_api::{EngineStreamEvent, EventSink, Origin, TaskNotification};
use tb_engine_kit::app_artifact_args::{background_artifact_paths, parse_background_artifact_call};
use tb_engine_kit::engine_timeouts::ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS;
use tb_js::json::ValueExt;
use tb_js::promise::spawn_quiet;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value};
use tb_locale::host_t;

use crate::app_delivery::strip_already_delivered_app_artifacts;

pub const TEAMWORK_BACKGROUND_ANSWER_ERROR: &str = "TeamworkBackgroundAnswerError";

pub fn teamwork_background_answer_error() -> JsError {
    JsError::class(&[TEAMWORK_BACKGROUND_ANSWER_ERROR, INCOMPLETE_RESPONSE], "Teamwork background answer unconfirmed").with_data(Incomplete::INTERRUPTED)
}

#[derive(Default)]
struct Call {
    detached: bool,
    task_id: Option<String>,
}

struct Observer {
    deliver: Option<EventSink>,
    signal: Option<AbortSignal>,
    /// Calls of answer tools by tool use id.
    calls: RefCell<HashMap<String, Call>>,
    /// Task id to tool use id.
    tasks: RefCell<HashMap<String, String>>,
    /// Reviewed answers by task id, in the order they arrived.
    reports: RefCell<Vec<(String, TaskNotification)>>,
    consumed: RefCell<HashSet<String>>,
    /// Terminal receipts settled while this turn was still running. The turn saw
    /// them; its own result decides (`foreground_task_ids`) whether it answered them.
    settled_in_turn: RefCell<HashSet<String>>,
    turn_open: Cell<bool>,
    observing: Cell<bool>,
    failure: Cell<bool>,
    wake: RefCell<Option<Rc<dyn Fn()>>>,
}

fn present(id: &Option<String>) -> Option<&String> {
    id.as_ref().filter(|id| !id.is_empty())
}

impl Observer {
    fn pending(&self) -> bool {
        self.calls.borrow().values().any(|call| call.detached || call.task_id.is_some())
    }

    fn aborted(&self) -> bool {
        self.signal.as_ref().is_some_and(AbortSignal::is_aborted)
    }

    fn throw_if_aborted(&self) -> Res {
        tb_js::abort::check(self.signal.as_ref())
    }

    fn wake(&self) {
        let wake = self.wake.borrow().clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    fn forward(&self, event: EngineStreamEvent) -> Promise<()> {
        self.deliver.as_ref().map_or_else(|| Promise::resolved(()), |deliver| deliver(event))
    }

    fn has_report(&self, task_id: &str) -> bool {
        self.reports.borrow().iter().any(|(id, _)| id == task_id)
    }

    /// Forgets a task and returns whether it was one of this turn.
    fn settle(&self, task_id: &str) -> bool {
        let call = self.tasks.borrow_mut().remove(task_id);
        call.is_some_and(|call| {
            self.calls.borrow_mut().remove(&call);
            true
        })
    }

    fn observe(&self, event: EngineStreamEvent) -> Promise<()> {
        if let EngineStreamEvent::TaskNotification(note) = &event
            && note.origin == Some(Origin::Bound)
            && present(&note.task_id).is_some_and(|id| self.consumed.borrow().contains(id))
        {
            let note = TaskNotification { suppress_user_delivery: Some(true), ..(**note).clone() };
            return self.forward(EngineStreamEvent::TaskNotification(Box::new(note)));
        }
        if !self.observing.get() {
            return self.forward(event);
        }
        match &event {
            EngineStreamEvent::Result(result) => {
                self.turn_open.set(false);
                if !self.aborted() {
                    for task_id in result.foreground_task_ids.iter().flatten() {
                        if self.settle(task_id) {
                            self.consumed.borrow_mut().insert(task_id.clone());
                        }
                    }
                    self.wake();
                }
            }
            EngineStreamEvent::ToolUse(tool) if matches!(tool.tool_name.as_str(), "Bash" | "Agent" | "Task") => {
                if let Some(id) = present(&tool.tool_use_id) {
                    let detached = tool.tool_input.as_ref().and_then(|input| input.bool_prop("run_in_background")) == Some(true);
                    self.calls.borrow_mut().entry(id.clone()).or_insert(Call { detached, task_id: None });
                }
            }
            EngineStreamEvent::ToolResult(tool) if tool.is_error == Some(true) => {
                if let Some(id) = present(&tool.tool_use_id) {
                    let started = self.calls.borrow().get(id).is_some_and(|call| call.task_id.is_some());
                    if !started {
                        self.calls.borrow_mut().remove(id);
                        self.wake();
                    }
                }
            }
            EngineStreamEvent::BackgroundTaskStarted { origin: Some(Origin::Bound), task_id, tool_use_id, .. } => {
                if let Some(call_id) = present(tool_use_id) {
                    let known = self.tasks.borrow().contains_key(task_id) || self.has_report(task_id);
                    let bound = match self.calls.borrow_mut().get_mut(call_id) {
                        Some(call) if call.task_id.is_none() && !known => {
                            call.task_id = Some(task_id.clone());
                            true
                        }
                        _ => false,
                    };
                    if bound {
                        self.tasks.borrow_mut().insert(task_id.clone(), call_id.clone());
                        self.wake();
                    }
                }
            }
            EngineStreamEvent::TaskNotification(note) if note.origin == Some(Origin::Bound) && note.status.as_deref() != Some("update") => {
                if let Some(task_id) = present(&note.task_id) {
                    let collected = note.collected_by_turn == Some(true);
                    let reviewed = note.reviewed_answer == Some(true) && note.suppress_user_delivery != Some(true);
                    let known = self.tasks.borrow().contains_key(task_id);
                    if known && self.turn_open.get() && !collected && !reviewed {
                        self.settled_in_turn.borrow_mut().insert(task_id.clone());
                    } else if known {
                        self.settle(task_id);
                        if reviewed {
                            self.reports.borrow_mut().push((task_id.clone(), (**note).clone()));
                            self.wake();
                            return Promise::resolved(());
                        }
                        self.failure.set(self.failure.get() || !collected);
                        self.wake();
                    } else if self.has_report(task_id) {
                        return Promise::resolved(());
                    }
                }
            }
            _ => {}
        }
        self.forward(event)
    }

    /// Resolves when no owned task is left, one failed, or the turn is stopped.
    async fn settled(self: &Rc<Self>) {
        let done = Deferred::<()>::new();
        let launch_timer: Rc<RefCell<Option<Timer>>> = Rc::default();
        let finish: Rc<dyn Fn()> = {
            let (observer, launch_timer, done) = (Rc::downgrade(self), launch_timer.clone(), done.clone());
            Rc::new(move || {
                launch_timer.replace(None);
                if let Some(observer) = observer.upgrade() {
                    observer.wake.replace(None);
                }
                done.resolve(());
            })
        };
        let _aborted = self.signal.as_ref().map(|signal| {
            let finish = finish.clone();
            signal.on_abort(move |_| finish())
        });
        let wake: Rc<dyn Fn()> = {
            let (observer, finish) = (Rc::downgrade(self), finish.clone());
            Rc::new(move || {
                let Some(observer) = observer.upgrade() else { return };
                if observer.failure.get() || !observer.pending() {
                    finish();
                } else if !observer.tasks.borrow().is_empty() {
                    // An identified native job and its review follow Claude's own terminal
                    // events. Silence is normal for a render and never expires that job.
                    launch_timer.replace(None);
                } else if launch_timer.borrow().is_none() {
                    // No native start receipt exists for the remaining launch intent.
                    // Bound only this unconfirmed state so an orphan cannot hang the node.
                    let finish = finish.clone();
                    launch_timer.replace(Some(set_timeout(ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS, move || finish())));
                }
            })
        };
        self.wake.replace(Some(wake.clone()));
        if self.aborted() {
            finish();
        } else {
            wake();
        }
        let _ = done.promise().await;
    }
}

fn artifact_paths(calls: &[Value]) -> Vec<String> {
    let calls: Vec<_> = calls
        .iter()
        .filter_map(|call| parse_background_artifact_call(call.str_prop("name")?, call.prop("arguments")?, call.str_prop("callId").unwrap_or_default()))
        .collect();
    background_artifact_paths(&calls)
}

/// Use only Claude's owned task receipts for this turn's actual tool calls.
/// A foreground draft or a command exit alone is not a reviewed deliverable.
///
/// The response keeps `app_deliveries`; its publisher has been used up.
pub async fn await_teamwork_background_answer<Fut>(
    input: TurnInput,
    run: impl FnOnce(TurnInput) -> Fut,
    begin_reviewed_answer: impl FnOnce(),
) -> Res<TurnResponse>
where
    Fut: Future<Output = Res<TurnResponse>>,
{
    let observer = Rc::new(Observer {
        deliver: input.on_engine_event.clone(),
        signal: input.abort_signal.clone(),
        calls: RefCell::default(),
        tasks: RefCell::default(),
        reports: RefCell::default(),
        consumed: RefCell::default(),
        settled_in_turn: RefCell::default(),
        turn_open: Cell::new(true),
        observing: Cell::new(true),
        failure: Cell::new(false),
        wake: RefCell::default(),
    });
    let artifacts = AbortController::new();
    let (mut usage, mut session_id, mut waiting) = (None, None, false);
    let locale = input.locale;

    let answer = async {
        let artifact_signal = AbortSignal::any(observer.signal.iter().cloned().chain([artifacts.signal()]));
        let events = observer.clone();
        let input = TurnInput {
            on_engine_event: Some(Rc::new(move |event| events.observe(event))),
            teamwork_background_artifact_signal: (!input.suppress_app_delivery).then_some(artifact_signal),
            ..input
        };
        let mut foreground = run(input).await?;
        usage = foreground.response.usage.clone();
        session_id = foreground.response.session_id.clone();
        observer.turn_open.set(false);
        observer.throw_if_aborted()?;
        // A task settled inside the turn but not answered by its result has no later review.
        if observer.settled_in_turn.borrow().iter().any(|task_id| observer.tasks.borrow().contains_key(task_id)) {
            observer.failure.set(true);
        }
        if !observer.failure.get() && observer.pending() {
            waiting = true;
            let (events, event) = (observer.clone(), review_wait("started", session_id.clone()));
            spawn_quiet(async move { events.forward(event).await });
            observer.settled().await;
        }
        observer.throw_if_aborted()?;
        if observer.failure.get() || observer.pending() {
            return Err(teamwork_background_answer_error());
        }
        let publish = foreground.publish_teamwork_background_artifacts.take();
        let queued_paths: Vec<String> = {
            let reports = observer.reports.borrow();
            if reports.is_empty() {
                return Ok(foreground);
            }
            reports.iter().flat_map(|(_, report)| artifact_paths(report.background_artifacts.as_deref().unwrap_or_default())).collect()
        };
        // A successful individual review is held until every owned review is ready.
        // Publish each native group before allowing the final answer to trigger handoff.
        // The list is read anew each time: a review can still arrive during a publication.
        for index in 0.. {
            let report = observer.reports.borrow().get(index).map(|(_, report)| report.clone());
            let Some(report) = report else { break };
            if report.background_artifacts.as_ref().is_none_or(Vec::is_empty) {
                continue;
            }
            observer.throw_if_aborted()?;
            let published = match &publish {
                Some(publish) => publish(report).await.ok(),
                None => None,
            };
            let confirmed = published.as_ref().is_some_and(|published| published.note.as_deref() != Some("artifact_delivery_unconfirmed"));
            if let Some(published) = published {
                observer.reports.borrow_mut()[index].1 = published;
            }
            if !confirmed {
                observer.failure.set(true);
                observer.throw_if_aborted()?;
                return Err(teamwork_background_answer_error());
            }
        }
        let parts: Vec<String> = observer
            .reports
            .borrow()
            .iter()
            .flat_map(|(_, report)| report.teamwork_artifact_directives.iter().flatten().chain([&report.text]))
            .filter(|part| !part.is_empty())
            .cloned()
            .collect();
        let text = strip_already_delivered_app_artifacts(&parts.join("\n\n"), &[], &queued_paths).await;
        observer.throw_if_aborted()?;
        begin_reviewed_answer();
        observer.consumed.borrow_mut().extend(observer.reports.borrow().iter().map(|(task_id, _)| task_id.clone()));
        foreground.response.text = if text.is_empty() && !queued_paths.is_empty() { host_t!(locale, "附件已发送。") } else { text };
        Ok(foreground)
    }
    .await
    .map_err(|error| with_failed_turn_usage(error, usage.as_ref()));

    artifacts.abort();
    observer.observing.set(false);
    let cancelled = observer.failure.get() || observer.pending() || observer.aborted();
    let mut deliveries = Vec::new();
    for (task_id, mut report) in observer.reports.take() {
        report.settles_current_turn = Some(observer.consumed.borrow().contains(&task_id));
        if report.background_artifacts.take().is_some_and(|artifacts| !artifacts.is_empty()) {
            report.note = Some("artifact_delivery_unconfirmed".to_owned());
        }
        deliveries.push(observer.forward(EngineStreamEvent::TaskNotification(Box::new(report))));
    }
    if waiting {
        deliveries.push(observer.forward(review_wait(if cancelled { "cancelled" } else { "finished" }, session_id)));
    }
    // On stop or failure, buffered reviews remain visible in the original chat.
    // On success, the normal answer path delivers their content once.
    for delivery in deliveries {
        let _ = delivery.await;
    }
    observer.calls.take();
    observer.tasks.take();
    answer
}

fn review_wait(status: &str, session_id: Option<String>) -> EngineStreamEvent {
    EngineStreamEvent::BackgroundReviewWait { status: status.to_owned(), session_id, engine: None }
}

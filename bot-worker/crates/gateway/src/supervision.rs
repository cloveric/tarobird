//! The part of `src/gateway/worker.ts` that answers the Hub process: restarts
//! when idle, drains, cancellations and the final stop. It decides when new
//! work may start and when the worker may leave.
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, Promise, Res, Value, obj, spawn};

use crate::control::{self, DrainBlocker, RestartPhase};
use crate::control_channel::ControlChannel;
use crate::idle_watch::IdleWatch;

/// What supervision needs from the running worker. Both parts appear during
/// startup; until then there is nothing to pause.
pub trait Admission {
    fn pause(&self);
    /// Lets scheduled jobs run again. The queue follows separately, because a
    /// newer request may have paused it meanwhile.
    fn resume_schedules(&self) -> LocalFuture<'static, Res>;
    fn resume_queue(&self);
    /// Starts closing the Hub connection.
    fn disconnect(&self) -> Option<Promise<()>>;
}

type Blockers = Rc<dyn Fn() -> Vec<DrainBlocker>>;

struct Inner {
    bot_id: String,
    control: OnceCell<ControlChannel>,
    admission: RefCell<Option<Rc<dyn Admission>>>,
    blockers: RefCell<Option<Blockers>>,
    check_cli: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    idle_watch: OnceCell<IdleWatch>,
    stopped: Deferred<()>,
    channel_stop: RefCell<Option<Promise<()>>>,
    cli_not_ready_notice: RefCell<Option<Promise<()>>>,
    manual_cancellation: RefCell<Option<Promise<RestartPhase>>>,
    manual_restart_id: RefCell<Option<String>>,
    cancelled_restart_id: RefCell<Option<String>>,
    drain_id: RefCell<Option<String>>,
    drain_committed: Cell<bool>,
    draining: Cell<bool>,
    restart_requested: Cell<bool>,
    restarting: Cell<bool>,
    retiring: Cell<bool>,
    stop_requested: Cell<bool>,
    startup_complete: Cell<bool>,
    restart_receipts: Cell<usize>,
    admission_revision: Cell<u64>,
}

#[derive(Clone)]
pub struct Supervision(Rc<Inner>);

fn pid() -> u32 {
    std::process::id()
}

impl Supervision {
    pub fn new(bot_id: &str) -> Self {
        let this = Self(Rc::new(Inner {
            bot_id: bot_id.to_owned(),
            control: OnceCell::new(),
            admission: RefCell::new(None),
            blockers: RefCell::new(None),
            check_cli: RefCell::new(None),
            idle_watch: OnceCell::new(),
            stopped: Deferred::new(),
            channel_stop: RefCell::new(None),
            cli_not_ready_notice: RefCell::new(None),
            manual_cancellation: RefCell::new(None),
            manual_restart_id: RefCell::new(None),
            cancelled_restart_id: RefCell::new(None),
            drain_id: RefCell::new(None),
            drain_committed: Cell::new(false),
            draining: Cell::new(false),
            restart_requested: Cell::new(false),
            restarting: Cell::new(false),
            retiring: Cell::new(false),
            stop_requested: Cell::new(false),
            startup_complete: Cell::new(false),
            restart_receipts: Cell::new(0),
            admission_revision: Cell::new(0),
        }));
        let (ready, fire) = (Rc::downgrade(&this.0), Rc::downgrade(&this.0));
        let watch = IdleWatch::new(
            move || ready.upgrade().map(Self).is_some_and(|this| this.may_retire()),
            // Claim retirement before yielding to teardown. A cancellation arriving after
            // this point must never reopen admission on a process that is already exiting.
            move || {
                if let Some(this) = fire.upgrade().map(Self) {
                    this.0.retiring.set(true);
                    this.idle_watch().stop();
                    this.0.stopped.resolve(());
                }
            },
        );
        let _ = this.0.idle_watch.set(watch);
        this
    }

    fn idle_watch(&self) -> &IdleWatch {
        self.0.idle_watch.get().expect("set in new()")
    }

    /// Connects the parent's channel and tells it what this worker can do.
    pub fn attach_control(&self, control: ControlChannel) {
        let _ = self.0.control.set(control);
        self.send_receipt(obj! { "type": "restart.manual.capable", "pid": pid() }, false);
    }

    fn may_retire(&self) -> bool {
        let wanted = if self.0.draining.get() {
            self.0.drain_committed.get()
        } else {
            self.0.restart_requested.get() || (self.0.manual_restart_id.borrow().is_some() && self.0.manual_cancellation.borrow().is_none())
        };
        wanted && self.is_idle()
    }

    /// Before startup has finished nothing is known, so nothing is idle.
    fn is_idle(&self) -> bool {
        self.0.blockers.borrow().is_some() && self.drain_blockers().is_empty()
    }

    pub fn drain_blockers(&self) -> Vec<DrainBlocker> {
        let blockers = self.0.blockers.borrow().clone();
        match blockers {
            Some(blockers) => blockers(),
            None => vec![DrainBlocker { bot_id: self.0.bot_id.clone(), conversation_key: None, kind: "worker", count: 1 }],
        }
    }

    fn restart_blockers(&self) -> Option<Value> {
        self.0.blockers.borrow().as_ref()?;
        let mut counts: Vec<(&'static str, usize)> = Vec::new();
        for blocker in self.drain_blockers() {
            let kind = if blocker.kind == "worker" { "native_work" } else { blocker.kind };
            match counts.iter_mut().find(|(known, _)| *known == kind) {
                Some((_, count)) => *count += blocker.count,
                None => counts.push((kind, blocker.count)),
            }
        }
        Some(counts.into_iter().map(|(kind, count)| obj! { "type": kind, "count": count }).collect())
    }

    fn has_restart(&self) -> bool {
        self.0.restart_requested.get() || self.0.manual_restart_id.borrow().is_some()
    }

    pub fn admission_paused(&self) -> bool {
        self.0.retiring.get() || self.0.draining.get() || self.has_restart()
    }

    pub fn pause_admission(&self) {
        self.0.admission_revision.set(self.0.admission_revision.get() + 1);
        let admission = self.0.admission.borrow().clone();
        if let Some(admission) = admission {
            admission.pause();
        }
    }

    pub fn stop_requested(&self) -> bool {
        self.0.stop_requested.get()
    }
    pub fn restarting(&self) -> bool {
        self.0.restarting.get()
    }
    pub fn startup_complete(&self) -> bool {
        self.0.startup_complete.get()
    }
    pub fn set_startup_complete(&self) {
        self.0.startup_complete.set(true);
    }
    /// Receipts still on their way to the parent count as transport work.
    pub fn pending_receipts(&self) -> usize {
        self.0.restart_receipts.get()
    }

    pub fn set_admission(&self, admission: Rc<dyn Admission>) {
        *self.0.admission.borrow_mut() = Some(admission);
        if self.0.stop_requested.get() {
            self.stop();
        } else if self.admission_paused() {
            self.pause_admission();
        }
    }

    pub fn set_check_cli(&self, check: impl Fn() -> bool + 'static) {
        *self.0.check_cli.borrow_mut() = Some(Rc::new(check));
    }

    /// Startup is over: idleness can be judged and a pending restart may fire.
    pub fn arm(&self, blockers: impl Fn() -> Vec<DrainBlocker> + 'static) {
        *self.0.blockers.borrow_mut() = Some(Rc::new(blockers));
        self.idle_watch().arm();
    }

    pub async fn wait_stopped(&self) {
        let _ = self.0.stopped.promise().await;
    }

    pub fn begin_teardown(&self) {
        self.0.retiring.set(true);
        self.idle_watch().stop();
    }

    /// The disconnect that `stop` began, if any.
    pub fn channel_stop(&self) -> Option<Promise<()>> {
        self.0.channel_stop.borrow().clone()
    }

    pub fn cli_not_ready_notice(&self) -> Option<Promise<()>> {
        self.0.cli_not_ready_notice.borrow().clone()
    }

    /// Hands the Bot to a replacement worker because its engine program is
    /// missing or has changed on disk.
    pub fn retire_for_cli(&self, engine: &str) {
        self.0.restarting.set(true);
        self.0.startup_complete.set(true);
        drop(self.notify_worker_cli_not_ready(engine));
    }

    /// The same for a worker that is already connected: it leaves when idle.
    pub fn require_restart_for_cli(&self, engine: &str) {
        if self.0.restart_requested.replace(true) {
            return;
        }
        self.retire_for_cli(engine);
        let admission = self.0.admission.borrow().clone();
        if let Some(admission) = admission {
            admission.pause();
        }
        self.idle_watch().want(true);
    }

    fn notify_worker_cli_not_ready(&self, engine: &str) -> Promise<()> {
        if let Some(notice) = &*self.0.cli_not_ready_notice.borrow() {
            return notice.clone();
        }
        let sent = self.control().map(|control| control.send(&obj! { "type": "worker.cli_not_ready", "pid": pid(), "engine": engine }));
        let notice = Promise::start(async move {
            if let Some(sent) = sent {
                let _ = tokio::time::timeout(Duration::from_millis(1_000), sent).await;
            }
            Ok(())
        });
        *self.0.cli_not_ready_notice.borrow_mut() = Some(notice.clone());
        notice
    }

    fn control(&self) -> Option<&ControlChannel> {
        self.0.control.get().filter(|control| control.attached())
    }

    /// Fire and forget, like `process.send` without a callback.
    pub fn send(&self, message: &Value) {
        if let Some(control) = self.control() {
            drop(control.send(message));
        }
    }

    fn send_receipt(&self, receipt: Value, hold_idle: bool) {
        let Some(control) = self.control() else { return };
        let sent = control.send(&receipt);
        if hold_idle {
            self.0.restart_receipts.set(self.0.restart_receipts.get() + 1);
            let this = self.clone();
            spawn(async move {
                sent.await;
                this.0.restart_receipts.set(this.0.restart_receipts.get() - 1);
            });
        }
    }

    fn manual_phase(&self, generation: &str) -> RestartPhase {
        if self.0.retiring.get() {
            return RestartPhase::Retiring;
        }
        if self.0.draining.get() {
            return RestartPhase::Draining;
        }
        if self.0.restart_requested.get() {
            return RestartPhase::Required;
        }
        if let Some(waiting) = &*self.0.manual_restart_id.borrow() {
            return if waiting == generation { RestartPhase::Waiting } else { RestartPhase::Unavailable };
        }
        if self.0.cancelled_restart_id.borrow().as_deref() == Some(generation) { RestartPhase::Cancelled } else { RestartPhase::Absent }
    }

    async fn resume_schedules(&self) -> Res {
        let admission = self.0.admission.borrow().clone();
        match admission {
            Some(admission) => admission.resume_schedules().await,
            None => Ok(()),
        }
    }

    fn resume_queue(&self) {
        let admission = self.0.admission.borrow().clone();
        if let Some(admission) = admission {
            admission.resume_queue();
        }
    }

    async fn cancel_manual_restart(&self, generation: String) -> RestartPhase {
        let check = self.0.check_cli.borrow().clone();
        if check.is_some_and(|check| !check()) {
            return self.manual_phase(&generation);
        }
        let revision = self.0.admission_revision.get();
        if self.resume_schedules().await.is_err() {
            self.pause_admission();
            return RestartPhase::Unavailable;
        }
        let phase = self.manual_phase(&generation);
        if phase != RestartPhase::Waiting {
            return phase;
        }
        if revision != self.0.admission_revision.get() {
            return RestartPhase::Unavailable;
        }
        *self.0.manual_restart_id.borrow_mut() = None;
        *self.0.cancelled_restart_id.borrow_mut() = Some(generation);
        self.0.restarting.set(false);
        self.idle_watch().want(false);
        self.resume_queue();
        RestartPhase::Cancelled
    }

    fn handle_manual_restart(&self, request: &Value) {
        let text = |key: &str| request.str_prop(key).unwrap_or_default().to_owned();
        let (kind, generation, request_id) = (text("type"), text("generation"), text("requestId"));
        let reply = {
            let (this, generation, starting) = (self.clone(), generation.clone(), kind == "restart.manual.start");
            move |phase: RestartPhase| {
                let waiting = matches!(phase, RestartPhase::Waiting | RestartPhase::Required | RestartPhase::Draining);
                let blockers = if waiting { this.restart_blockers() } else { None };
                this.send_receipt(
                    obj! {
                        "type": "restart.manual.result", "generation": generation.as_str(), "requestId": request_id.as_str(),
                        "pid": pid(), "phase": phase.as_str(), "blockers" ?: blockers
                    },
                    starting,
                );
            }
        };
        let phase = self.manual_phase(&generation);
        if kind == "restart.manual.start" && phase == RestartPhase::Absent {
            *self.0.manual_restart_id.borrow_mut() = Some(generation);
            self.0.restarting.set(true);
            self.pause_admission();
            self.idle_watch().want(true);
            reply(RestartPhase::Waiting);
        } else if kind == "restart.manual.cancel" && phase == RestartPhase::Waiting {
            let running = self.0.manual_cancellation.borrow().clone();
            let cancellation = running.unwrap_or_else(|| {
                let cancelled = Deferred::new();
                *self.0.manual_cancellation.borrow_mut() = Some(cancelled.promise());
                let (this, done) = (self.clone(), cancelled.clone());
                spawn(async move {
                    let phase = this.cancel_manual_restart(generation).await;
                    *this.0.manual_cancellation.borrow_mut() = None;
                    done.resolve(phase);
                });
                cancelled.promise()
            });
            spawn(async move {
                if let Ok(phase) = cancellation.await {
                    reply(phase);
                }
            });
        } else {
            reply(phase);
        }
    }

    fn cancel_drain(&self, request_id: Option<String>) {
        self.0.draining.set(false);
        *self.0.drain_id.borrow_mut() = None;
        self.0.drain_committed.set(false);
        self.0.restarting.set(self.0.retiring.get() || self.has_restart());
        self.idle_watch().want(self.has_restart());
        self.0.restart_receipts.set(self.0.restart_receipts.get() + 1);
        let this = self.clone();
        spawn(async move {
            let ok = if this.0.retiring.get() || this.has_restart() {
                true
            } else {
                match this.resume_schedules().await {
                    Ok(()) => {
                        if !this.admission_paused() {
                            this.resume_queue();
                        }
                        true
                    }
                    Err(error) => {
                        tb_js::warn!("{}", error.message());
                        false
                    }
                }
            };
            if let Some(request_id) = request_id {
                this.send_receipt(obj! { "type": "drain.cancelled", "requestId": request_id, "pid": pid(), "ok": ok }, true);
            }
            this.0.restart_receipts.set(this.0.restart_receipts.get() - 1);
        });
    }

    pub fn stop(&self) {
        // A dead parent must not leave its retiring worker reconnecting to a new
        // Hub and accepting input while cron/Bus cleanup is still in progress.
        self.0.stop_requested.set(true);
        self.0.retiring.set(true);
        self.pause_admission();
        self.idle_watch().stop();
        let admission = self.0.admission.borrow().clone();
        if self.0.channel_stop.borrow().is_none()
            && let Some(stop) = admission.and_then(|admission| admission.disconnect())
        {
            *self.0.channel_stop.borrow_mut() = Some(stop);
        }
        self.0.stopped.resolve(());
    }

    /// One message from the parent process.
    pub fn message(&self, value: &Value) {
        if control::shutdown_request_schema().accepts(value) {
            self.stop();
            return;
        }
        if let Some(manual) = control::manual_restart_request_schema().ok(value) {
            self.handle_manual_restart(&manual);
            return;
        }
        let request_id = value.str_prop("requestId").map(str::to_owned);
        if control::cancel_drain_request_schema().accepts(value) {
            self.cancel_drain(request_id);
            return;
        }
        if control::drain_status_request_schema().accepts(value) {
            let drain_id = value.str_prop("drainId");
            let idle = self.0.draining.get() && drain_id == self.0.drain_id.borrow().as_deref() && self.is_idle();
            let blockers: Value = self.drain_blockers().iter().take(128).map(DrainBlocker::value).collect();
            self.send_receipt(
                obj! { "type": "drain.status.result", "requestId": request_id, "drainId": drain_id, "pid": pid(), "idle": idle, "blockers": blockers },
                false,
            );
            return;
        }
        if control::drain_commit_schema().accepts(value) {
            if self.0.draining.get() && value.str_prop("drainId") == self.0.drain_id.borrow().as_deref() {
                self.0.drain_committed.set(true);
            }
            return;
        }
        if !control::restart_request_schema().accepts(value) {
            return;
        }
        self.0.restarting.set(true);
        if value.str_prop("type") == Some("drain.whenIdle") {
            self.0.draining.set(true);
            *self.0.drain_id.borrow_mut() = request_id.clone();
            self.0.drain_committed.set(false);
        } else {
            self.0.restart_requested.set(true);
        }
        self.pause_admission();
        self.idle_watch().want(true);
        if let Some(request_id) = request_id {
            self.send_receipt(obj! { "type": "restart.queued", "requestId": request_id, "pid": pid() }, true);
        }
    }
}

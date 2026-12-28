//! Account usage, context usage and Fast mode, as running processes report them.
use std::rc::Rc;

use tb_engine_api::{ContextUsage, Engine, ObservedSpeed, QuotaOptions, QuotaResult, SpeedTier};
use tb_engine_kit::account_quota::{QUOTA_TTL_MS, apply_claude_quota_event, claude_quota_for_model, parse_claude_usage, quota_read_reason, unavailable_quota};
use tb_engine_kit::adapter_account_quota::AdapterQuotaScope;
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::{Map, Promise, Res, Value, json, re, time};

use super::ClaudeStreamAdapter;
use super::types::*;
use crate::clock::now_ms;
use crate::native_control::{CLAUDE_USAGE_DETACHED, CONTROL_ERROR, ControlFailure, is_rejected_control};

const GET_USAGE: &str = "get_usage";

/// Of a `get_usage` answer only the figures are read. `skip_behaviors` spares the CLI the walk through all local
/// transcripts (2.1.358: 0.3 s instead of 2 s at rest), and `detached` lets a prompt or an interrupt pass the
/// question (started after 1 ms instead of 2 s). A CLI without `get_usage_detached_v1` ignores what it does not know.
fn usage_fields() -> Map<String, Value> {
    Map::from_iter(["skip_behaviors", "detached"].map(|name| (name.to_owned(), Value::Bool(true))))
}

pub(super) struct FastModeReceipt {
    model: Option<String>,
    on: bool,
    reason: Option<String>,
    at: i64,
}

fn put(snapshot: &mut Value, key: &str, value: impl Into<Value>) {
    if let Value::Object(fields) = snapshot {
        fields.insert(key.to_owned(), value.into());
    }
}

fn observed_at(snapshot: &Value) -> Option<i64> {
    snapshot.str_prop("observedAt").filter(|at| !at.is_empty()).and_then(time::parse)
}

fn is_unsupported(snapshot: &Value) -> bool {
    snapshot.prop("capability").and_then(|capability| capability.str_prop("mode")) == Some("unsupported")
}

fn is_newer_passive_snapshot(candidate: &QuotaRecord, current: &QuotaRecord) -> bool {
    let at = |record: &QuotaRecord| record.snapshot.borrow().as_ref().and_then(observed_at);
    match (at(candidate), at(current)) {
        (Some(candidate_ms), Some(current_ms)) if candidate_ms != current_ms => candidate_ms > current_ms,
        (Some(_), Some(_)) => candidate.snapshot_seq.get() > current.snapshot_seq.get(),
        (candidate, current) => candidate.is_some() && current.is_none(),
    }
}

impl ClaudeStreamAdapter {
    pub(super) fn quota_scope(&self) -> AdapterQuotaScope {
        let source = self.quota_source.borrow().upgrade().filter(|source| self.is_live_quota_worker(source));
        // Without a passive source the readings are get_usage answers. Their revision does not name processes: a Bot
        // starts and ends processes with its turns, and a revision that changed each time made the App drop the Bot's
        // reading whenever the Bot was busy. It changes with the login state the Host can see (files, environment).
        match source {
            _ if self.is_destroyed() => self.quota_cache.capture("destroyed"),
            Some(source) => self.quota_cache.capture(&source.quota.id.to_string()),
            None => self.quota_cache.capture("usage"),
        }
    }

    /// Usage is asked only of a process that is not working on a turn. A question during a turn would count
    /// as that turn's activity (the inactivity watchdog restarts on every byte to or from the process) and is not
    /// needed: readings are taken when a conversation opens and when a reply ends.
    fn usage_idle(&self, worker: &Worker) -> bool {
        !worker.retired.get()
            && worker.pending_turn.borrow().is_none()
            && worker.continuation_turn.borrow().is_none()
            && !worker.native_turn_open.get()
            && !worker.task_notification_turn_active.get()
    }

    fn is_live_quota_worker(&self, worker: &WorkerRef) -> bool {
        !worker.retired.get() && self.workers.borrow().values().any(|known| Rc::ptr_eq(known, worker))
    }

    fn drop_passive_source(&self, worker: &WorkerRef) {
        worker.quota.snapshot.take();
        let current = self.quota_source.borrow().upgrade();
        if current.is_some_and(|source| Rc::ptr_eq(&source, worker)) {
            *self.quota_source.borrow_mut() = std::rc::Weak::new();
            self.quota_cache.invalidate();
        }
    }

    fn promote_passive_source(&self, worker: &WorkerRef, scope: &AdapterQuotaScope) -> bool {
        let entry = &worker.quota;
        let Some(snapshot) = entry.snapshot.read() else { return false };
        if !self.is_live_quota_worker(worker) || self.newest_usage(&entry.credential_revision).is_some() {
            return false;
        }
        if let Some(current) = self.quota_source.borrow().upgrade()
            && !Rc::ptr_eq(&current, worker)
            && self.is_live_quota_worker(&current)
        {
            let known = &current.quota;
            if known.snapshot.borrow().is_some() && known.credential_revision == entry.credential_revision && !is_newer_passive_snapshot(entry, known) {
                return false;
            }
        }
        self.kept_usage.take();
        *self.quota_source.borrow_mut() = Rc::downgrade(worker);
        self.quota_cache.store(scope, snapshot, None, None);
        true
    }

    /// One usage request. Asking is not use: the idle clock of a process that was idle is put back, so a reading
    /// never keeps a process alive. Only the CLI's own "Unsupported control request subtype" answer is remembered
    /// for the process; any other failure may be asked again.
    async fn ask_usage(&self, worker: &WorkerRef, request: &'static str, timeout_ms: u64, fields: Map<String, Value>) -> Res<Value> {
        // A question is not use of the process, but sending it and receiving its answer both touch the activity
        // clock. It is put back right after the send, and again for an answer that comes promptly. An answer that is
        // minutes late leaves the clock at its arrival: a turn may have run meanwhile, and its time must not be undone.
        let (idle_since, was_idle, sent_at) = (worker.last_activity_at.get(), self.usage_idle(worker), now_ms());
        let put_back = || {
            if was_idle && self.usage_idle(worker) {
                worker.last_activity_at.set(idle_since);
            }
        };
        let answer = worker.control.request(request, fields, timeout_ms.max(1));
        put_back();
        let result = answer.await;
        if let Err(error) = &result
            && is_rejected_control(error)
            && re!("unsupported control request", "i").test(error.message())
        {
            let entry = &worker.quota;
            entry.unasked.borrow_mut().insert(request);
            if request == GET_USAGE && entry.snapshot.borrow().is_some() && !worker.retired.get() && !self.is_destroyed() {
                let scope = self.quota_cache.capture(&entry.id.to_string());
                if scope.verifiable && scope.auth_mode == "subscription" && scope.credential_revision == entry.credential_revision {
                    self.promote_passive_source(worker, &scope);
                } else {
                    self.drop_passive_source(worker);
                }
            }
        }
        if now_ms() - sent_at <= CLAUDE_USAGE_ACK_TIMEOUT_MS as i64 {
            put_back();
        }
        result
    }

    /// Claude's own `/context` accounting for this conversation's running process: asked while it is idle, and
    /// its last answer for the same session while it works on a turn. No process is started for it.
    pub(super) async fn context_usage(&self, session_id: &str) -> Option<ContextUsage> {
        let worker = self.worker(session_id)?;
        if worker.retired.get() || self.is_destroyed() {
            return None;
        }
        let asked = worker.session();
        if !self.usage_idle(&worker) || worker.quota.unasked.borrow().contains("get_context_usage") {
            return worker.quota.context.borrow().as_ref().filter(|(session, _)| *session == asked).map(|(_, usage)| usage.clone());
        }
        let reply = self.ask_usage(&worker, "get_context_usage", CLAUDE_CONTEXT_ACK_TIMEOUT_MS, Map::new()).await.ok()?;
        // A /clear or resume while the question was out: the answer is about the session before it.
        if worker.session() != asked {
            return None;
        }
        let count = |key: &str| reply.f64_prop(key).filter(|number| number.is_finite() && *number >= 0.0).map(|number| number as u64);
        let used = count("totalTokens")?;
        let window = count("maxTokens").or_else(|| count("rawMaxTokens")).filter(|window| *window > 0)?;
        if !self.worker(session_id).is_some_and(|current| Rc::ptr_eq(&current, &worker)) {
            return None;
        }
        let compact = count("autoCompactThreshold").filter(|compact| *compact > 0 && reply.bool_prop("isAutoCompactEnabled") == Some(true));
        let usage = ContextUsage { pressure_tokens: Some(used), context_window: Some(window), auto_compact_tokens: compact, projected_tokens: None };
        *worker.quota.context.borrow_mut() = Some((worker.session(), usage.clone()));
        Some(usage)
    }

    /// The process to ask for `get_usage`, among those started under the login `credential_revision` that have not
    /// refused it: the idle one that worked last, or, when every process is on a turn, the busy one that worked last.
    /// A busy one only if it lists the capability to answer apart from its other input: without it Claude Code reads
    /// nothing else until it has answered (5 to 21 s measured), and a message, a withdrawal and Stop would all wait.
    fn usage_worker(&self, credential_revision: &str) -> Option<WorkerRef> {
        let (mut idle, mut busy): (Option<WorkerRef>, Option<WorkerRef>) = (None, None);
        for worker in self.distinct_workers() {
            if worker.retired.get() || worker.quota.unasked.borrow().contains(GET_USAGE) || worker.quota.credential_revision != credential_revision {
                continue;
            }
            let best = if self.usage_idle(&worker) {
                &mut idle
            } else if worker.control.has(CLAUDE_USAGE_DETACHED) {
                &mut busy
            } else {
                continue;
            };
            if best.as_ref().is_none_or(|best| worker.last_activity_at.get() > best.last_activity_at.get()) {
                *best = Some(worker);
            }
        }
        idle.or(busy)
    }

    /// Asks a process for `get_usage`, once at a time, and keeps its answer whenever it arrives within
    /// `CLAUDE_USAGE_LATE_MS`, also after the read that asked has given up waiting. Claude Code fetches the figures on
    /// every request and can take over a minute; dropping a late answer left the Bot with no reading at all.
    fn usage_question(&self, worker: &WorkerRef) -> Promise<Value> {
        if let Some(asking) = worker.quota.asking.read() {
            return asking;
        }
        let (this, asked) = (self.clone(), worker.clone());
        let question = Promise::start(async move {
            let entry = asked.quota.clone();
            let answer =
                this.ask_usage(&asked, GET_USAGE, this.usage_late_ms, usage_fields()).await.and_then(|reply| parse_claude_usage(Some(&reply), now_ms()));
            // One question at a time: nothing else can have taken this slot meanwhile.
            entry.asking.take();
            let usage = answer?;
            // Asked under one login and answered under another: not a reading of the current one.
            if this.quota_scope().credential_revision != entry.credential_revision {
                return Ok(usage);
            }
            if is_unsupported(&usage) {
                entry.usage.take();
                this.kept_usage.take();
            } else {
                *entry.usage.borrow_mut() = Some(usage.clone());
                *this.kept_usage.borrow_mut() = Some(entry.clone());
            }
            *this.quota_source.borrow_mut() = std::rc::Weak::new();
            this.quota_cache.invalidate();
            Ok(usage)
        });
        if !question.is_settled() {
            *worker.quota.asking.borrow_mut() = Some(question.clone());
        }
        question
    }

    /// The Bot's newest `get_usage` answer given under the login `credential_revision`, with the answering process's model.
    fn newest_usage(&self, credential_revision: &str) -> Option<(Value, Option<String>)> {
        let kept = self.kept_usage.read()?;
        let usage = kept.usage.read().filter(|usage| usage.prop("observedAt").is_some_and(ValueExt::truthy))?;
        (kept.credential_revision == credential_revision).then(|| (usage, kept.model.read()))
    }

    /// Quota is read from a running engine of this Bot, so the answer is about the account that engine uses;
    /// where its login is kept (a file, the system keychain) does not matter. The newest answer stays the Bot's
    /// reading while no process can give a newer one. With no answer yet and no running engine only the earlier
    /// passive rules apply; no process is started for a reading.
    pub(super) async fn account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        let scope = self.quota_scope();
        let passive = self.quota_cache.response(&scope, &options).unwrap_or_else(|| self.quota_cache.failure(&scope, "no_passive_event"));
        let running =
            !self.is_destroyed() && self.workers.borrow().values().any(|worker| !worker.retired.get() && !worker.quota.unasked.borrow().contains(GET_USAGE));
        // No process to ask (none is started for a reading) and no earlier answer, or the request itself is void.
        if !running && self.newest_usage(&scope.credential_revision).is_none()
            || tb_engine_api::is_aborted(options.signal.as_ref())
            || is_unsupported(&passive.snapshot)
            || filled(options.expected_revision.as_deref()).is_some_and(|expected| expected != scope.revision)
        {
            return Ok(passive);
        }
        let mut failure = None;
        let mut after_revision = scope.revision.clone();
        if options.refresh
            && running
            && let Some(worker) = self.usage_worker(&scope.credential_revision)
        {
            let mut usage = None;
            let wait_ms = options.timeout_ms.unwrap_or(CLAUDE_USAGE_ACK_TIMEOUT_MS).clamp(1, CLAUDE_USAGE_ACK_TIMEOUT_MS);
            // This read waits only so long. The question stays out; its answer is stored when it comes (usage_question).
            match tokio::time::timeout(std::time::Duration::from_millis(wait_ms), self.usage_question(&worker)).await {
                Ok(Ok(answer)) => usage = Some(answer),
                Ok(Err(_)) | Err(_) if worker.quota.unasked.borrow().contains(GET_USAGE) => {
                    let fallback = self.quota_scope();
                    if fallback.credential_revision != scope.credential_revision {
                        return Ok(self.quota_cache.failure(&fallback, "auth_changed"));
                    }
                    if self.newest_usage(&fallback.credential_revision).is_none() {
                        return Ok(self
                            .quota_cache
                            .response(&fallback, &QuotaOptions { expected_revision: None, ..options })
                            .unwrap_or_else(|| self.quota_cache.failure(&fallback, "no_passive_event")));
                    }
                }
                Ok(Err(error)) => {
                    let timed_out = error.is(CONTROL_ERROR) && error.data::<ControlFailure>() == Some(&ControlFailure::Timeout);
                    failure = Some(quota_read_reason(&error).unwrap_or(if timed_out { "timeout" } else { "native_error" }));
                }
                Err(_) => failure = Some("timeout"),
            }
            // The login changed while the question was out: the answer cannot be told to be about the current one.
            let after = self.quota_scope();
            if after.credential_revision != scope.credential_revision {
                return Ok(self.quota_cache.failure(&after, "auth_changed"));
            }
            after_revision = after.revision;
            // An API key, or a login without windows: answered for this call, and no earlier reading of the Bot holds any longer.
            if let Some(usage) = usage.filter(is_unsupported) {
                return Ok(QuotaResult { revision: after_revision, snapshot: usage, proof: None });
            }
        }
        let now = now_ms();
        let active = json!({ "mode": "active" });
        let result = |snapshot| Ok(QuotaResult { revision: after_revision.clone(), snapshot, proof: None });
        let mut reading = match self.newest_usage(&scope.credential_revision) {
            Some((usage, model)) => claude_quota_for_model(&usage, model.as_deref()),
            None if passive.snapshot.prop("observedAt").is_some_and(ValueExt::truthy) => {
                let mut snapshot = passive.snapshot;
                put(&mut snapshot, "capability", active);
                snapshot
            }
            None => {
                let mut snapshot = unavailable_quota(Engine::Claude, failure.unwrap_or("not_loaded"), now, scope.auth_mode);
                put(&mut snapshot, "capability", active);
                return result(snapshot);
            }
        };
        if let Some(failure) = failure {
            put(&mut reading, "state", "stale");
            put(&mut reading, "reason", failure);
            put(&mut reading, "lastAttemptAt", time::iso(now));
        } else if reading.str_prop("state") == Some("ready") && observed_at(&reading).is_some_and(|at| now - at >= QUOTA_TTL_MS) {
            put(&mut reading, "state", "stale");
        }
        result(reading)
    }

    pub(super) fn observe_account_quota(&self, worker: &WorkerRef, frame: &Value) {
        let kind = frame.str_prop("type");
        if kind != Some("rate_limit_event") && !(kind == Some("assistant") && frame.prop("usage_report").is_some_and(|report| !report.is_null())) {
            return;
        }
        let entry = &worker.quota;
        if self.is_destroyed() || !self.is_live_quota_worker(worker) {
            return;
        }
        let scope = self.quota_cache.capture(&entry.id.to_string());
        if !scope.verifiable || scope.auth_mode != "subscription" || scope.credential_revision != entry.credential_revision {
            return self.drop_passive_source(worker);
        }
        let applied = apply_claude_quota_event(entry.snapshot.borrow().as_ref(), frame, now_ms());
        // Invalid native quota data must never interrupt the user's conversation.
        let Ok(Some(snapshot)) = applied else { return };
        *entry.snapshot.borrow_mut() = Some(snapshot);
        self.passive_event_sequence.set(self.passive_event_sequence.get() + 1);
        entry.snapshot_seq.set(self.passive_event_sequence.get());
        // Passive stream events only drive the quota cache once this worker refuses `get_usage`.
        // Promoting them before then changes `quota_scope()`'s revision mid-turn on Windows/Linux
        // (where `.credentials.json` is verifiable) and lets sparse single-window events shadow `get_usage`.
        if entry.unasked.borrow().contains(GET_USAGE) {
            self.promote_passive_source(worker, &scope);
        }
    }

    /// Claude reports Fast mode on system/init and again on each result. Init can be answered before the
    /// CLI's own account check has returned, so a result may turn it off (extra_usage_disabled). A frame
    /// without the field leaves the earlier answer in place; `cooldown` is a temporary pause.
    pub(super) fn observe_fast_mode(&self, worker: &Worker, frame: &Value, turn_result: bool) {
        if worker.skip_fast_mode_result.get() {
            if turn_result {
                worker.skip_fast_mode_result.set(false);
            }
            return;
        }
        let Some(state) = frame.str_prop("fast_mode_state").filter(|state| matches!(*state, "on" | "off" | "cooldown")) else { return };
        let reason = frame.str_prop("fast_mode_disabled_reason").map(trim).filter(|reason| !reason.is_empty()).map(|reason| head16(reason, 160).to_owned());
        worker.observed_fast_mode_on.set(Some(state == "on"));
        *worker.observed_fast_mode_disabled_reason.borrow_mut() = match state {
            "cooldown" => Some("cooldown".to_owned()),
            "on" => None,
            _ => reason.clone(),
        };
        // Only an opted-in process answers for the account; otherwise it reports sdk_opt_in_required.
        if worker.fast_mode.get() != Some(true) || state == "cooldown" {
            return;
        }
        let model = worker.observed_model.read().filter(|model| !model.is_empty());
        if state == "on" && turn_result {
            *self.fast_mode_receipt.borrow_mut() = Some(FastModeReceipt { model, on: true, reason: None, at: now_ms() });
        } else if state == "off" && reason.as_deref().is_some_and(|reason| !CLAUDE_FAST_UNSETTLED_REASONS.contains(&reason)) {
            *self.fast_mode_receipt.borrow_mut() = Some(FastModeReceipt { model, on: false, reason, at: now_ms() });
        }
    }

    pub(super) fn speed_state(&self, session_id: Option<&str>) -> Option<ObservedSpeed> {
        let Some(worker) = filled(session_id).and_then(|session_id| self.worker(session_id)) else {
            let receipt = self.fast_mode_receipt.borrow();
            let receipt = receipt.as_ref().filter(|receipt| now_ms() - receipt.at < CLAUDE_FAST_RECEIPT_TTL_MS)?;
            return Some(ObservedSpeed {
                live: false,
                model: receipt.model.clone(),
                configured: Some(SpeedTier::Fast),
                fast_mode_state_on: Some(receipt.on),
                fast_mode_disabled_reason: receipt.reason.clone(),
                ..ObservedSpeed::default()
            });
        };
        let deferred = worker.speed_setting_deferred.get() || filled(worker.deferred_settings_key.borrow().as_deref()).is_some();
        let busy = worker.pending_turn.borrow().is_some() || worker.continuation_turn.borrow().is_some() || worker.stop_fence.borrow().is_some();
        let on = worker.observed_fast_mode_on.get();
        let fast = |on| if on { SpeedTier::Fast } else { SpeedTier::Default };
        let configured = worker.fast_mode.get();
        let fallback = configured == Some(true) && on == Some(false);
        Some(ObservedSpeed {
            live: true,
            model: worker.observed_model.read().filter(|model| !model.is_empty()),
            configured: Some(configured.map_or(SpeedTier::Follow, fast)),
            effective: Some(fast(on.unwrap_or(configured == Some(true)))),
            effective_status: Some(match on {
                _ if fallback => "fallback",
                Some(true) => "active",
                Some(false) => "off",
                None => "unverified",
            }),
            fast_mode_state_on: on,
            fast_mode_disabled_reason: worker.observed_fast_mode_disabled_reason.read(),
            reason_code: if deferred { Some("worker_deferred".to_owned()) } else { fallback.then(|| "session_fallback".to_owned()) },
            busy: Some(busy),
            ..ObservedSpeed::default()
        })
    }
}

//! `src/core/run-record.ts`: the bounded journal of a run, which the App
//! shows in the "run process" view.
//!
//! Entries are `Rc<RunEntry>` and never changed in place: a change replaces
//! the `Rc`, so a card that is still being sent keeps the entry it was made
//! from, and rendering one more card copies no entry.
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, RunScope, ScopedEvent, TextEvent, ToolProgress, ToolResult, ToolUse};
use tb_js::json::{ValueExt, stringify, stringify_pretty};
use tb_js::string::{head16, len16, tail16};
use tb_js::{Map, Value, hash, json, obj, re, time};
use tb_protocol::run::{EntryKind, EntryStatus, RUN_BYTE_LIMIT, RUN_ENTRY_LIMIT, RunEntry, RunPhase, RunSource, RunSummary, is_context_maintenance};
use tb_protocol::run_plan::{MAX_RUN_PLAN_INPUT_CHARS, serialize_run_plan_input};
use tb_protocol::run_tools::{ToolAction, run_tool_action, run_tool_labels};

use crate::card_renderer::RunStatus;

/// Evidence may fill the journal while many tools still await their receipts.
/// Reserve bounded space for every entry's revision, terminal status,
/// timestamp, exit code and duration; reaching the capture limit must not
/// freeze a spinner.
const CAPTURE_BYTE_LIMIT: usize = RUN_BYTE_LIMIT - RUN_ENTRY_LIMIT * 256;
const SCOPED_ENTRY_LIMIT: usize = 500;
const ENTRIES_PER_SCOPE: usize = 200;
const BYTES_PER_SCOPE: usize = 512 * 1024;
const TEXT_LIMIT: usize = 32768;
const OUTPUT_LIMIT: usize = 65536;

/// `value.slice(0, 512)`
fn short(text: &str) -> String {
    head16(text, 512).to_owned()
}

#[derive(Clone, Copy, Debug, Default)]
struct Used {
    bytes: usize,
    count: usize,
}

/// What sub-agents and background tasks have used of the journal: it is
/// bounded apart from the main run, so that they cannot crowd it out.
#[derive(Clone, Debug, Default)]
struct ScopeBudget {
    total: Used,
    scopes: HashMap<String, Used>,
}

#[derive(Clone, Debug)]
pub struct RunRecord {
    pub root_scope_id: Option<String>,
    pub id: String,
    pub started_at: i64,
    pub updated_at: i64,
    pub revision: i64,
    pub truncated: bool,
    pub phase: RunPhase,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub ended_at: Option<i64>,
    entries: Vec<Rc<RunEntry>>,
    /// The JSON size of each entry, in the same order.
    sizes: Vec<usize>,
    bytes: usize,
    scoped: ScopeBudget,
}

pub fn create_run_record(model: Option<&str>, effort: Option<&str>) -> RunRecord {
    let now = time::now_ms();
    let filled = |text: Option<&str>| text.filter(|text| !text.is_empty()).map(short);
    RunRecord {
        root_scope_id: None,
        id: hash::uuid(),
        started_at: now,
        updated_at: now,
        revision: 0,
        truncated: false,
        phase: RunPhase::Thinking,
        model: filled(model),
        effort: filled(effort),
        ended_at: None,
        entries: Vec::new(),
        sizes: Vec::new(),
        bytes: 0,
        scoped: ScopeBudget::default(),
    }
}

impl RunRecord {
    pub fn entries(&self) -> &[Rc<RunEntry>] {
        &self.entries
    }
    /// The JSON size of all entries.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// `Buffer.byteLength(JSON.stringify(entry))` without building the text.
fn json_bytes(entry: &RunEntry) -> usize {
    struct Counter(usize);
    impl Write for Counter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0 += data.len();
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    // Plain data into a counter cannot fail.
    let _ = serde_json::to_writer(&mut counter, entry);
    counter.0
}

fn is_question_tool(name: &str) -> bool {
    re!("AskUserQuestion|request_user_input").test(name)
}

fn is_open(status: EntryStatus) -> bool {
    matches!(status, EntryStatus::Running | EntryStatus::Waiting)
}

/// Shortens the parts of an entry to their limits and marks it when something
/// was cut.
fn bound(mut entry: RunEntry) -> RunEntry {
    let mut cut = false;
    if let Some(changes) = &mut entry.changes {
        cut |= changes.len() > 20;
        changes.truncate(20);
        let mut remaining = 32768;
        for change in changes {
            for (text, limit) in [(&mut change.path, 2048), (&mut change.diff, remaining)] {
                if len16(text) > limit {
                    *text = head16(text, limit).to_owned();
                    cut = true;
                }
            }
            remaining = remaining.saturating_sub(len16(&change.diff));
        }
    }
    if let Some(sources) = &mut entry.sources {
        let (before, mut remaining) = (sources.len(), 16384_isize);
        sources.truncate(30);
        for source in sources.iter_mut() {
            for (text, limit) in [(Some(&mut source.url), 4096), (source.title.as_mut(), 512)] {
                if let Some(text) = text.filter(|text| len16(text) > limit) {
                    *text = head16(text, limit).to_owned();
                    cut = true;
                }
            }
        }
        sources.retain(|source| {
            remaining -= (len16(&source.url) + source.title.as_deref().map_or(0, len16)) as isize;
            remaining >= 0
        });
        cut |= sources.len() != before;
    }
    // Keep live public progress moving after a long thought reaches its
    // capture cap. Other evidence retains its original prefix; all caps remain
    // explicit.
    let thinking = entry.kind == EntryKind::Thinking;
    for (text, limit, tail) in [(&mut entry.text, TEXT_LIMIT, thinking), (&mut entry.input, TEXT_LIMIT, false), (&mut entry.output, OUTPUT_LIMIT, false)] {
        // The byte length is an upper bound, so short text is not counted.
        if let Some(text) = text.as_mut().filter(|text| text.len() > limit && len16(text) > limit) {
            *text = if tail { tail16(text, limit) } else { head16(text, limit) }.to_owned();
            cut = true;
        }
    }
    if cut {
        entry.truncated = Some(true);
    }
    entry
}

/// An entry as it was when an event looked it up.
struct Known {
    index: usize,
    entry: Rc<RunEntry>,
}

impl RunRecord {
    fn known(&self, index: usize) -> Known {
        Known { index, entry: self.entries[index].clone() }
    }

    fn find(&self, test: impl Fn(&RunEntry) -> bool) -> Option<Known> {
        self.entries.iter().position(|entry| test(entry)).map(|index| self.known(index))
    }

    fn find_last(&self, test: impl Fn(&RunEntry) -> bool) -> Option<Known> {
        self.entries.iter().rposition(|entry| test(entry)).map(|index| self.known(index))
    }

    fn update(&mut self, entry: RunEntry, previous: Option<&Known>) {
        let mut entry = bound(entry);
        let mut bytes = json_bytes(&entry);
        // An event may replace an entry twice. The second time, the entry it
        // looked up is no longer in the list and only its size still counts.
        let listed = previous.is_some_and(|known| Rc::ptr_eq(&self.entries[known.index], &known.entry));
        let old_bytes = match previous {
            None => 0,
            Some(known) if listed => self.sizes[known.index],
            Some(known) => json_bytes(&known.entry),
        };
        if previous.is_none() && self.entries.len() >= RUN_ENTRY_LIMIT {
            self.truncated = true;
            return;
        }
        let grown = |used: usize, bytes: usize| (used + bytes).saturating_sub(old_bytes);
        let scope = entry.scope.as_ref().map(|scope| (scope.id.clone(), self.scoped.scopes.get(&scope.id).copied().unwrap_or_default()));
        let scope_full = scope.as_ref().is_some_and(|(_, used)| {
            previous.is_none() && (self.scoped.total.count >= SCOPED_ENTRY_LIMIT || used.count >= ENTRIES_PER_SCOPE)
                || grown(self.scoped.total.bytes, bytes) > CAPTURE_BYTE_LIMIT / 4
                || grown(used.bytes, bytes) > BYTES_PER_SCOPE
        });
        if scope_full || grown(self.bytes, bytes) > CAPTURE_BYTE_LIMIT {
            self.truncated = true;
            let Some(known) = previous else { return };
            // Retain the already captured evidence and the actual new receipt.
            // Its reserved metadata fits even when the final output itself
            // cannot fit.
            let old = &*known.entry;
            entry = RunEntry {
                revision: entry.revision,
                status: entry.status,
                truncated: Some(true),
                ended_at: entry.ended_at.or(old.ended_at),
                exit_code: entry.exit_code.or(old.exit_code),
                duration_ms: entry.duration_ms.or(old.duration_ms),
                ..old.clone()
            };
            bytes = json_bytes(&entry);
        }
        if entry.truncated == Some(true) {
            self.truncated = true;
        }
        self.bytes = grown(self.bytes, bytes);
        if let Some((id, mut used)) = scope {
            let added = usize::from(previous.is_none());
            used = Used { bytes: grown(used.bytes, bytes), count: used.count + added };
            self.scoped.scopes.insert(id, used);
            self.scoped.total = Used { bytes: grown(self.scoped.total.bytes, bytes), count: self.scoped.total.count + added };
        }
        match previous {
            None => {
                self.entries.push(Rc::new(entry));
                self.sizes.push(bytes);
            }
            Some(known) if listed => {
                self.entries[known.index] = Rc::new(entry);
                self.sizes[known.index] = bytes;
            }
            Some(_) => {}
        }
    }

    /// Every entry for which `test` holds gets `status` and ends now.
    fn end_all(&mut self, now: i64, test: impl Fn(&RunEntry) -> bool, status: impl Fn(&RunEntry) -> EntryStatus) {
        for index in 0..self.entries.len() {
            if test(&self.entries[index]) {
                let known = self.known(index);
                let status = status(&known.entry);
                self.update(RunEntry { revision: self.revision, status, ended_at: Some(now as f64), ..(*known.entry).clone() }, Some(&known));
            }
        }
    }

    fn touch(&mut self, now: i64) {
        self.updated_at = now;
        self.revision += 1;
    }

    fn new_entry(&self, kind: EntryKind, status: EntryStatus, now: i64) -> RunEntry {
        RunEntry::new(self.entries.len() as i64 + 1, self.revision, kind, status, now as f64)
    }
}

/// The events that a sub-agent or background task can also report.
enum Public<'a> {
    Text(&'a TextEvent),
    Thinking(&'a TextEvent),
    ToolUse(&'a ToolUse),
    Permission(&'a ToolUse),
    Progress(&'a ToolProgress),
    Result(&'a ToolResult),
}

/// Capture public engine events BEFORE transport-card truncation. Exact native
/// IDs win; ambiguous id-less results never complete an unrelated parallel
/// tool.
pub fn record_run_event(record: &mut RunRecord, event: &EngineStreamEvent) {
    record_run_event_at(record, event, time::now_ms());
}

pub fn record_run_event_at(record: &mut RunRecord, event: &EngineStreamEvent, now: i64) {
    match event {
        EngineStreamEvent::Scoped(scoped) => {
            if record.ended_at.is_some_and(|at| at != 0) {
                return;
            }
            let phase = record.phase;
            record_scoped(record, &scoped.event, &scoped.scope, now);
            // Child/review activity never changes the parent turn phase.
            record.phase = phase;
            return;
        }
        EngineStreamEvent::TaskNotification(_) => return,
        EngineStreamEvent::PlanUpdate { continuation: true, .. } => {}
        _ if record.ended_at.is_some_and(|at| at != 0) => return,
        _ => {}
    }
    record.touch(now);
    match event {
        EngineStreamEvent::AssistantText(text) => record_public(record, Public::Text(text), None, now),
        EngineStreamEvent::Thinking(text) => record_public(record, Public::Thinking(text), None, now),
        EngineStreamEvent::ToolUse(tool) => record_public(record, Public::ToolUse(tool), None, now),
        EngineStreamEvent::PermissionRequest(tool) => record_public(record, Public::Permission(tool), None, now),
        EngineStreamEvent::ToolProgress(progress) => record_public(record, Public::Progress(progress), None, now),
        EngineStreamEvent::ToolResult(result) => record_public(record, Public::Result(result), None, now),
        EngineStreamEvent::EngineRetry { status, attempt, reason, delay_ms, .. } => record_retry(record, status, *attempt, reason, *delay_ms, now),
        EngineStreamEvent::SubagentActivity { id, kind, agent_id, label, model, effort, .. } => {
            // A receipt is not an executing tool and must not change the parent
            // phase, settle an unrelated task, or imply a duration that the CLI
            // never supplied.
            let name = format!("subagent_{kind}");
            if record.find(|entry| entry.scope.is_none() && entry.name.as_ref() == Some(&name) && entry.call_id.as_ref() == Some(id)).is_none() {
                let input = obj! { "agentId": agent_id, "label": label, "model" ?: model.as_ref(), "effort" ?: effort.as_ref() };
                let entry = RunEntry {
                    name: Some(name),
                    call_id: Some(id.clone()),
                    input: Some(stringify_pretty(&input)),
                    ..record.new_entry(EntryKind::Text, EntryStatus::Done, now)
                };
                record.update(entry, None);
            }
        }
        EngineStreamEvent::BackgroundReviewWait { status, engine, .. } => record_wait(record, "background_review_wait", status, engine.as_deref(), now),
        EngineStreamEvent::NativeInputWait { status, engine, .. } => record_wait(record, "native_input_wait", status, engine.as_deref(), now),
        EngineStreamEvent::ContextCompaction { id, status, checkpoint, duration_ms, .. } => {
            let name = if *checkpoint == Some(true) { "context_checkpoint" } else { "context_compaction" };
            record_compaction(record, name, id, status, *duration_ms, now);
        }
        EngineStreamEvent::PlanUpdate { todos, .. } => {
            let input = serialize_run_plan_input(Some(&obj! { "todos": todos }), MAX_RUN_PLAN_INPUT_CHARS);
            let entry = RunEntry { name: Some("native-todo".to_owned()), input: Some(input), ..record.new_entry(EntryKind::Plan, EntryStatus::Done, now) };
            record.update(entry, None);
        }
        EngineStreamEvent::UserInputRequest { tool_name, tool_input, .. } => {
            // This request is non-blocking: record it without claiming the CLI
            // paused.
            let entry = RunEntry {
                name: Some(tool_name.clone()),
                input: Some(stringify_pretty(tool_input)),
                ..record.new_entry(EntryKind::Question, EntryStatus::Done, now)
            };
            record.update(entry, None);
        }
        EngineStreamEvent::BackgroundTaskStarted { origin, task_id, description, .. } => {
            record_background_task(record, "background_task_started", *origin, task_id, description.as_ref(), Some("running"), now);
        }
        EngineStreamEvent::BackgroundTaskFinished { origin, task_id, summary, status, .. } => {
            record_background_task(record, "background_task_finished", *origin, task_id, summary.as_ref(), status.as_deref(), now);
        }
        EngineStreamEvent::Result(_) => record.phase = RunPhase::Delivering,
        EngineStreamEvent::Session { .. } | EngineStreamEvent::HistoryAnchor { .. } | EngineStreamEvent::TaskNotification(_) | EngineStreamEvent::Scoped(_) => {
        }
    }
}

fn record_scoped(record: &mut RunRecord, event: &ScopedEvent, scope: &RunScope, now: i64) {
    let public = match event {
        ScopedEvent::ScopeStatus { status, text } => {
            record.touch(now);
            if status != "running" {
                let mut ids = HashSet::from([scope.id.clone()]);
                loop {
                    let children =
                        record.entries.iter().filter_map(|entry| entry.scope.as_ref()).filter(|scope| {
                            scope.parent_id.as_ref().is_some_and(|parent| !parent.is_empty() && ids.contains(parent)) && !ids.contains(&scope.id)
                        });
                    let children: Vec<String> = children.map(|scope| scope.id.clone()).collect();
                    if children.is_empty() {
                        break;
                    }
                    ids.extend(children);
                }
                let ended = if status == "stopped" { EntryStatus::Stopped } else { EntryStatus::Unknown };
                record.end_all(now, |entry| is_open(entry.status) && entry.scope.as_ref().is_some_and(|scope| ids.contains(&scope.id)), |_| ended);
            }
            if let Some(text) = text.as_ref().filter(|text| !text.is_empty()) {
                record.touch(now);
                record_public(record, Public::Text(&TextEvent { text: text.clone(), ..TextEvent::default() }), Some(scope), now);
            }
            return;
        }
        ScopedEvent::Result(result) => {
            let last = record.entries.iter().rfind(|entry| entry.scope.as_ref().is_some_and(|known| known.id == scope.id));
            let shown = last.is_some_and(|entry| entry.kind == EntryKind::Text && entry.text.as_ref() == Some(&result.text));
            if !result.text.is_empty() && !shown {
                record.touch(now);
                record_public(record, Public::Text(&TextEvent { text: result.text.clone(), ..TextEvent::default() }), Some(scope), now);
            }
            return;
        }
        ScopedEvent::AssistantText(text) => Public::Text(text),
        ScopedEvent::Thinking(text) => Public::Thinking(text),
        ScopedEvent::ToolUse(tool) => Public::ToolUse(tool),
        ScopedEvent::PermissionRequest(tool) => Public::Permission(tool),
        ScopedEvent::ToolProgress(progress) => Public::Progress(progress),
        ScopedEvent::ToolResult(result) => Public::Result(result),
    };
    record.touch(now);
    record_public(record, public, Some(scope), now);
}

fn record_retry(record: &mut RunRecord, status: &str, attempt: u32, reason: &str, delay_ms: u64, now: i64) {
    let call_id = format!("engine-retry-{attempt}");
    let previous = record.find(|entry| entry.scope.is_none() && entry.name.as_deref() == Some("engine_retry") && entry.call_id.as_ref() == Some(&call_id));
    if previous.as_ref().is_some_and(|known| !is_open(known.entry.status)) {
        return;
    }
    if status == "waiting" {
        // A confirmed failed foreground attempt cannot leave old tools
        // spinning. Preserve uncertain outcomes; a later actual receipt can
        // still fill them.
        record.end_all(
            now,
            |entry| entry.scope.is_none() && is_open(entry.status),
            |entry| {
                if entry.name.as_deref() == Some("engine_retry") { EntryStatus::Error } else { EntryStatus::Unknown }
            },
        );
    }
    let status = match status {
        "waiting" => EntryStatus::Waiting,
        "retrying" => EntryStatus::Running,
        "resumed" => EntryStatus::Done,
        "cancelled" => EntryStatus::Stopped,
        _ => EntryStatus::Error,
    };
    let base = previous.as_ref().map_or_else(|| record.new_entry(EntryKind::Text, status, now), |known| (*known.entry).clone());
    let entry = RunEntry {
        kind: EntryKind::Text,
        name: Some("engine_retry".to_owned()),
        call_id: Some(call_id),
        status,
        input: Some(stringify_pretty(&obj! { "reason": reason, "attempt": attempt, "delayMs": delay_ms })),
        ended_at: if is_open(status) { base.ended_at } else { Some(now as f64) },
        revision: record.revision,
        ..base
    };
    record.update(entry, previous.as_ref());
    record.phase = if is_open(status) { RunPhase::Working } else { RunPhase::Thinking };
}

fn record_wait(record: &mut RunRecord, name: &str, status: &str, engine: Option<&str>, now: i64) {
    let previous = record.find_last(|entry| entry.scope.is_none() && entry.name.as_deref() == Some(name) && entry.status == EntryStatus::Waiting);
    if status == "started" {
        if previous.is_none() {
            let engine = engine.filter(|engine| !engine.is_empty());
            let entry = RunEntry {
                name: Some(name.to_owned()),
                input: engine.map(|engine| stringify_pretty(&obj! { "engine": engine })),
                ..record.new_entry(EntryKind::Text, EntryStatus::Waiting, now)
            };
            record.update(entry, None);
        }
        record.phase = RunPhase::Working;
    } else if let Some(known) = previous {
        let status = if status == "cancelled" { EntryStatus::Stopped } else { EntryStatus::Done };
        record.update(RunEntry { revision: record.revision, status, ended_at: Some(now as f64), ..(*known.entry).clone() }, Some(&known));
        record.phase = RunPhase::Thinking;
    }
}

fn record_compaction(record: &mut RunRecord, name: &str, id: &str, status: &str, duration_ms: Option<f64>, now: i64) {
    let previous = record
        .find(|entry| entry.scope.is_none() && entry.kind == EntryKind::Text && entry.name.as_deref() == Some(name) && entry.call_id.as_deref() == Some(id));
    // Duplicate/delayed starts cannot reopen a settled maintenance operation.
    if let Some(known) = &previous
        && known.entry.status != EntryStatus::Running
        && !(known.entry.status == EntryStatus::Unknown && status != "started")
    {
        return;
    }
    let was_running = previous.as_ref().is_some_and(|known| known.entry.status == EntryStatus::Running);
    let status = match status {
        "started" => EntryStatus::Running,
        "completed" => EntryStatus::Done,
        "unknown" => EntryStatus::Unknown,
        "skipped" => EntryStatus::Stopped,
        _ => EntryStatus::Error,
    };
    let base = previous.as_ref().map_or_else(|| record.new_entry(EntryKind::Text, status, now), |known| (*known.entry).clone());
    let entry = RunEntry {
        kind: EntryKind::Text,
        name: Some(name.to_owned()),
        call_id: Some(short(id)),
        status,
        ended_at: if status == EntryStatus::Running || previous.is_none() { base.ended_at } else { Some(now as f64) },
        duration_ms: duration(duration_ms).or(base.duration_ms),
        revision: record.revision,
        ..base
    };
    record.update(entry, previous.as_ref());
    // Completion-only/late receipts must not replace an already active answer.
    if status == EntryStatus::Running {
        record.phase = RunPhase::Working;
    } else if was_running {
        record.phase = RunPhase::Thinking;
    }
}

fn duration(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && *value >= 0.0)
}

fn record_background_task(
    record: &mut RunRecord,
    name: &str,
    origin: Option<tb_engine_api::Origin>,
    task_id: &str,
    text: Option<&String>,
    status: Option<&str>,
    now: i64,
) {
    if origin == Some(tb_engine_api::Origin::Unattributed) {
        return;
    }
    // A lifecycle receipt is evidence, not another tool or a turn completion.
    // Reuse the v1 narrative kind so old clients can still read the journal.
    let call_id = short(task_id);
    let known = |entry: &RunEntry| {
        entry.scope.is_none() && entry.kind == EntryKind::Text && entry.name.as_deref() == Some(name) && entry.call_id.as_ref() == Some(&call_id)
    };
    if record.entries.iter().any(|entry| known(entry)) {
        return;
    }
    let entry = RunEntry {
        name: Some(name.to_owned()),
        call_id: Some(call_id),
        text: text.cloned(),
        input: Some(stringify_pretty(&obj! { "status" ?: status })),
        ..record.new_entry(EntryKind::Text, EntryStatus::Done, now)
    };
    record.update(entry, None);
}

fn record_public(record: &mut RunRecord, event: Public, scope: Option<&RunScope>, now: i64) {
    let scope_id = scope.map(|scope| scope.id.as_str());
    let same_scope = |entry: &RunEntry| entry.scope.as_ref().map(|scope| scope.id.as_str()) == scope_id;
    let with_id = |kind: EntryKind, id: &Option<String>| {
        let id = id.clone().filter(|id| !id.is_empty());
        move |entry: &RunEntry| entry.kind == kind && id.is_some() && entry.call_id == id
    };
    let resumed = !matches!(event, Public::Progress(_) | Public::Result(_));
    if resumed {
        // Real resumed output/action ends a missing-receipt spinner without
        // claiming success. Late explicit receipts can still resolve this
        // unknown entry.
        let spinning =
            |entry: &RunEntry| entry.status == EntryStatus::Running && is_context_maintenance(entry.kind, entry.name.as_deref()) && same_scope(entry);
        record.end_all(now, spinning, |_| EntryStatus::Unknown);
    }
    match event {
        Public::Text(text) | Public::Thinking(text) => {
            let thinking = matches!(event, Public::Thinking(_));
            let kind = if thinking { EntryKind::Thinking } else { EntryKind::Text };
            record.phase = if thinking { RunPhase::Thinking } else { RunPhase::Answering };
            let last =
                record.find_last(same_scope).filter(|last| last.entry.kind == kind && last.entry.name.as_ref().is_none_or(String::is_empty) && text.delta);
            match last {
                Some(last) => {
                    let mut entry = RunEntry { revision: record.revision, ..(*last.entry).clone() };
                    append(entry.text.get_or_insert_default(), "", &text.text, last.entry.truncated, TEXT_LIMIT, thinking);
                    record.update(entry, Some(&last));
                }
                None => {
                    let entry = RunEntry { text: Some(text.text.clone()), scope: scope.cloned(), ..record.new_entry(kind, EntryStatus::Done, now) };
                    record.update(entry, None);
                }
            }
        }
        Public::ToolUse(tool) | Public::Permission(tool) => {
            if run_tool_action(&tool.tool_name, None) == ToolAction::Plan {
                let is_plan = with_id(EntryKind::Plan, &tool.tool_use_id);
                let previous = record.find(|entry| same_scope(entry) && is_plan(entry));
                let base = previous.as_ref().map_or_else(
                    || RunEntry { scope: scope.cloned(), ..record.new_entry(EntryKind::Plan, EntryStatus::Done, now) },
                    |known| (*known.entry).clone(),
                );
                let entry = RunEntry {
                    kind: EntryKind::Plan,
                    status: EntryStatus::Done,
                    name: Some(short(&tool.tool_name)),
                    call_id: tool.tool_use_id.as_deref().map(short),
                    input: Some(serialize_run_plan_input(tool.tool_input.as_ref(), MAX_RUN_PLAN_INPUT_CHARS)),
                    revision: record.revision,
                    ..base
                };
                record.update(entry, previous.as_ref());
                return;
            }
            let waiting = matches!(event, Public::Permission(_));
            record.phase = match waiting {
                true if is_question_tool(&tool.tool_name) => RunPhase::WaitingAnswer,
                true => RunPhase::WaitingApproval,
                false => RunPhase::Working,
            };
            let is_tool = with_id(EntryKind::Tool, &tool.tool_use_id);
            let previous = record.find(|entry| same_scope(entry) && is_tool(entry));
            let settled = previous.as_ref().map(|known| known.entry.status).filter(|status| !is_open(*status));
            if settled.is_some() {
                record.phase = RunPhase::Working;
            }
            let base = previous.as_ref().map_or_else(
                || RunEntry { scope: scope.cloned(), ..record.new_entry(EntryKind::Tool, EntryStatus::Running, now) },
                |known| (*known.entry).clone(),
            );
            let call_id = tool.tool_use_id.as_deref().filter(|id| !id.is_empty()).map(short);
            let entry = RunEntry {
                // Duplicate start events cannot reopen an already completed call.
                status: settled.unwrap_or(if waiting { EntryStatus::Waiting } else { EntryStatus::Running }),
                name: Some(short(&tool.tool_name)),
                call_id: call_id.or(base.call_id),
                input: tool.tool_input.as_ref().map(stringify_pretty).or(base.input),
                revision: record.revision,
                ..base
            };
            record.update(entry, previous.as_ref());
        }
        Public::Progress(progress) => {
            let id = &progress.tool_use_id;
            let matches = |entry: &RunEntry| if id.is_empty() { is_open(entry.status) } else { entry.call_id.as_ref() == Some(id) };
            let candidate = record.sole_tool(|entry| same_scope(entry) && matches(entry));
            record.phase = match candidate {
                Some(known) if !is_open(known.entry.status) => return,
                Some(known) => {
                    let mut entry = RunEntry { revision: record.revision, status: EntryStatus::Running, ..(*known.entry).clone() };
                    let delegate = run_tool_action(entry.name.as_deref().unwrap_or(""), None) == ToolAction::Delegate;
                    let (target, limit) = if delegate { (&mut entry.text, TEXT_LIMIT) } else { (&mut entry.output, OUTPUT_LIMIT) };
                    let target = target.get_or_insert_default();
                    let joiner = if !progress.delta && !target.is_empty() { "\n\n" } else { "" };
                    append(target, joiner, &progress.text, known.entry.truncated, limit, false);
                    record.update(entry, Some(&known));
                    RunPhase::Working
                }
                None => RunPhase::Working,
            };
        }
        Public::Result(result) => {
            let status = if result.is_error == Some(true) { EntryStatus::Error } else { EntryStatus::Done };
            let id = result.tool_use_id.clone().filter(|id| !id.is_empty());
            let is_plan = with_id(EntryKind::Plan, &id);
            if let Some(plan) = record.find(|entry| same_scope(entry) && is_plan(entry)) {
                let entry = RunEntry { revision: record.revision, status, output: result.output.clone(), ended_at: Some(now as f64), ..(*plan.entry).clone() };
                record.update(entry, Some(&plan));
                return;
            }
            if result.tool_name.as_deref().is_some_and(|name| run_tool_action(name, None) == ToolAction::Plan) {
                return;
            }
            let name = result.tool_name.as_ref().filter(|name| !name.is_empty());
            let previous = record.sole_tool(|entry| {
                same_scope(entry)
                    && match &id {
                        Some(id) => entry.call_id.as_ref() == Some(id),
                        None => is_open(entry.status) && name.is_none_or(|name| entry.name.as_ref() == Some(name)),
                    }
            });
            let base = previous.as_ref().map_or_else(
                || RunEntry {
                    scope: scope.cloned(),
                    name: result.tool_name.as_deref().map(short),
                    call_id: result.tool_use_id.as_deref().map(short),
                    ..record.new_entry(EntryKind::Tool, status, now)
                },
                |known| (*known.entry).clone(),
            );
            let safe = |code: &i64| code.unsigned_abs() < 1 << 53;
            let sources = result
                .sources
                .as_ref()
                .map(|sources| sources.iter().map(|source| RunSource { url: source.url.clone(), title: source.title.clone() }).collect());
            let entry = RunEntry {
                status,
                revision: record.revision,
                output: result.output.clone().or(base.output),
                ended_at: Some(now as f64),
                exit_code: result.exit_code.filter(safe).or(base.exit_code),
                duration_ms: duration(result.duration_ms).or(base.duration_ms),
                truncated: result.truncated.then_some(true).or(base.truncated),
                changes: result.changes.clone().or(base.changes),
                sources: sources.or(base.sources),
                ..base
            };
            record.update(entry, previous.as_ref());
            record.phase = RunPhase::Working;
        }
    }
}

/// Adds to a text that `bound` then cuts to `limit`. In JavaScript a text cut
/// inside a character has exactly `limit` units and takes nothing more; here
/// the half character is gone, so the missing unit must not be filled.
fn append(target: &mut String, joiner: &str, text: &str, truncated: Option<bool>, limit: usize, tail: bool) {
    if !tail && truncated == Some(true) && target.len() + 1 >= limit && len16(target) + 1 >= limit {
        return;
    }
    target.push_str(joiner);
    target.push_str(text);
}

impl RunRecord {
    /// The one tool entry that matches; none if several do.
    fn sole_tool(&self, test: impl Fn(&RunEntry) -> bool) -> Option<Known> {
        let mut matches = self.entries.iter().enumerate().filter(|(_, entry)| entry.kind == EntryKind::Tool && test(entry)).map(|(index, _)| index);
        let first = matches.next()?;
        matches.next().is_none().then(|| self.known(first))
    }
}

/// The question was answered or withdrawn, and its card closes before the
/// engine's own receipt arrives. Returns the calls that asked.
pub fn settle_run_questions(record: &mut RunRecord) -> HashSet<String> {
    let root = record.root_scope_id.clone();
    let asks = |entry: &RunEntry| {
        let is_root = entry.scope.as_ref().map(|scope| &scope.id) == root.as_ref();
        is_root && entry.kind == EntryKind::Tool && is_open(entry.status) && entry.name.as_deref().is_some_and(is_question_tool)
    };
    let calls: Vec<_> = record.entries.iter().filter(|entry| asks(entry)).map(|entry| entry.call_id.clone()).collect();
    if !calls.is_empty() {
        let now = time::now_ms();
        record.touch(now);
        record.end_all(now, asks, |_| EntryStatus::Done);
    }
    calls.into_iter().flatten().collect()
}

/// The state of the run for its card. The first summary with a final status
/// ends the run.
pub fn summarize_run(record: &mut RunRecord, status: RunStatus) -> RunSummary {
    let phase = match status {
        RunStatus::Running => record.phase,
        RunStatus::Done => RunPhase::Done,
        RunStatus::Interrupted => RunPhase::Stopped,
        RunStatus::RuntimeLimit | RunStatus::IdleTimeout => RunPhase::Interrupted,
        RunStatus::Delivering if record.phase == RunPhase::Stopping => RunPhase::Stopping,
        RunStatus::Delivering => RunPhase::Delivering,
        RunStatus::Partial => RunPhase::Partial,
        RunStatus::Error | RunStatus::DeliveryError => RunPhase::Error,
    };
    if !matches!(status, RunStatus::Running | RunStatus::Delivering) && record.ended_at.is_none_or(|at| at == 0) {
        let now = time::now_ms();
        record.ended_at = Some(now);
        record.touch(now);
        let ended = if status == RunStatus::Interrupted { EntryStatus::Stopped } else { EntryStatus::Unknown };
        record.end_all(now, |entry| is_open(entry.status), |_| ended);
    }
    let root = record.root_scope_id.as_deref();
    let in_root = |entry: &RunEntry| entry.scope.as_ref().map(|scope| scope.id.as_str()) == root;
    let (mut count, mut completed, mut failed) = (0, 0, 0);
    for entry in record.entries.iter().filter(|entry| entry.kind == EntryKind::Tool && in_root(entry)) {
        count += 1;
        completed += i64::from(entry.status == EntryStatus::Done);
        failed += i64::from(entry.status == EntryStatus::Error);
    }
    let shows_activity = |entry: &RunEntry| {
        let name = entry.name.as_deref();
        let wait = matches!(name, Some("background_review_wait" | "native_input_wait" | "engine_retry"));
        entry.kind == EntryKind::Tool || is_context_maintenance(entry.kind, name) || entry.kind == EntryKind::Text && wait
    };
    let active = record.entries.iter().rfind(|entry| is_open(entry.status) && in_root(entry) && shows_activity(entry));
    let current = active.map(|active| RunEntry {
        name: active.name.clone(),
        // Summary carries no raw command, output or thought transcript.
        input: current_labels(active),
        ..RunEntry::new(active.seq, active.revision, active.kind, active.status, active.at)
    });
    RunSummary {
        version: 1,
        id: record.id.clone(),
        revision: record.revision,
        phase,
        started_at: record.started_at as f64,
        updated_at: record.updated_at as f64,
        ended_at: record.ended_at.map(|at| at as f64),
        count,
        completed,
        failed,
        current,
        truncated: record.truncated,
        model: record.model.clone(),
        effort: record.effort.clone(),
        details_unavailable: None,
    }
}

/// Only semantic labels belong in the summary; raw commands remain on demand.
/// A truncated input has no reliable semantic label, nor has `null`.
fn current_labels(active: &RunEntry) -> Option<String> {
    let raw = tb_js::json::parse(active.input.as_deref().unwrap_or("{}")).ok().filter(|raw| !raw.is_null())?;
    let name = active.name.as_deref();
    let mut labels = Map::new();
    for (key, text) in run_tool_labels(&raw, name) {
        labels.insert(key.to_owned(), head16(&text, 160).into());
    }
    if name == Some("engine_retry") {
        if let Some(reason) = raw.str_prop("reason").filter(|reason| matches!(*reason, "capacity" | "connection" | "rate-limit")) {
            labels.insert("reason".to_owned(), reason.into());
        }
        for key in ["attempt", "delayMs"] {
            if raw.f64_prop(key).is_some_and(|number| number >= 0.0) {
                labels.insert(key.to_owned(), json!(raw.prop(key)));
            }
        }
    }
    if matches!(name, Some("background_review_wait" | "native_input_wait")) && raw.str_prop("engine") == Some("kimi") {
        labels.insert("engine".to_owned(), "kimi".into());
    }
    if let Some([action]) = raw.arr_prop("commandActions").map(Vec::as_slice)
        && matches!(action.str_prop("type"), Some("read" | "search" | "listFiles"))
    {
        let parts = ["type", "path", "name", "query"].into_iter();
        let parts: Map<String, Value> = parts.filter_map(|key| Some((key.to_owned(), head16(action.str_prop(key)?, 160).into()))).collect();
        labels.insert("commandActions".to_owned(), vec![Value::Object(parts)].into());
    }
    Some(stringify(&labels))
}

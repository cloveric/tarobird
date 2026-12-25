//! The multiplexed stream of an authenticated harness, and the requests it
//! answers differently.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use indexmap::{IndexMap, IndexSet};
use tb_js::abort::unless_aborted;
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, Deferred, JsError, Map, Res, Value, bail, json, obj, path};

use super::frames::{RemoteMessage, Values, finite_number, parse_remote_projection, remote_message, required_string, rpc_error};
use super::{Client, Generation, HistoryPage, HistoryProjections, Payload, Projections, Receipt, ServerRequest, Target};
use crate::deepseek_assistant_stream::DeepSeekAssistantStream;

const MAX_FOLLOWED_RECORDS: usize = 5_000;
const MAX_CANCELLED_STREAMS: usize = 1_024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FollowAddress {
    Session { session_id: String },
    Subagent { parent_session_id: String, child_session_id: String, mode: &'static str },
}

impl FollowAddress {
    fn session(session_id: &str) -> Self {
        Self::Session { session_id: session_id.to_owned() }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Session { session_id } => json!({ "kind": "session", "sessionId": session_id }),
            Self::Subagent { parent_session_id, child_session_id, mode } => {
                json!({ "kind": "subagent", "parentSessionId": parent_session_id, "childSessionId": child_session_id, "mode": mode })
            }
        }
    }

    fn parent(&self) -> Option<&str> {
        match self {
            Self::Session { .. } => None,
            Self::Subagent { parent_session_id, .. } => Some(parent_session_id),
        }
    }
}

/// A followed session as it was when the stream opened, with every event since.
pub(super) struct FollowSnapshot {
    header: Map<String, Value>,
    cursor: f64,
    records: RefCell<VecDeque<Rc<Value>>>,
    has_more: Cell<bool>,
    projections: Projections,
}

pub(super) struct Follow {
    stream_id: String,
    address: FollowAddress,
    opened: Deferred<Rc<FollowSnapshot>>,
    snapshot: RefCell<Option<Rc<FollowSnapshot>>>,
    assistant: RefCell<DeepSeekAssistantStream>,
}

#[derive(Clone)]
enum Registration {
    Events,
    Control,
    Follow(Rc<str>),
}

pub(super) struct Remote {
    pub session_cookie: Option<String>,
    streams: RefCell<HashMap<String, Registration>>,
    cancelled_streams: RefCell<IndexSet<String>>,
    follows: RefCell<IndexMap<String, Rc<Follow>>>,
    event_client_id: RefCell<Option<String>>,
}

impl Remote {
    pub fn new(session_cookie: Option<String>) -> Self {
        Self {
            session_cookie,
            streams: RefCell::default(),
            cancelled_streams: RefCell::default(),
            follows: RefCell::default(),
            event_client_id: RefCell::default(),
        }
    }

    pub fn reject_follows(&self, error: &JsError) {
        let follows = std::mem::take(&mut *self.follows.borrow_mut());
        for follow in follows.values() {
            follow.opened.reject(error.clone());
        }
    }

    fn follow(&self, session_id: &str) -> Option<Rc<Follow>> {
        self.follows.borrow().get(session_id).cloned()
    }
}

/// A question of the harness that waits for an answer.
pub(super) struct Waterfall {
    client_id: String,
    event_id: String,
    is_approval: bool,
}

pub(super) enum Outcome {
    Result(Value),
    Rejected(Value),
}

fn array_or_empty(record: &mut Value, key: &str) -> Value {
    match record.as_object_mut().and_then(|record| record.shift_remove(key)) {
        Some(Value::Array(items)) => Value::Array(items),
        _ => json!([]),
    }
}

/// `recordValue(value) ?? {}`
fn record_or_empty(value: Value) -> Value {
    if value.is_object() { value } else { json!({}) }
}

/// `{ type: kind, ...rest }` in the order the original spells the fields.
fn payload(fields: Value) -> Payload {
    Payload::Other(Rc::new(fields))
}

impl Client {
    pub(super) async fn request_remote(&self, method: &str, input: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        let input = record_or_empty(input);
        match method {
            "session.create" | "session.resume" => return self.open_session(method, input, signal).await,
            "session.models" => return self.session_models(&input, signal).await,
            "session.followSubagent" => {
                let parent_session_id = required_string(input.prop("parentSessionId"), "session.followSubagent parentSessionId")?;
                let child_session_id = required_string(input.prop("childSessionId"), "session.followSubagent childSessionId")?;
                let mode = match input.str_prop("mode") {
                    Some("continuable") => "continuable",
                    Some("one-shot") => "one-shot",
                    _ => "unknown",
                };
                let address = FollowAddress::Subagent { parent_session_id, child_session_id: child_session_id.clone(), mode };
                let follow = self.ensure_follow(&child_session_id, signal, address).await?;
                let events = follow.records.borrow().len();
                return Ok(json!({ "sessionId": child_session_id, "events": events }));
            }
            "host.describe" => {
                let mut catalog = self.read_model_catalog(signal).await?;
                return Ok(record_or_empty(catalog.as_object_mut().and_then(|catalog| catalog.shift_remove("default")).unwrap_or_default()));
            }
            _ => {}
        }

        let mut endpoint = method.replacen('.', "/", 1);
        let args = match method {
            // `{ sessionId, atSeq? }` -> `{ sessionId }` of a new, independent session. Nothing here repeats it.
            "session.selectModel" | "session.cancel" | "job.kill" | "session.fork" => json!({ "request": input }),
            "session.prompt" => {
                let mut request = Map::from_iter([("requestId".to_owned(), Value::from(tb_js::hash::uuid()))]);
                if let Value::Object(input) = input {
                    request.extend(input);
                }
                json!({ "request": request })
            }
            "session.list" => json!({ "_request": input }),
            "commands/execute" => record_or_empty(input.prop("args").cloned().unwrap_or_default()),
            "settings.describe" => json!({}),
            "goal.create" => {
                endpoint = "goals/create".to_owned();
                let session_id = required_string(input.prop("sessionId"), "goal.create sessionId")?;
                let request = obj! { "objective" ?: input.prop("objective").cloned(), "maxGoalRounds" ?: input.prop("maxGoalRounds").cloned() };
                json!({ "agentId": session_id, "request": request })
            }
            "goal.clear" | "goal.pause" | "goal.resume" => {
                endpoint = format!("goals/{}", &method["goal.".len()..]);
                let session_id = required_string(input.prop("sessionId"), &format!("{method} sessionId"))?;
                obj! { "agentId": session_id, "ref" ?: input.prop("ref").cloned() }
            }
            _ => input,
        };

        let value = self.invoke_remote(&endpoint, args, signal).await?;
        Ok(match method {
            "goal.clear" => json!({ "cleared": true, "ref": value }),
            "goal.pause" | "goal.resume" => {
                let mut result = record_or_empty(value);
                let goal = result.str_prop("id").zip(result.prop("revision").filter(|revision| revision.is_number()));
                if let Some(goal) = goal.map(|(id, revision)| json!({ "id": id, "revision": revision })) {
                    result["ref"] = goal;
                }
                result
            }
            _ => value,
        })
    }

    async fn open_session(&self, method: &str, input: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        // 0.2.1 only reuses a named *blank* session in create. Calling it for a
        // persisted conversation mints a different identity. Resume by following
        // the exact existing session; the subsequent permission/model commands
        // activate its agent. Never turn a failed lookup into a new conversation.
        let session_id = required_string(input.prop("sessionId"), "session.create sessionId")?;
        let catalog = self.invoke_remote("session/list", json!({ "_request": {} }), signal).await?;
        let Some(items) = catalog.arr_prop("items") else { bail!("DeepSeek Harness session/list returned no items") };
        let wanted_cwd = input.prop("cwd").cloned();
        if !items.iter().any(|item| item.str_prop("sessionId") == Some(&session_id)) {
            if method == "session.resume" {
                bail!("DeepSeek Harness cannot resume a missing session");
            }
            let created = self.invoke_remote("session/create", json!({ "request": input }), signal).await?;
            if created.str_prop("sessionId") != Some(&session_id) {
                bail!("DeepSeek Harness changed the requested session identity");
            }
        }
        let follow = self.ensure_follow(&session_id, signal, FollowAddress::session(&session_id)).await?;
        if follow.header.get("id").and_then(Value::as_str) != Some(&session_id) {
            bail!("DeepSeek Harness returned a different session identity");
        }
        let cwd = required_string(follow.header.get("cwd"), "session header cwd")?;
        if path::resolve(&[&cwd]) != path::resolve(&[&required_string(wanted_cwd.as_ref(), "session.create cwd")?]) {
            bail!("DeepSeek Harness session belongs to a different workspace");
        }
        Ok(json!({ "sessionId": session_id }))
    }

    async fn session_models(&self, input: &Value, signal: Option<&AbortSignal>) -> Res<Value> {
        let session_id = required_string(input.prop("sessionId"), "session.models sessionId")?;
        self.ensure_follow(&session_id, signal, FollowAddress::session(&session_id)).await?;
        let mut catalog = record_or_empty(self.read_model_catalog(signal).await?);
        let selection = self.projections.borrow().get(&session_id).and_then(|projections| projections.values.get("modelSelection").cloned());
        let selected = |key: &str| selection.as_ref().and_then(|selection| selection.prop(key)).filter(|value| value.is_object()).cloned();
        let default = || catalog.prop("default").filter(|value| value.is_object()).cloned();
        let Some(current) = selected("next").or_else(|| selected("lastUsed")).or_else(default) else {
            bail!("DeepSeek Harness model catalog returned no default model");
        };
        let provider = required_string(current.prop("provider"), "model provider")?;
        let routable = catalog.arr_prop("routableProviders").into_iter().flatten().any(|known| known.as_str() == Some(&provider));
        let (groups, failures) = (array_or_empty(&mut catalog, "groups"), array_or_empty(&mut catalog, "failures"));
        Ok(json!({ "current": current, "routable": routable, "groups": groups, "failures": failures }))
    }

    pub(super) async fn respond_remote(&self, rpc_id: &str, outcome: Outcome, signal: Option<&AbortSignal>) -> Res<Receipt> {
        let pending = self.waterfalls.borrow().get(rpc_id).map(|pending| (pending.client_id.clone(), pending.event_id.clone(), pending.is_approval));
        let Some((client_id, event_id, is_approval)) = pending else {
            return Ok(Receipt { accepted: false, reason: Some("not-pending".to_owned()) });
        };
        let outcome = match outcome {
            Outcome::Rejected(error) => json!({ "kind": "rejected", "error": error }),
            Outcome::Result(value) => {
                let answer = value.prop(if is_approval { "outcome" } else { "answer" }).cloned();
                obj! { "kind": "result", "value" ?: answer }
            }
        };
        self.invoke_remote("$events/result", json!({ "clientId": client_id, "eventId": event_id, "outcome": outcome }), signal).await?;
        self.waterfalls.borrow_mut().remove(rpc_id);
        Ok(Receipt::accepted())
    }

    pub(super) async fn read_remote_history(&self, input: &Value, signal: Option<&AbortSignal>) -> Res<HistoryPage> {
        let session_id = required_string(input.prop("sessionId"), "session.history sessionId")?;
        let follow = self.ensure_follow(&session_id, signal, FollowAddress::session(&session_id)).await?;
        let max_messages = input.prop("maxMessages").filter(|count| count.is_number()).cloned().unwrap_or_else(|| json!(50));
        let page = match input.prop("beforeSeq").filter(|seq| seq.is_number()) {
            None => None,
            Some(before_seq) => {
                let cursor: Value = if follow.cursor.fract() == 0.0 { json!(follow.cursor as i64) } else { json!(follow.cursor) };
                let request = json!({
                    "address": FollowAddress::session(&session_id).to_value(), "throughSeq": cursor,
                    "beforeSeq": before_seq, "maxMessages": max_messages,
                });
                Some(self.invoke_remote("session/page", json!({ "request": request }), signal).await?)
            }
        };
        let current = self.projections.borrow().get(&session_id).cloned();
        let projections = current.unwrap_or_else(|| follow.projections.clone());
        let projections = Some(HistoryProjections { as_of_seq: Some(projections.as_of_seq), values: projections.values });
        Ok(match page {
            None => HistoryPage { events: follow.records.borrow().iter().cloned().collect(), has_more: follow.has_more.get(), projections },
            Some(mut page) => {
                let events = match array_or_empty(&mut page, "records") {
                    Value::Array(records) => records.into_iter().map(Rc::new).collect(),
                    _ => Vec::new(),
                };
                HistoryPage { events, has_more: page.bool_prop("hasMore") == Some(true), projections }
            }
        })
    }

    /// The socket is open: start the streams, those of the previous generation
    /// included.
    pub(super) fn open_remote_streams(&self, id: u64) {
        let Some(generation) = self.generation() else { return };
        let Some(remote) = &generation.remote else { return };
        let opened = self
            .open_stream(&generation, remote, Registration::Events, "$events", json!({ "args": {} }))
            .and_then(|_| self.open_stream(&generation, remote, Registration::Control, "session/control", json!({ "args": {} })))
            .and_then(|_| {
                let followed: Vec<_> = self.followed.borrow().iter().map(|(session_id, address)| (session_id.clone(), address.clone())).collect();
                followed.into_iter().try_for_each(|(session_id, address)| self.open_follow(&generation, remote, &session_id, address).map(drop))
            });
        if let Err(error) = opened {
            self.failed(id, error);
        }
    }

    fn open_stream(&self, generation: &Generation, remote: &Remote, registration: Registration, endpoint: &str, payload: Value) -> Res<String> {
        if !generation.mux.is_open() {
            bail!("DeepSeek Harness remote mux is not open for {endpoint}");
        }
        let stream_id = tb_js::hash::uuid();
        remote.streams.borrow_mut().insert(stream_id.clone(), registration);
        generation.mux.send(json::stringify(&json!({ "type": "open", "streamId": stream_id, "endpoint": endpoint, "payload": payload })));
        Ok(stream_id)
    }

    fn open_follow(&self, generation: &Generation, remote: &Remote, session_id: &str, address: FollowAddress) -> Res<Rc<Follow>> {
        if let Some(existing) = remote.follow(session_id) {
            return Ok(existing);
        }
        let request = json!({ "args": { "request": { "address": address.to_value(), "maxMessages": 50, "assistantStream": true } } });
        let stream_id = self.open_stream(generation, remote, Registration::Follow(session_id.into()), "session/follow", request)?;
        let follow = Rc::new(Follow { stream_id, address, opened: Deferred::new(), snapshot: RefCell::default(), assistant: RefCell::default() });
        remote.follows.borrow_mut().insert(session_id.to_owned(), follow.clone());
        Ok(follow)
    }

    async fn ensure_follow(&self, session_id: &str, signal: Option<&AbortSignal>, address: FollowAddress) -> Res<Rc<FollowSnapshot>> {
        let opened = {
            let generation = self.generation();
            let Some((generation, remote)) = generation.as_ref().and_then(|generation| Some((generation, generation.remote.as_ref()?))) else {
                bail!("DeepSeek Harness remote event stream is not connected");
            };
            let follow = match remote.follow(session_id) {
                Some(follow) => follow,
                None => self.open_follow(generation, remote, session_id, address.clone())?,
            };
            follow.opened.promise()
        };
        self.followed.borrow_mut().insert(session_id.to_owned(), address);
        unless_aborted(signal, opened).await
    }

    fn cancel_stream(&self, generation: &Generation, remote: &Remote, stream_id: &str) {
        remote.streams.borrow_mut().remove(stream_id);
        let mut cancelled = remote.cancelled_streams.borrow_mut();
        cancelled.insert(stream_id.to_owned());
        if cancelled.len() > MAX_CANCELLED_STREAMS {
            cancelled.shift_remove_index(0);
        }
        // Best effort while the socket is closing.
        generation.mux.send(json::stringify(&json!({ "type": "cancel", "streamId": stream_id })));
    }

    /// Forgets a followed session and closes its stream.
    fn release_follow(&self, session_id: &str, reason: String) {
        self.followed.borrow_mut().shift_remove(session_id);
        self.projections.borrow_mut().remove(session_id);
        let Some(generation) = self.generation() else { return };
        let Some(remote) = &generation.remote else { return };
        let follow = remote.follows.borrow_mut().shift_remove(session_id);
        if let Some(follow) = follow {
            self.cancel_stream(&generation, remote, &follow.stream_id);
            follow.opened.reject(JsError::new(reason));
        }
    }

    pub(super) fn unfollow(&self, session_id: &str) {
        self.release_follow(session_id, format!("DeepSeek Harness follow stream for {session_id} was closed"));
    }

    pub(super) fn remote_frame(&self, id: u64, raw: &str) -> Res {
        let (stream_id, message) = remote_message(json::parse(raw)?)?;
        let Some(generation) = self.generation().filter(|generation| generation.id == id) else { return Ok(()) };
        let Some(remote) = &generation.remote else { return Ok(()) };
        let registration = remote.streams.borrow().get(&stream_id).cloned();
        let Some(registration) = registration else {
            let mut cancelled = remote.cancelled_streams.borrow_mut();
            if !cancelled.contains(&stream_id) {
                bail!("DeepSeek Harness returned an unknown remote stream id: {stream_id}");
            }
            if !matches!(message, RemoteMessage::Item(_)) {
                cancelled.shift_remove(&stream_id);
            }
            return Ok(());
        };
        let (error, code) = match message {
            RemoteMessage::Item(value) => {
                return match registration {
                    Registration::Events => self.event_item(id, remote, value),
                    Registration::Control => self.control_item(id, value),
                    Registration::Follow(session_id) => self.follow_item(id, remote, &session_id, value),
                };
            }
            RemoteMessage::Error { code, message, details } => (rpc_error(&code, &message, details, None), Some(code)),
            RemoteMessage::End => {
                let kind = match registration {
                    Registration::Events => "events",
                    Registration::Control => "control",
                    Registration::Follow(_) => "follow",
                };
                (JsError::new(format!("DeepSeek Harness {kind} stream ended")), None)
            }
        };
        let Registration::Follow(session_id) = registration else {
            self.failed(id, error);
            return Ok(());
        };
        let dropped = remote.follows.borrow_mut().shift_remove(&*session_id);
        let is_subagent = dropped.as_ref().is_some_and(|follow| follow.address.parent().is_some());
        if let Some(follow) = dropped {
            remote.streams.borrow_mut().remove(&follow.stream_id);
            self.followed.borrow_mut().shift_remove(&*session_id);
            follow.opened.reject(error.clone());
        }
        if !is_subagent {
            self.deliver_synthetic(
                id,
                Target::Host,
                payload(obj! {
                    "type": "host/agent-error", "sessionId": &*session_id, "message": error.message(), "source": "reply-stream",
                    "status": if code.is_none() { "ended" } else { "error" }, "code" ?: code,
                }),
            );
        }
        Ok(())
    }

    fn deliver_synthetic(&self, id: u64, target: Target, payload: Payload) {
        self.deliver(id, target, ServerRequest { rpc_id: tb_js::hash::uuid().into(), payload });
    }

    fn event_item(&self, id: u64, remote: &Remote, mut item: Value) -> Res {
        match item.str_prop("type") {
            Some("ready") => {
                *remote.event_client_id.borrow_mut() = Some(required_string(item.prop("clientId"), "remote event clientId")?);
                self.ready(id);
            }
            Some("emit") => {
                let event = required_string(item.prop("event"), "remote emitted event name")?;
                let arg = |index: usize| item.arr_prop("args").and_then(|args| args.get(index));
                if event == "api-session/error" {
                    let session_id = required_string(arg(0), "api-session/error sessionId")?;
                    let message = required_string(arg(1), "api-session/error message")?;
                    self.deliver_synthetic(id, Target::Host, payload(json!({ "type": "host/agent-error", "sessionId": session_id, "message": message })));
                } else if event == "api-session/removed" {
                    let session_id = required_string(arg(0), "api-session/removed sessionId")?;
                    for removed in self.removed_tree(remote, &session_id) {
                        self.release_follow(&removed, format!("DeepSeek Harness session {removed} was removed"));
                    }
                    self.deliver_synthetic(id, Target::Host, payload(json!({ "type": "host/session-removed", "sessionId": session_id })));
                }
            }
            Some("waterfall") => {
                let event = required_string(item.prop("event"), "remote waterfall event name")?;
                let is_approval = event == "approval/request";
                if !is_approval && event != "user-questions/request" {
                    return Ok(());
                }
                let event_id = required_string(item.prop("eventId"), "remote waterfall eventId")?;
                let agent_id = required_string(item.prop("agentId"), "remote waterfall agentId")?;
                let request = item.as_object_mut().and_then(|item| item.shift_remove("request"));
                let Some(Value::Object(mut request)) = request else {
                    bail!("DeepSeek Harness {event} request is not an object");
                };
                let client_id = remote.event_client_id.borrow().clone().map(Value::from);
                let client_id = required_string(client_id.as_ref(), "remote event clientId")?;
                let pending = Waterfall { client_id, event_id: event_id.clone(), is_approval };
                if self.waterfalls.borrow_mut().insert(event_id.clone(), pending).is_some() {
                    return Ok(());
                }
                request.insert("type".into(), json!(if is_approval { "approval/requested" } else { "question/requested" }));
                request.insert("sessionId".into(), json!(agent_id));
                if is_approval {
                    request.insert("approvalId".into(), json!(event_id));
                }
                let payload = payload(Value::Object(request));
                self.deliver(id, Target::Mux, ServerRequest { rpc_id: event_id.into(), payload });
            }
            Some("cancel") => {
                let event_id = required_string(item.prop("eventId"), "remote waterfall cancellation eventId")?;
                self.waterfalls.borrow_mut().remove(&event_id);
            }
            _ => bail!("DeepSeek Harness returned an invalid remote event item"),
        }
        Ok(())
    }

    /// A removed session and, for a parent, its followed subagents.
    fn removed_tree(&self, remote: &Remote, session_id: &str) -> Vec<String> {
        let (followed, follows) = (self.followed.borrow(), remote.follows.borrow());
        let is_child = |address: &FollowAddress| address.parent().is_some();
        let mut removed = IndexSet::from([session_id.to_owned()]);
        if !followed.get(session_id).is_some_and(is_child) && !follows.get(session_id).is_some_and(|follow| is_child(&follow.address)) {
            // Removing a parent session also tears down its subagent tree; evict
            // any followed descendant subagents so they are never reopened on reconnect.
            loop {
                let before = removed.len();
                let addresses = followed.iter().chain(follows.iter().map(|(session_id, follow)| (session_id, &follow.address)));
                for (followed_id, address) in addresses {
                    if address.parent().is_some_and(|parent| removed.contains(parent)) {
                        removed.insert(followed_id.clone());
                    }
                }
                if removed.len() == before {
                    break;
                }
            }
        }
        removed.into_iter().collect()
    }

    fn deliver_jobs(&self, id: u64, session_id: &str, jobs: Value) {
        self.deliver_synthetic(id, Target::Mux, payload(json!({ "type": "session/jobs", "sessionId": session_id, "jobs": jobs })));
    }

    fn deliver_projections(&self, id: u64, session_id: &str, seq: f64, values: &Values) {
        let session_id: Rc<str> = session_id.into();
        for (key, value) in values {
            self.deliver_synthetic(id, Target::Mux, Payload::Projection { session_id: session_id.clone(), key: key.clone(), value: value.clone(), seq });
        }
    }

    fn control_item(&self, id: u64, mut item: Value) -> Res {
        match item.str_prop("type") {
            Some("baseline") => {
                let Some(baseline) = item.prop("value").filter(|value| value.is_object()) else {
                    bail!("DeepSeek Harness control baseline is missing its value");
                };
                for (session_id, rows) in baseline.obj_prop("jobs").into_iter().flatten() {
                    if !rows.is_array() {
                        bail!("DeepSeek Harness jobs baseline for {session_id} is not an array");
                    }
                    self.deliver_jobs(id, session_id, rows.clone());
                }
                for (session_id, projection) in baseline.obj_prop("projections").into_iter().flatten() {
                    let projection = parse_remote_projection(Some(projection), session_id)?;
                    self.merge_projection(session_id, &projection);
                    self.deliver_projections(id, session_id, projection.as_of_seq, &projection.values);
                }
            }
            Some("jobs") => {
                let session_id = required_string(item.prop("sessionId"), "control jobs sessionId")?;
                match item.as_object_mut().and_then(|item| item.shift_remove("jobs")) {
                    Some(jobs @ Value::Array(_)) => self.deliver_jobs(id, &session_id, jobs),
                    _ => bail!("DeepSeek Harness jobs update for {session_id} is not an array"),
                }
            }
            Some("projection") => {
                let session_id = required_string(item.prop("sessionId"), "control projection sessionId")?;
                let seq = finite_number(item.prop("seq"), "control projection sequence")?;
                // rc.5 publishes an ordered list of replacements, including nulls.
                // Retain the object map and single-key formats from earlier versions.
                let changes = match item.prop("changes") {
                    Some(Value::Array(entries)) => {
                        let mut changes = Values::new();
                        for entry in entries {
                            let key = required_string(entry.prop("key"), "control projection key")?;
                            let Some(value) = entry.prop("val") else { bail!("DeepSeek Harness control projection value is missing") };
                            changes.insert(key, Rc::new(value.clone()));
                        }
                        changes
                    }
                    Some(Value::Object(changes)) => super::values_of(changes),
                    _ => {
                        let key = required_string(item.prop("key"), "control projection key")?;
                        Values::from_iter([(key, Rc::new(item.prop("value").cloned().unwrap_or_default()))])
                    }
                };
                {
                    let mut known = self.projections.borrow_mut();
                    let prior = known.entry(session_id.clone()).or_insert_with(|| Projections { as_of_seq: seq, values: Rc::default() });
                    if seq >= prior.as_of_seq {
                        prior.as_of_seq = seq;
                        Rc::make_mut(&mut prior.values).extend(changes.iter().map(|(key, value)| (key.clone(), value.clone())));
                    }
                }
                self.deliver_projections(id, &session_id, seq, &changes);
            }
            Some("queue") => {}
            _ => bail!("DeepSeek Harness returned an invalid session control item"),
        }
        Ok(())
    }

    fn follow_item(&self, id: u64, remote: &Remote, session_id: &Rc<str>, mut item: Value) -> Res {
        let Some(follow) = remote.follow(session_id).filter(|_| item.is_object()) else {
            bail!("DeepSeek Harness returned an invalid follow item for {session_id}");
        };
        match item.str_prop("type") {
            Some("snapshot") => {
                let projections = parse_remote_projection(item.prop("projections"), session_id)?;
                let mut field = |key: &str| item.as_object_mut().and_then(|item| item.shift_remove(key));
                let (header, records, has_more) = (field("header"), field("records"), field("hasMore"));
                let (Some(Value::Object(header)), Some(Value::Array(records)), Some(Value::Bool(has_more))) = (header, records, has_more) else {
                    bail!("DeepSeek Harness returned a malformed follow snapshot for {session_id}");
                };
                let assistant = field("assistantStream");
                let snapshot = Rc::new(FollowSnapshot {
                    header,
                    cursor: finite_number(item.prop("cursor"), &format!("follow snapshot cursor for {session_id}"))?,
                    records: RefCell::new(records.into_iter().map(Rc::new).collect()),
                    has_more: Cell::new(has_more),
                    projections: projections.clone(),
                });
                *follow.snapshot.borrow_mut() = Some(snapshot.clone());
                // Replay subagent snapshot records synchronously BEFORE resolving the
                // follow promise or delivering subsequent live frames so initial child
                // steps never lose a sequence race against live events, and reconnect
                // snapshots also replay missed child events.
                if follow.address.parent().is_some() {
                    for record in snapshot.records.borrow().iter().filter(|record| record.obj_prop("event").is_some()) {
                        self.deliver_synthetic(id, Target::Mux, Payload::Event { session_id: session_id.clone(), record: record.clone() });
                    }
                }
                if let Some(assistant) = assistant {
                    let prefix = follow.assistant.borrow_mut().replace(&assistant)?;
                    if let Some(prefix) = prefix {
                        self.deliver_synthetic(id, Target::Mux, Payload::AssistantPrefix { session_id: session_id.clone(), prefix });
                    }
                }
                self.merge_projection(session_id, &projections);
                follow.opened.resolve(snapshot);
            }
            Some("event") => {
                if item.obj_prop("event").is_none() {
                    bail!("DeepSeek Harness returned a malformed live event for {session_id}");
                }
                let record = Rc::new(item);
                if let Some(snapshot) = &*follow.snapshot.borrow() {
                    let mut records = snapshot.records.borrow_mut();
                    records.push_back(record.clone());
                    if records.len() > MAX_FOLLOWED_RECORDS {
                        records.pop_front();
                        snapshot.has_more.set(true);
                    }
                }
                self.deliver_synthetic(id, Target::Mux, Payload::Event { session_id: session_id.clone(), record });
            }
            Some("assistant-stream") => {
                let frame = item.prop("frame").cloned().unwrap_or_default();
                let prefix = follow.assistant.borrow_mut().accept(&frame)?;
                if let Some(prefix) = prefix {
                    self.deliver_synthetic(id, Target::Mux, Payload::AssistantPrefix { session_id: session_id.clone(), prefix });
                }
            }
            _ => bail!("DeepSeek Harness returned an unknown follow item for {session_id}"),
        }
        Ok(())
    }

    fn merge_projection(&self, session_id: &str, projection: &Projections) {
        let mut known = self.projections.borrow_mut();
        if known.get(session_id).is_none_or(|prior| projection.as_of_seq >= prior.as_of_seq) {
            known.insert(session_id.to_owned(), projection.clone());
        }
    }
}

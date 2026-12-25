//! What a failure message can say about the process and the protocol.
use tb_js::string::{len16, slice16, tail16, trim};
use tb_js::{JsError, re, time};

use super::CodexAppServerAdapter;
use super::turn::PendingTurn;

const MAX_DIAGNOSTIC_CHARS: usize = 4_000;

#[derive(Clone)]
pub(super) struct ProtocolDiagnostic {
    pub at: i64,
    pub id: Option<u64>,
    pub method: String,
    pub thread_id: Option<String>,
    pub child_generation: u64,
    /// `ok` or `error`
    pub status: Option<&'static str>,
}

fn show(entry: Option<&ProtocolDiagnostic>) -> String {
    let Some(entry) = entry else { return "none".to_owned() };
    let mut parts = vec![time::iso(entry.at)];
    parts.extend(entry.id.map(|id| format!("id={id}")));
    parts.push(format!("method={}", entry.method));
    parts.extend(entry.thread_id.as_ref().filter(|id| !id.is_empty()).map(|id| format!("threadId={id}")));
    parts.extend(entry.status.map(|status| format!("status={status}")));
    parts.push(format!("childGeneration={}", entry.child_generation));
    parts.join(" ")
}

pub(super) fn looks_like_json_rpc_line(value: &str) -> bool {
    re!(r#"^\s*\{\s*(?:"jsonrpc"\s*:|"id"\s*:|"method"\s*:)"#, "").test(value)
}

fn append_tail(existing: &str, chunk: &str) -> String {
    let next = if existing.is_empty() { chunk.to_owned() } else { format!("{existing}\n{chunk}") };
    if next.len() > MAX_DIAGNOSTIC_CHARS { tail16(&next, MAX_DIAGNOSTIC_CHARS).to_owned() } else { next }
}

impl CodexAppServerAdapter {
    pub(super) fn append_stderr_diagnostic(&self, chunk: &str) {
        let normalized = trim(chunk);
        if normalized.is_empty() {
            return;
        }
        let mut tail = self.stderr_tail.borrow_mut();
        let separator = usize::from(!tail.is_empty());
        self.stderr_seen_chars.set(self.stderr_seen_chars.get() + len16(normalized) + separator);
        *tail = append_tail(&tail, normalized);
    }

    pub(super) fn append_stdout_diagnostic(&self, chunk: &str) {
        let normalized = trim(chunk);
        if !normalized.is_empty() {
            let mut tail = self.stdout_diagnostic_tail.borrow_mut();
            *tail = append_tail(&tail, normalized);
        }
    }

    pub(super) fn append_oversized_stdout_diagnostic(&self, value: &str) {
        let suffix = tail16(value, MAX_DIAGNOSTIC_CHARS);
        self.append_stdout_diagnostic(&format!("omitted oversized non-JSON stdout diagnostic ({} chars):\n{suffix}", len16(value)));
    }

    /// Stderr produced after the given stderr_seen_chars offset (bounded by the
    /// retained tail). Turn-scoped failures use this so stale pre-turn stderr
    /// (e.g. an old "Reconnecting... 2/5" or 401 line) is not attributed to them.
    fn stderr_tail_since(&self, offset: usize) -> String {
        let new_chars = self.stderr_seen_chars.get().saturating_sub(offset);
        let tail = self.stderr_tail.borrow();
        if new_chars == 0 { String::new() } else { slice16(&tail, -(new_chars.min(len16(&tail)) as isize), None).to_owned() }
    }

    pub(super) fn with_diagnostics(&self, message: &str, stderr_offset: Option<usize>) -> JsError {
        if message.contains("[engine diagnostics]") {
            return JsError::new(message);
        }
        let stderr_tail = match stderr_offset {
            Some(offset) => self.stderr_tail_since(offset),
            None => self.stderr_tail.borrow().clone(),
        };
        let stdout_tail = self.stdout_diagnostic_tail.borrow();
        let mut sections = Vec::new();
        if !stderr_tail.is_empty() {
            sections.push(format!("stderr:\n{stderr_tail}"));
        }
        if !stdout_tail.is_empty() {
            sections.push(format!("stdout:\n{stdout_tail}"));
        }
        if sections.is_empty() {
            return JsError::new(message);
        }
        JsError::new(format!("{message}\n\n[engine diagnostics]\n{}", sections.join("\n\n")))
    }

    pub(super) fn with_app_server_state(&self, message: &str, pending: Option<&PendingTurn>) -> String {
        if message.contains("[app-server state]") {
            return message.to_owned();
        }
        format!("{message}\n\n[app-server state]\n{}", self.render_app_server_state(pending))
    }

    fn render_app_server_state(&self, pending: Option<&PendingTurn>) -> String {
        let now = time::now_ms();
        let requests: Vec<String> = self
            .pending_requests
            .borrow()
            .iter()
            .map(|(id, request)| {
                let thread = request.thread_id.as_ref().filter(|id| !id.is_empty()).map(|id| format!(" threadId={id}")).unwrap_or_default();
                format!("id={id} method={}{thread} ageMs={}", request.method, (now - request.created_at).max(0))
            })
            .collect();
        let turn = pending.map_or_else(
            || "pending turn: none".to_owned(),
            |pending| {
                let activity = pending.last_activity.borrow();
                let last_activity = activity.as_ref().map_or_else(|| "none".to_owned(), |(at, method)| format!("{} method={method}", time::iso(*at)));
                let last_inactivity = pending.last_inactivity_at.get().map_or_else(|| "none".to_owned(), time::iso);
                format!(
                    "pending turn: threadId={} ageMs={} lastActivity={last_activity} lastInactivity={last_inactivity}",
                    pending.thread_id,
                    (now - pending.started_at).max(0)
                )
            },
        );
        [
            turn,
            format!("last request: {}", show(self.last_request.borrow().as_ref())),
            format!("last response: {}", show(self.last_response.borrow().as_ref())),
            format!("last notification: {}", show(self.last_notification.borrow().as_ref())),
            format!("last turn activity: {}", show(self.last_turn_activity.borrow().as_ref())),
            format!("pending requests: {}", if requests.is_empty() { "none".to_owned() } else { requests.join(", ") }),
        ]
        .join("\n")
    }

    pub(super) fn record_notification(&self, method: &str, thread_id: Option<&str>) {
        *self.last_notification.borrow_mut() = Some(ProtocolDiagnostic {
            at: time::now_ms(),
            id: None,
            method: method.to_owned(),
            thread_id: thread_id.map(str::to_owned),
            child_generation: self.child_generation.get(),
            status: None,
        });
    }
}

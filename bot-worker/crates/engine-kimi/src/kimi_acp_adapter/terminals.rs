//! ACP terminals: the commands Kimi asks its client to run.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use tb_engine_kit::child::Exit;
use tb_engine_kit::engine_process::spawn_engine;
use tb_engine_kit::{ChildProcess, SpawnOptions, Utf8Decoder};
use tb_js::json::ValueExt;
use tb_js::time::now_ms;
use tb_js::{Deferred, JsError, Res, Value, bail, fs, hash, json, obj, path};

use super::types::{TerminalEvidence, Turn, Worker};
use super::{Adapter, DEFAULT_ACP_TERMINAL_OUTPUT_BYTES, MAX_ACP_TERMINAL_OUTPUT_BYTES};

/// The newest output of a command, cut from the front at a character.
#[derive(Default)]
struct Output {
    chunks: VecDeque<String>,
    byte_length: usize,
    truncated: bool,
}

impl Output {
    fn append(&mut self, text: String, limit: usize) {
        if text.is_empty() {
            return;
        }
        self.byte_length += text.len();
        self.chunks.push_back(text);
        if self.byte_length > limit {
            self.truncated = true;
        }
        while self.byte_length > limit {
            let Some(first) = self.chunks.front_mut() else {
                self.byte_length = 0;
                break;
            };
            let excess = self.byte_length - limit;
            if first.len() <= excess {
                self.byte_length -= first.len();
                self.chunks.pop_front();
                continue;
            }
            let mut start = excess;
            while !first.is_char_boundary(start) {
                start += 1;
            }
            first.drain(..start);
            self.byte_length -= start;
            break;
        }
    }

    fn text(&self) -> String {
        self.chunks.iter().map(String::as_str).collect()
    }
}

pub struct AcpTerminal {
    pub terminal_id: String,
    pub session_id: String,
    pub foreground_turn_id: Option<i64>,
    child: ChildProcess,
    output: RefCell<Output>,
    output_byte_limit: usize,
    stdout_decoder: RefCell<Utf8Decoder>,
    stderr_decoder: RefCell<Utf8Decoder>,
    exit_status: Cell<Option<Exit>>,
    exit: Deferred<Exit>,
}

/// `KimiAcpTerminalExitStatus`
fn exit_status_value(exit: Exit) -> Value {
    obj! { "exitCode" ?: exit.code, "signal" ?: exit.signal.map(|signal| signal.to_string()) }
}

impl AcpTerminal {
    fn append(&self, text: String) {
        self.output.borrow_mut().append(text, self.output_byte_limit);
    }

    pub fn has_exited(&self) -> bool {
        self.exit_status.get().is_some()
    }

    pub fn evidence(&self) -> TerminalEvidence {
        let output = self.output.borrow();
        TerminalEvidence { output: Some(output.text()), exit_code: self.exit_status.get().and_then(|exit| exit.code), truncated: output.truncated }
    }
}

pub fn is_path_inside(root: &str, candidate: &str) -> bool {
    let relative = path::relative(root, candidate);
    relative.is_empty() || relative != ".." && !relative.starts_with(&format!("..{}", path::SEP)) && !path::is_absolute(&relative)
}

fn assert_acp_terminal_session(worker: &Worker, session_id: &str) -> Res {
    let current = worker.session_id();
    if worker.removed.get() || current.as_deref().is_none_or(|current| current.is_empty() || current != session_id) {
        bail!("ACP terminal request does not belong to active session {}", current.as_deref().unwrap_or("unknown"));
    }
    Ok(())
}

fn get_acp_terminal(worker: &Worker, request: &Value) -> Res<Rc<AcpTerminal>> {
    let session_id = request.str_prop("sessionId").unwrap_or_default();
    let terminal_id = request.str_prop("terminalId").unwrap_or_default();
    assert_acp_terminal_session(worker, session_id)?;
    match worker.terminals.get(terminal_id).filter(|terminal| terminal.session_id == session_id) {
        Some(terminal) => Ok(terminal),
        None => bail!("Unknown ACP terminal {terminal_id}"),
    }
}

impl Adapter {
    pub(super) async fn allows_kimi_reverse_request(
        self: &Rc<Self>,
        worker: &Rc<Worker>,
        pending: Option<&Rc<Turn>>,
        received_at: i64,
        tool_call_id: Option<&str>,
    ) -> bool {
        let tool_call_id = tool_call_id.filter(|id| !id.is_empty());
        if !worker.streams_autonomous_turns.get() {
            return true;
        }
        if worker.removed.get() || self.is_ignored_kimi_hook_turn_active(worker, now_ms()) {
            return false;
        }
        if tool_call_id.is_some_and(|id| worker.detached_questions.has(id)) {
            return true;
        }
        if self.background_continuation_for_update(worker).is_some() {
            return true;
        }
        let Some(pending) = pending.filter(|pending| worker.is_current_turn(pending) && pending.prompt_sent.get() && !pending.prompt_returned.get()) else {
            return false;
        };
        let Some(scope) = pending.foreground_scope.get() else { return true };
        let session_id = worker.session_id().unwrap_or_default();
        let receipt = scope.confirm(self.engine_home_path.as_deref(), &session_id, received_at).await;
        let Some(receipt) = receipt.filter(|_| worker.is_current_turn(pending) && !pending.prompt_returned.get()) else { return false };
        tool_call_id.is_none_or(|id| id.strip_prefix(receipt.turn_id.as_str()).is_some_and(|rest| rest.starts_with(':')))
    }

    pub(super) async fn create_acp_terminal(self: &Rc<Self>, worker: &Rc<Worker>, request: Value) -> Res<Value> {
        let session_id = request.str_prop("sessionId").unwrap_or_default();
        assert_acp_terminal_session(worker, session_id)?;
        let pending = worker.pending_turn.get();
        let received_at = now_ms();
        let streams = worker.streams_autonomous_turns.get();
        if streams {
            self.drain_kimi_session_updates(worker).await;
        }
        if !self.allows_kimi_reverse_request(worker, pending.as_ref(), received_at, None).await {
            bail!("Kimi ACP terminal request has no confirmed turn owner");
        }
        let cwd = request.str_prop("cwd").unwrap_or(&worker.workspace_path);
        if !path::is_absolute(cwd) {
            bail!("ACP terminal cwd must be absolute: {cwd}");
        }
        let mut spawn_cwd = cwd.to_owned();
        if worker.runtime_mode == "yolo" {
            let (real_workspace, real_cwd) = tokio::try_join!(fs::realpath(&worker.workspace_path), fs::realpath(cwd))?;
            if !is_path_inside(&real_workspace, &real_cwd) {
                bail!("Kimi full-auto terminal cwd must stay inside the workspace: {}", worker.workspace_path);
            }
            spawn_cwd = real_cwd;
        }
        assert_acp_terminal_session(worker, session_id)?;
        let still_current = super::types::same_turn(worker.pending_turn.get().as_ref(), pending.as_ref());
        if streams && (!still_current || pending.as_ref().is_some_and(|pending| pending.prompt_returned.get())) {
            bail!("Kimi ACP terminal request lost its turn owner");
        }
        let requested = request.f64_prop("outputByteLimit").unwrap_or(DEFAULT_ACP_TERMINAL_OUTPUT_BYTES as f64);
        let output_byte_limit = (requested.floor().max(0.0) as usize).min(MAX_ACP_TERMINAL_OUTPUT_BYTES);
        let mut env = self.child_env.clone();
        for variable in request.arr_prop("env").into_iter().flatten() {
            env.set(variable.str_prop("name").unwrap_or_default(), variable.str_prop("value").unwrap_or_default());
        }

        // Directory resolution may have yielded to a restart. Only the current
        // worker can create and register a new terminal for this native session.
        assert_acp_terminal_session(worker, session_id)?;
        if self.session_restart_pending(session_id).is_some() {
            bail!("Kimi session restart is pending");
        }
        let args: Vec<&str> = request.arr_prop("args").into_iter().flatten().filter_map(Value::as_str).collect();
        let child = spawn_engine(
            request.str_prop("command").unwrap_or_default(),
            &args,
            SpawnOptions { cwd: Some(spawn_cwd), env: Some(env), stdio: super::NO_INPUT.to_vec(), windows_hide: true, ..SpawnOptions::default() },
        )?;
        if let Some(pending) = pending.as_ref().filter(|pending| worker.is_current_turn(pending)) {
            pending.observed_work.set(true);
        }
        let terminal = Rc::new(AcpTerminal {
            terminal_id: hash::uuid(),
            session_id: session_id.to_owned(),
            foreground_turn_id: worker.pending_turn.get().map(|pending| pending.turn_id),
            child: child.clone(),
            output: RefCell::default(),
            output_byte_limit,
            stdout_decoder: RefCell::default(),
            stderr_decoder: RefCell::default(),
            exit_status: Cell::new(None),
            exit: Deferred::new(),
        });
        worker.terminals.set(&terminal.terminal_id, terminal.clone());

        let owner = terminal.clone();
        child.stdout().on_data(move |chunk| {
            let text = owner.stdout_decoder.borrow_mut().write(chunk);
            owner.append(text);
        });
        let owner = terminal.clone();
        child.stderr().on_data(move |chunk| {
            let text = owner.stderr_decoder.borrow_mut().write(chunk);
            owner.append(text);
        });
        let owner = terminal.clone();
        child.on_error(move |error: &JsError| {
            let ends_open = {
                let output = owner.output.borrow();
                output.byte_length > 0 && !output.chunks.back().is_some_and(|text| text.ends_with('\n'))
            };
            owner.append(format!("{}{}", if ends_open { "\n" } else { "" }, error.message()));
        });
        let (owner, closing_worker, adapter) = (terminal.clone(), worker.clone(), self.clone());
        child.on_close(move |exit| {
            let rest = owner.stdout_decoder.borrow_mut().end();
            owner.append(rest);
            let rest = owner.stderr_decoder.borrow_mut().end();
            owner.append(rest);
            if owner.exit_status.get().is_some() {
                return;
            }
            owner.exit_status.set(Some(exit));
            owner.exit.resolve(exit);
            if !closing_worker.removed.get() {
                adapter.mark_activity(&closing_worker);
            }
        });
        self.mark_activity(worker);
        Ok(json!({ "terminalId": terminal.terminal_id }))
    }

    pub(super) fn read_acp_terminal(self: &Rc<Self>, worker: &Rc<Worker>, request: &Value) -> Res<Value> {
        let terminal = get_acp_terminal(worker, request)?;
        self.mark_activity(worker);
        let output = terminal.output.borrow();
        Ok(obj! {
            "output": output.text(),
            "truncated": output.truncated,
            "exitStatus" ?: terminal.exit_status.get().map(exit_status_value),
        })
    }

    pub(super) async fn wait_for_acp_terminal(self: &Rc<Self>, worker: &Rc<Worker>, request: &Value) -> Res<Value> {
        let terminal = get_acp_terminal(worker, request)?;
        self.mark_activity(worker);
        let status = terminal.exit.promise().await?;
        if !worker.removed.get() {
            self.mark_activity(worker);
        }
        Ok(exit_status_value(status))
    }

    pub(super) fn kill_acp_terminal(self: &Rc<Self>, worker: &Rc<Worker>, request: &Value) -> Res<Value> {
        let terminal = get_acp_terminal(worker, request)?;
        if !terminal.has_exited() {
            self.kill(terminal.child.pid());
        }
        self.mark_activity(worker);
        Ok(json!({}))
    }

    pub(super) fn release_acp_terminal(self: &Rc<Self>, worker: &Rc<Worker>, request: &Value) -> Res<Value> {
        let terminal = get_acp_terminal(worker, request)?;
        if !terminal.has_exited() {
            self.kill(terminal.child.pid());
        }
        // ACP permits terminal/release before the final tool_call_update. Keep
        // only its bounded public output and exact exit receipt, never the process.
        for state in worker.tools.values() {
            let mut state = state.borrow_mut();
            if state.terminal_ids.len() == 1 && state.terminal_ids[0] == terminal.terminal_id {
                state.terminal_evidence = Some(terminal.evidence());
            }
        }
        worker.terminals.delete(&terminal.terminal_id);
        self.mark_activity(worker);
        Ok(json!({}))
    }

    pub(super) fn release_all_acp_terminals(&self, worker: &Worker) {
        for terminal in worker.terminals.values() {
            if !terminal.has_exited() {
                self.kill(terminal.child.pid());
            }
        }
        worker.terminals.clear();
    }
}

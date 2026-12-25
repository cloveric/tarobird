//! Native history: fork.
//!
//! Pi's `fork` and `clone` move the process that runs them to the new session.
//! A fork that must leave its source alone is therefore made by a second,
//! short-lived Pi on the same session file. Rewinding is not offered: Pi keeps
//! a move in its tree in memory until the next entry is written, so it would
//! be lost whenever this process is replaced.
//!
//! No `history_anchor` is emitted. Pi's answer to `prompt` is a disposition
//! only, and an input hook or an extension's own `sendUserMessage` can add a
//! user entry before the prompt's: nothing Pi reports says which entry a
//! given prompt became. Forking from a message stays with Pi's own `/fork`,
//! where the owner picks from Pi's list.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput};
use tb_js::json::{Value, ValueExt, json};
use tb_js::time::sleep;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, fs, hash, path, re};

use super::controls::active_branch;
use super::state::Worker;
use super::{Adapter, HistoryHelper, PI_EMPTY_HISTORY_HEAD, command, same_workspace, timeout};
use crate::pi_native_types::PI_NATIVE_BUSY;
use crate::pi_rpc_client::{PI_RPC_COMMAND, PiRpcClient, PiRpcClientOptions, is_pi_dialog};
use crate::pi_rpc_protocol::PiExtensionUiResponse;
use crate::pi_session_store::is_safe_pi_session_id;

fn role(entry: &Value) -> Option<&str> {
    entry.prop("message").filter(|_| entry.str_prop("type") == Some("message"))?.str_prop("role")
}

async fn is_existing_file(file: &str) -> bool {
    fs::lstat(file).await.is_ok_and(|info| info.is_file)
}

fn not_ready(error: JsError) -> HistoryResult {
    HistoryResult::refused(HistoryRejection::NotReady, error.message())
}

/// `leafId` of a `get_entries` reply.
fn leaf(reply: &Value) -> Option<&str> {
    reply.str_prop("leafId")
}

fn entries(reply: &Value) -> &[Value] {
    reply.arr_prop("entries").map_or(&[], Vec::as_slice)
}

fn head(reply: &Value) -> String {
    leaf(reply).unwrap_or(PI_EMPTY_HISTORY_HEAD).to_owned()
}

enum Blocked {
    SourceMissing,
    NotReady(JsError),
}

impl Adapter {
    /// The process to ask about a session's history. Never starts Pi for an id it has no file for: that would create the session.
    async fn history_source(self: &Rc<Self>, session_id: &str, workspace_override: Option<&str>) -> Result<(Rc<Worker>, String), Blocked> {
        let look = async {
            self.assert_usable()?;
            let cwd = self.resolve_workspace(workspace_override).await?;
            if self.workers.get(session_id).is_none_or(|live| live.closed.get()) {
                let file = self.store.find(session_id, Some(&cwd)).await?;
                if !file.is_some_and(|file| same_workspace(&file.cwd, &cwd)) {
                    return Ok(None);
                }
            }
            let worker = self.ensure_worker(session_id, &cwd, None).await?;
            worker.touch("a conversation history read");
            Ok(Some((worker, cwd)))
        };
        match look.await {
            Ok(Some(source)) => Ok(source),
            Ok(None) => Err(Blocked::SourceMissing),
            Err(error) => Err(Blocked::NotReady(error)),
        }
    }

    pub(super) async fn get_history_state(self: &Rc<Self>, session_id: &str, input: HistoryStateInput) -> HistoryState {
        let blocked = |blocked| HistoryState { blocked: Some(blocked), ..HistoryState::default() };
        let worker = match self.history_source(session_id, input.workspace_override.as_deref()).await {
            Ok((worker, _)) => worker,
            Err(Blocked::SourceMissing) => return blocked(HistoryBlocked::SourceMissing),
            Err(Blocked::NotReady(_)) => return blocked(HistoryBlocked::NotReady),
        };
        let taken = || worker.turn().is_some() || worker.exclusive.get().is_some();
        if taken() {
            return blocked(HistoryBlocked::Busy);
        }
        let look = async {
            let state = self.refresh_state(&worker).await?;
            let reply = worker.client.request(command("get_entries"), timeout(30_000)).await?;
            tb_js::Res::Ok((state, reply))
        };
        let Ok((state, reply)) = look.await else { return blocked(HistoryBlocked::NotReady) };
        let busy = state.is_streaming || state.is_compacting || state.pending_message_count > 0.0 || !worker.dialogs.is_empty() || taken();
        let whole = leaf(&reply).is_some() && entries(&reply).last().and_then(|entry| entry.str_prop("id")) == leaf(&reply);
        HistoryState { fork: Some((whole, false)), rewind: None, head: Some(head(&reply)), blocked: busy.then_some(HistoryBlocked::Busy) }
    }

    pub(super) async fn fork_history(self: &Rc<Self>, session_id: &str, input: HistoryChange) -> HistoryResult {
        use HistoryRejection as Reason;
        let aborted = || input.signal.as_ref().is_some_and(AbortSignal::is_aborted);
        if aborted() {
            return HistoryResult::rejected(Reason::Cancelled);
        }
        let anchor = input.anchor.as_ref();
        if anchor.is_some_and(|anchor| !anchor.fork || anchor.fork_boundary != Some(HistoryBoundary::BeforeInput)) {
            return HistoryResult::refused(Reason::AnchorUnavailable, "The anchor does not allow this operation");
        }
        if anchor.is_some_and(|anchor| anchor.session_id != session_id) {
            return HistoryResult::refused(Reason::AnchorUnavailable, "The anchor belongs to another session");
        }
        let (worker, cwd) = match self.history_source(session_id, input.workspace_override.as_deref()).await {
            Ok(source) => source,
            Err(Blocked::SourceMissing) => return HistoryResult::rejected(Reason::SourceMissing),
            Err(Blocked::NotReady(error)) => return not_ready(error),
        };
        // A turn that has not prompted yet does not make Pi busy, but it is about to.
        if worker.turn().is_some() {
            return HistoryResult::rejected(Reason::Busy);
        }
        // While this holds, no turn starts on the source: its file does not change under the second process.
        let forking = self.exclusive(&worker, "fork", async {
            if !worker.dialogs.is_empty() || worker.state.borrow().pending_message_count > 0.0 {
                return Ok(HistoryResult::rejected(Reason::Busy));
            }
            let reply = worker.client.request(command("get_entries"), timeout(30_000)).await?;
            let (entries, leaf_id) = (entries(&reply), leaf(&reply));
            if input.expected_head.as_ref().is_some_and(|expected| expected.as_deref() != Some(leaf_id.unwrap_or(PI_EMPTY_HISTORY_HEAD))) {
                return Ok(HistoryResult::rejected(Reason::SourceChanged));
            }
            if let Some(anchor) = anchor {
                // On the branch the owner is on now, not merely somewhere in the file.
                let branch = active_branch(entries, leaf_id);
                let Some(at) = branch.iter().position(|entry| entry.str_prop("id") == Some(&anchor.input_id) && role(entry) == Some("user")) else {
                    return Ok(HistoryResult::refused(Reason::AnchorUnavailable, "The anchor is no longer on this session's current branch"));
                };
                // Pi writes a session to disk only once it holds an assistant message: a fork from before the first answer would have no file.
                if !branch[..at].iter().any(|entry| role(entry) == Some("assistant")) {
                    return Ok(HistoryResult::refused(Reason::AnchorUnavailable, "There is nothing before this message to fork"));
                }
            } else {
                let Some(leaf_id) = leaf_id else { return Ok(HistoryResult::refused(Reason::NotReady, "There is no history to fork yet")) };
                // The second process sees the position Pi has written, which is the file's last entry.
                if entries.last().and_then(|entry| entry.str_prop("id")) != Some(leaf_id) {
                    return Ok(HistoryResult::refused(Reason::NotReady, "Pi has not saved this session's current position yet. Send a message first."));
                }
            }
            let file = worker.state.borrow().session_file.clone();
            let Some(file) = file else { return Ok(HistoryResult::refused(Reason::NotReady, "Pi has not saved this session yet")) };
            if !is_existing_file(&file).await {
                return Ok(HistoryResult::refused(Reason::NotReady, "Pi has not saved this session yet"));
            }
            if aborted() {
                return Ok(HistoryResult::rejected(Reason::Cancelled));
            }
            let anchor = anchor.map(|anchor| anchor.input_id.clone());
            Ok(self.fork_in_second_process(session_id, file, cwd, anchor, leaf_id.map(str::to_owned)).await)
        });
        match forking.await {
            Ok(result) => result,
            // Everything after the second process starts is returned, not thrown: nothing was asked of Pi here.
            Err(error) if error.is(PI_NATIVE_BUSY) => HistoryResult::rejected(Reason::Busy),
            Err(error) => not_ready(error),
        }
    }

    /// `anchor`: fork from before this message; without one the whole session is cloned.
    async fn fork_in_second_process(
        self: &Rc<Self>,
        source_id: &str,
        file: String,
        cwd: String,
        anchor: Option<String>,
        source_leaf: Option<String>,
    ) -> HistoryResult {
        // Known to the adapter before the process exists, so `destroy` can cancel the start and wait for the end.
        let (key, done) = (hash::uuid(), Deferred::new());
        let starting = AbortController::new();
        self.history_helpers.set(&key, Rc::new(HistoryHelper { starting: starting.clone(), work: done.promise() }));
        let helper: Rc<RefCell<Option<PiRpcClient>>> = Rc::default();
        let result = self.run_fork(source_id, file, cwd, anchor, source_leaf, &starting, &helper).await;
        let ended = helper.borrow().clone();
        if let Some(helper) = ended {
            // Gone before this returns: the new session's file must not have a writer when it is next opened.
            let _ = helper.close(Some(2_000)).await;
            tokio::select! {
                biased;
                _ = helper.exited() => {}
                () = sleep(8_000) => {}
            }
            self.history_helper_clients.borrow_mut().retain(|client| !client.same(&helper));
        }
        self.history_helpers.remove(&key);
        done.resolve(());
        result
    }

    #[allow(clippy::too_many_arguments, reason = "the second half of its only caller")]
    async fn run_fork(
        self: &Rc<Self>,
        source_id: &str,
        file: String,
        cwd: String,
        anchor: Option<String>,
        source_leaf: Option<String>,
        starting: &AbortController,
        slot: &Rc<RefCell<Option<PiRpcClient>>>,
    ) -> HistoryResult {
        use HistoryRejection as Reason;
        let destroyed = || HistoryResult::refused(Reason::NotReady, "Pi adapter has been destroyed");
        if self.destroyed.get() {
            return destroyed();
        }
        let (adapter, spawned) = (self.clone(), slot.clone());
        let started = PiRpcClient::start(PiRpcClientOptions {
            signal: Some(starting.signal()),
            // The handle from the moment the process exists: a startup that fails or is cancelled still leaves a process to wait for.
            on_spawned: Some(Box::new(move |client| {
                *spawned.borrow_mut() = Some(client.clone());
                adapter.history_helper_clients.borrow_mut().push(client.clone());
            })),
            // No extensions: nothing of the owner's runs here, and nothing can open a dialog nobody would answer.
            args: vec!["--session-dir".to_owned(), self.store.session_dir().to_owned(), "--session".to_owned(), file, "--no-extensions".to_owned()],
            on_extension_ui: Some(Rc::new(|request, peer| {
                if is_pi_dialog(request) {
                    peer.respond_extension_ui(&PiExtensionUiResponse::cancelled(&request.id));
                }
            })),
            startup_timeout_ms: self.options.startup_timeout_ms.filter(|limit| *limit > 0),
            spawn_fn: self.options.spawn_fn.clone(),
            kill_process_tree_fn: self.options.kill_process_tree_fn.clone(),
            ..PiRpcClientOptions::new(self.options.launch.clone(), cwd, self.options.child_env.clone())
        });
        let helper = match started.await {
            Ok(helper) => helper,
            Err(error) => return not_ready(error),
        };
        // Before the fork is asked for: any failure leaves Pi's sessions as they were.
        if self.destroyed.get() {
            return destroyed();
        }
        let opened = match helper.request(command("get_state"), timeout(15_000)).await {
            Ok(opened) => opened,
            Err(error) => return not_ready(error),
        };
        if opened.str_prop("sessionId") != Some(source_id) {
            return HistoryResult::refused(Reason::NotReady, "Pi opened a different session than the one to fork");
        }
        let seen = match helper.request(command("get_entries"), timeout(30_000)).await {
            Ok(seen) => seen,
            Err(error) => return not_ready(error),
        };
        match &anchor {
            None if leaf(&seen) != source_leaf.as_deref() => {
                return HistoryResult::refused(Reason::NotReady, "Pi has not saved this session's current position yet. Send a message first.");
            }
            Some(anchor) if !entries(&seen).iter().any(|entry| entry.str_prop("id") == Some(anchor)) => {
                return HistoryResult::refused(Reason::AnchorUnavailable, "Pi has not saved that message yet");
            }
            _ => {}
        }
        if self.destroyed.get() {
            return destroyed();
        }
        // The fork itself. Only Pi's own answer to this one command is a refusal.
        let boundary = if anchor.is_some() { HistoryBoundary::BeforeInput } else { HistoryBoundary::Whole };
        let request = match &anchor {
            Some(anchor) => json!({ "type": "fork", "entryId": anchor }),
            None => command("clone"),
        };
        match helper.request(request, timeout(60_000)).await {
            Ok(result) if result.prop("cancelled").is_some_and(ValueExt::truthy) => return HistoryResult::refused(Reason::NotReady, "Pi cancelled the fork"),
            Ok(_) => {}
            Err(error) if error.is(PI_RPC_COMMAND) => {
                let gone = re!("invalid entry id", "i").test(error.message());
                return HistoryResult::refused(if gone { Reason::AnchorUnavailable } else { Reason::NotReady }, error.message());
            }
            Err(error) => return HistoryResult::unknown(error.message(), None),
        }
        // Pi has forked. From here a failure never means "nothing happened".
        let state = match helper.request(command("get_state"), timeout(15_000)).await {
            Ok(state) => state,
            Err(error) => return HistoryResult::unknown(error.message(), None),
        };
        let forked = state.str_prop("sessionId").unwrap_or_default().to_owned();
        if forked.is_empty() || forked == source_id || !is_safe_pi_session_id(&forked) {
            return HistoryResult::unknown("Pi did not report a distinct, addressable session for the fork", None);
        }
        // Pi writes a session file only once it holds an assistant message. An id without a file cannot be opened again.
        let forked_file = state.str_prop("sessionFile").filter(|file| !file.is_empty());
        let Some(forked_file) = forked_file else { return HistoryResult::unknown("Pi has not written the forked session to disk", Some(forked)) };
        if !is_existing_file(forked_file).await {
            return HistoryResult::unknown("Pi has not written the forked session to disk", Some(forked));
        }
        // The fork is confirmed; only its head may not be readable.
        let head = helper.request(command("get_entries"), timeout(30_000)).await.ok().map(|reply| head(&reply));
        // A retired adapter records nothing more. The new session exists in Pi; the caller is told so, not that it is theirs.
        if self.destroyed.get() {
            return HistoryResult::unknown("Pi adapter was destroyed while the fork was being recorded", Some(forked));
        }
        let recorded = async {
            self.store.inherit_record(source_id, &forked).await?;
            let file = path::resolve(&[forked_file]);
            if path::dirname(&file) != self.store.session_dir() {
                self.store.update_record(&forked, vec![("externalPath", Some(file.into()))]).await?;
            }
            tb_js::Res::Ok(())
        };
        match recorded.await {
            Ok(()) => HistoryResult::Applied { session_id: forked, head, boundary, excluded_input_ids: None },
            Err(error) => HistoryResult::unknown(error.message(), Some(forked)),
        }
    }
}

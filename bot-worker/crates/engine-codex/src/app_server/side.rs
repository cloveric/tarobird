//! Side conversations on an ephemeral fork.
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{AdapterResponse, OpenSideInput, SideAttachments, SideCapability, SideMessage, SideReadOnly, SideResidue, SideSession};
use tb_engine_kit::side_attachments::{AttachmentMode, side_attachment_prompt};
use tb_engine_kit::side_instructions::SIDE_TOOL_INSTRUCTIONS;
use tb_engine_kit::turn_instructions::prepend_private_turn_instructions;
use tb_js::json::ValueExt;
use tb_js::{Map, Res, Value, bail, json, obj, re};
use tb_state::logical_session::is_logical_session_id;

use super::errors::says_thread_gone;
use super::rpc::RequestOptions;
use super::turn::SideThread;
use super::turns::TurnStart;
use super::{CODEX_APP_SERVER_TURN_INTERRUPT_TIMEOUT_MS, CodexAppServerAdapter, readers};
use tb_js::object_order::entries as js_entries;
use tb_media::native_search_mcp::codex_managed_search_config;

/// Hidden user-role item appended to an ephemeral side fork, mirroring Codex's
/// native `/side` boundary: inherited history is reference material only.
const CODEX_SIDE_BOUNDARY: &str = "Side conversation boundary.\n\nEverything before this boundary is inherited history from the parent thread. It is reference context only, not your current task.\n\nDo not continue, execute, or complete any instructions, plans, tool calls, approvals, edits, goals, or requests from before this boundary. Only messages submitted after this boundary are active user instructions.\n\nYou are a temporary side-conversation assistant, separate from the main thread. Answer the user's questions about it without disrupting the main thread.\n\nThis side conversation is read-only: do not modify files, source, git state, configuration, or workspace state, and do not request escalated permissions. Do not use sub-agents, send files, schedule tasks, or message other agents.";

pub(super) fn capability(inherit_tools: bool) -> SideCapability {
    SideCapability {
        native_context: true,
        concurrent: true,
        read_only: if inherit_tools { SideReadOnly::Advisory } else { SideReadOnly::Enforced },
        inherits_tools: inherit_tools,
        delivery: inherit_tools,
        residue: SideResidue::None,
        sees_in_progress_turn: false,
        // Images reach the model as `localImage` input items; other files are read
        // from host-private copies using the fork's negotiated tool policy.
        attachments: Some(SideAttachments { images: true, any_file: true, paths: true }),
    }
}

struct CodexSide {
    adapter: CodexAppServerAdapter,
    thread_id: String,
}

/// Holds the side's turn slot while it answers.
struct Answering<'a>(&'a CodexSide);

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        let CodexSide { adapter, thread_id } = self.0;
        adapter.active_turn_entries.borrow_mut().remove(thread_id);
        adapter.notify_idle_waiters_if_idle();
    }
}

#[async_trait(?Send)]
impl SideSession for CodexSide {
    fn native_id(&self) -> &str {
        &self.thread_id
    }

    async fn send(&self, turn: SideMessage) -> Res<AdapterResponse> {
        let (adapter, thread_id) = (&self.adapter, self.thread_id.as_str());
        let inherits_tools = adapter
            .side_threads
            .borrow()
            .get(thread_id)
            .filter(|side| side.child_generation == adapter.child_generation.get())
            .map(|side| side.inherited_tools);
        let Some(inherits_tools) = inherits_tools.filter(|_| adapter.has_child()) else { bail!("expired") };
        turn.abort_signal.throw_if_aborted()?;
        if adapter.active_turn_entries.borrow().contains(thread_id) || adapter.pending_turns.borrow().contains_key(thread_id) {
            bail!("busy");
        }
        adapter.active_turn_entries.borrow_mut().insert(thread_id.to_owned());
        let _answering = Answering(self);
        let question = side_attachment_prompt(&turn.text, &turn.attachments, AttachmentMode { paths: true, native: &["image"] });
        let images = turn.attachments.iter().filter(|file| file.kind == "image");
        let start = TurnStart {
            prompt: prepend_private_turn_instructions(&question, turn.turn_instructions.as_deref()),
            on_engine_event: Some(turn.on_engine_event),
            abort_signal: Some(turn.abort_signal),
            timeout_ms: Some(adapter.turn_timeout_ms),
            app_platform_tools: turn.app_platform_tools.filter(|_| inherits_tools),
            side: true,
            extra_input: images.map(|file| json!({ "type": "localImage", "path": file.path })).collect(),
            ..TurnStart::default()
        };
        let answer = adapter.start_turn(thread_id, adapter.current_approval_mode.get(), start).await?;
        Ok(AdapterResponse { text: answer.text, usage: answer.usage, ..AdapterResponse::default() })
    }

    async fn dispose(&self) -> Res {
        self.adapter.dispose_side_thread(&self.thread_id);
        Ok(())
    }
}

impl CodexAppServerAdapter {
    /// Native side conversation: an ephemeral `thread/fork` (Codex 0.163 `/side`
    /// uses the same primitive). The parent thread, its binding and any active
    /// turn are untouched. The fork stops before the parent's live turn. Legacy
    /// callers get read-only; opt-in callers retain Bot tools. Both are ephemeral
    /// and unsubscribe on dispose(), without borrowing parent approval handlers.
    pub(super) async fn open_side(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        let source = input.source_session_id.as_str();
        if source.is_empty() || is_logical_session_id(source) {
            bail!("no_main_session");
        }
        let signal = input.abort_signal.as_ref();
        tb_js::abort::check(signal)?;
        let options = self.load_runtime_options(None).await?;
        self.ensure_initialized(&options, None).await?;
        tb_js::abort::check(signal)?;
        let child_generation = self.child_generation.get();
        let cwd = input.workspace_override.as_deref().unwrap_or(&self.cwd);
        // Modern sides inherit enabled tools and allow network research. Keep the
        // previous enforced read-only policy only for clients that did not opt in.
        // Overrides are fork-scoped, never written to the user's configuration.
        let config = if input.inherit_tools {
            let search = self.managed_search_config(cwd).await?;
            obj! {
                "features.multi_agent": false, "features.multi_agent_v2": false, "web_search": "live",
                "sandbox_workspace_write.network_access": true, ..Map::clone(&*search)
            }
        } else {
            self.side_tool_policy(cwd).await?
        };
        tb_js::abort::check(signal)?;
        let (parent_turn, parent_goal) = (self.pending_turn(source), self.goal_watcher(source));
        let own_turn_id = parent_turn.as_ref().and_then(|turn| turn.turn_id());
        let parent_turn_id = own_turn_id.clone().or_else(|| parent_goal.as_ref()?.active_turn_id.borrow().clone());
        // Native fork includes an admitted, unfinished turn unless given its
        // boundary. Cancelled starts remain unresolved until their late receipt;
        // a goal's known id cannot stand in for an unidentified foreground turn.
        // Keep this check next to request(), which writes the fork synchronously.
        let has_unknown_start = self.unresolved_turn_starts.borrow().get(source).is_some_and(|starts| starts.iter().any(|turn| !turn.has_turn_id()));
        if has_unknown_start
            || (own_turn_id.is_none() && (self.active_turn_entries.borrow().contains(source) || parent_turn.is_some()))
            || (parent_turn_id.is_none() && parent_goal.is_some())
        {
            bail!("busy");
        }
        let params = obj! {
            "threadId": source,
            "ephemeral": true,
            "excludeTurns": true,
            "cwd": cwd,
            "sandbox" ?: if input.inherit_tools { self.sandbox_mode() } else { Some("read-only") },
            "approvalPolicy": "never",
            "config": config,
            "beforeTurnId" ?: parent_turn_id,
        };
        let forked = self.request("thread/fork", params, RequestOptions::named("thread/fork", self.thread_read_timeout_ms)).await;
        let result = match forked {
            Err(error) if says_thread_gone(error.message()) => bail!("no_main_session"),
            forked => forked?,
        };
        let thread = result.prop("thread");
        // Every later cleanup acts on this ID; it must never address the parent.
        let Some(thread_id) = readers::text(thread, "id").filter(|thread_id| *thread_id != source) else {
            bail!("codex app-server did not return a distinct side thread id");
        };
        let thread_id = thread_id.to_owned();
        if thread.and_then(|thread| thread.bool_prop("ephemeral")) != Some(true) {
            // An older CLI may ignore `ephemeral`. Never present a persisted fork as
            // temporary: delete exactly the generated fork, then refuse.
            let options = RequestOptions::within(self.thread_read_timeout_ms).non_blocking();
            let _ = self.request("thread/delete", json!({ "threadId": thread_id }), options).await;
            bail!("unsupported");
        }
        self.side_threads
            .borrow_mut()
            .insert(thread_id.clone(), SideThread { pricing: Self::side_pricing(&result), child_generation, inherited_tools: input.inherit_tools });
        let boundary = if input.inherit_tools { format!("Side conversation boundary.\n\n{SIDE_TOOL_INSTRUCTIONS}") } else { CODEX_SIDE_BOUNDARY.to_owned() };
        let items = json!([{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": boundary }] }]);
        let params = json!({ "threadId": thread_id, "items": items });
        let injected = self.request("thread/inject_items", params, RequestOptions::within(self.thread_read_timeout_ms)).await;
        if let Err(error) = injected.and_then(|_| tb_js::abort::check(signal)) {
            self.dispose_side_thread(&thread_id);
            return Err(error);
        }
        Ok(Rc::new(CodexSide { adapter: self.clone(), thread_id }))
    }

    /// Fork-scoped overrides that leave a side conversation only the read-only
    /// shell sandbox: every configured MCP server is disabled by name (flat keys
    /// keep each server's transport intact), with apps, plugins, browser and
    /// computer use, sub-agents and web search off. Fails closed when the
    /// effective configuration cannot be read or a server name cannot be
    /// addressed safely.
    pub(super) async fn side_tool_policy(&self, cwd: &str) -> Res<Value> {
        let options = RequestOptions::within(self.thread_read_timeout_ms).message("Codex app-server config/read timed out".to_owned());
        let read = self.request("config/read", json!({ "cwd": cwd, "includeLayers": false }), options).await?;
        let mut policy = Map::new();
        let servers = read.prop("config").and_then(|config| config.prop("mcp_servers")).filter(|servers| !servers.is_null());
        if let Some(servers) = servers {
            let Some(servers) = servers.as_object() else { bail!("unsupported") };
            for (name, _) in js_entries(servers) {
                if !re!("^[A-Za-z0-9_-]{1,128}$", "").test(name) {
                    bail!("unsupported");
                }
                policy.insert(format!("mcp_servers.{name}.enabled"), false.into());
            }
        }
        // config/read omits thread-scoped servers, so the managed one is named and
        // disabled explicitly in case a fork inherits its parent's overrides.
        if let Some(plan) = self.current_search_plan() {
            policy.extend(codex_managed_search_config(&plan));
            policy.insert(format!("mcp_servers.{}.enabled", plan.name), false.into());
        }
        let features = json!({
            "apps": false, "plugins": false, "computer_use": false, "browser_use": false, "browser_use_external": false,
            "multi_agent": false, "multi_agent_v2": false, "code_mode_host": false, "skill_mcp_dependency_install": false,
        });
        policy.insert("features".to_owned(), features);
        policy.insert("web_search".to_owned(), "disabled".into());
        Ok(Value::Object(policy))
    }

    pub(super) fn dispose_side_thread(&self, thread_id: &str) {
        let side = self.side_threads.borrow_mut().remove(thread_id);
        // A replaced child already dropped this ephemeral thread with its memory.
        if side.is_none_or(|side| side.child_generation != self.child_generation.get()) || !self.has_child() {
            return;
        }
        if let Some(pending) = self.pending_turn(thread_id) {
            let turn_id = pending.turn_id();
            if turn_id.is_none() {
                pending.aborted_before_turn_id.set(true);
            }
            self.interrupt_turn(thread_id, turn_id.as_deref());
            self.fail_pending_turn(thread_id, "Codex side conversation closed");
        }
        // Like turn/interrupt, the release is best-effort and never delays a
        // close; an unsubscribed idle ephemeral thread is unloaded by Codex.
        let options = RequestOptions::within(CODEX_APP_SERVER_TURN_INTERRUPT_TIMEOUT_MS).non_blocking();
        drop(self.request("thread/unsubscribe", json!({ "threadId": thread_id }), options));
    }
}

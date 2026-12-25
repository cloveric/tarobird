//! Pi-native session controls of the adapter.
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::PiLiveSession;
use tb_js::json::{Map, Value, ValueExt, json, stringify};
use tb_js::string::trim;
use tb_js::time::{now_iso, now_ms};
use tb_js::{Res, fs, hash, obj, path};

use super::choices::Choice;
use super::events::{UiSource, warning};
use super::state::Worker;
use super::steer::{disposition, read_queue};
use super::{Adapter, Listener, command, detached, locale_or_en};
use crate::pi_bridge_host::{PiBridgeConnection, PiBridgeControl, PiBridgeTool, PiControlTrigger};
use crate::pi_native_types::{
    PiContextStats, PiImportInspection, PiNativeBashResult, PiNativeCommand, PiNativeCompaction, PiNativeControls, PiNativeGlobalSetting, PiNativeModelScope,
    PiNativeProjectTrust, PiNativeState, PiNativeStats, PiNativeTool, PiNativeTree, PiNavigated, PiQueue, PiReplacedSession, PiTokens, PiTreeNavigation,
    PiUserBash, pi_native_bridge_unavailable, pi_native_busy, pi_native_rejected,
};
use crate::pi_rpc_client::{PiRequestOptions, Unsubscribe};
use crate::pi_rpc_protocol::{PiModelRef, pi_clip};
use crate::pi_turn_mapper::{
    build_pi_prompt, pi_entry_as_sent, pi_export_as_sent, pi_native_tree, pi_skipped_images_notice, pi_usage_cost_breakdown, pi_user_entry_text,
};
use tb_config::pi_models::encode_pi_model;
use tb_engine_kit::turn_instructions::without_private_instructions;

pub(super) struct NativeControls {
    pub adapter: Rc<Adapter>,
    /// Called before a `!command` is handed to Pi.
    pub on_user_bash: Option<Rc<dyn Fn()>>,
}

/// The entries from the root to `leaf_id`, oldest first.
pub(super) fn active_branch<'a>(entries: &'a [Value], leaf_id: Option<&str>) -> Vec<&'a Value> {
    let id = |entry: &'a Value| entry.str_prop("id").unwrap_or_default();
    let by_id: std::collections::HashMap<&str, &Value> = entries.iter().map(|entry| (id(entry), entry)).collect();
    let mut branch = Vec::new();
    let mut cursor = leaf_id.filter(|leaf| !leaf.is_empty()).and_then(|leaf| by_id.get(leaf).copied());
    while let Some(entry) = cursor.filter(|_| branch.len() <= entries.len()) {
        branch.push(entry);
        cursor = entry.str_prop("parentId").filter(|parent| !parent.is_empty()).and_then(|parent| by_id.get(parent).copied());
    }
    branch.reverse();
    branch
}

fn native_tool(tool: PiBridgeTool) -> PiNativeTool {
    PiNativeTool { name: tool.name, active: tool.active, exposure: tool.exposure, description: tool.description }
}

/// Ends an `exclusive` control however it ends.
struct Exclusive(Rc<Worker>);

impl Drop for Exclusive {
    fn drop(&mut self) {
        self.0.exclusive.set(None);
        self.0.last_used_at.set(now_ms());
    }
}

impl Adapter {
    async fn live(self: &Rc<Self>, session_id: &str) -> Res<Rc<Worker>> {
        self.assert_usable()?;
        if let Some(worker) = self.workers.get(session_id).filter(|worker| worker.is_live()) {
            worker.last_used_at.set(now_ms());
            worker.touch("a native Pi control");
            return Ok(worker);
        }
        let cwd = self.resolve_workspace(None).await?;
        self.ensure_worker(session_id, &cwd, None).await
    }

    /// Tree navigation, reload, compaction and session replacement need Pi idle; Pi refuses them mid-run.
    pub(super) async fn exclusive<T>(&self, worker: &Rc<Worker>, operation: &'static str, run: impl Future<Output = Res<T>>) -> Res<T> {
        let state = self.refresh_state(worker).await?;
        // The command layer runs inside a turn that has not prompted yet; only a real native run blocks.
        let running = worker.turn().is_some_and(|turn| turn.run_going());
        if state.is_streaming || state.is_compacting || worker.exclusive.get().is_some() || running {
            return Err(pi_native_busy(operation));
        }
        worker.exclusive.set(Some(operation));
        let _until_done = Exclusive(worker.clone());
        run.await
    }

    async fn ask(&self, worker: &Worker, request: Value) -> Res<Rc<Value>> {
        worker.client.request(request, PiRequestOptions::default()).await
    }
}

fn require_bridge(worker: &Worker, operation: &'static str) -> Res<PiBridgeConnection> {
    worker.open_bridge().ok_or_else(|| pi_native_bridge_unavailable(operation))
}

/// Runs a bridge command through Pi's prompt.
fn trigger(worker: &Rc<Worker>) -> PiControlTrigger {
    let worker = worker.clone();
    Box::new(move |text| {
        let request = worker.client.request(json!({ "type": "prompt", "message": text }), PiRequestOptions::default());
        Box::pin(async move { Ok(disposition(&*request.await?)) })
    })
}

fn cancelled(reply: &Value) -> bool {
    reply.prop("cancelled").is_some_and(ValueExt::truthy)
}

fn number(value: &Value, key: &str) -> f64 {
    value.f64_prop(key).unwrap_or(0.0)
}

impl NativeControls {
    /// Runs a control that changes something. It goes on when the caller stops waiting.
    async fn change<T: 'static, F>(&self, session_id: &str, run: impl FnOnce(Rc<Adapter>, Rc<Worker>) -> F + 'static) -> Res<T>
    where
        F: Future<Output = Res<T>> + 'static,
    {
        let (adapter, session_id) = (self.adapter.clone(), session_id.to_owned());
        detached(async move {
            let worker = adapter.live(&session_id).await?;
            run(adapter, worker).await
        })
        .await
    }

    async fn read(&self, session_id: &str, request: Value) -> Res<Rc<Value>> {
        let worker = self.adapter.live(session_id).await?;
        self.adapter.ask(&worker, request).await
    }

    async fn choose(&self, session_id: &str, choice: Choice) -> Res<PiNativeState> {
        self.change(session_id, move |adapter, worker| async move {
            adapter.choose_for_session(&worker, choice, None).await?;
            adapter.describe_state(&worker).await
        })
        .await
    }

    /// `clone` and `new_session`
    async fn replace(&self, session_id: &str, operation: &'static str, request: Value, reason: &'static str) -> Res<PiReplacedSession> {
        self.change(session_id, move |adapter, worker| async move {
            let replacing = async {
                let result = adapter.ask(&worker, request).await?;
                if cancelled(&result) {
                    return Ok(PiReplacedSession { session_id: worker.session_id(), text: String::new(), cancelled: true });
                }
                let session_id = adapter.adopt_replacement(&worker, reason, None).await?;
                let text = without_private_instructions(result.str_prop("text").unwrap_or_default()).to_owned();
                Ok(PiReplacedSession { session_id, text, cancelled: false })
            };
            adapter.exclusive(&worker, operation, replacing).await
        })
        .await
    }
}

#[async_trait(?Send)]
impl PiNativeControls for NativeControls {
    fn get_live_session(&self, session_id: &str) -> Option<Rc<dyn PiLiveSession>> {
        self.adapter.live_session(session_id)
    }

    async fn get_state(&self, session_id: &str) -> Res<PiNativeState> {
        let worker = self.adapter.live(session_id).await?;
        self.adapter.refresh_state(&worker).await?;
        self.adapter.describe_state(&worker).await
    }

    async fn list_models(&self, session_id: &str) -> Res<Vec<Value>> {
        let worker = self.adapter.live(session_id).await?;
        self.adapter.native_models(&worker).await
    }

    async fn list_commands(&self, session_id: &str) -> Res<Vec<PiNativeCommand>> {
        let worker = self.adapter.live(session_id).await?;
        self.adapter.native_commands(&worker).await
    }

    async fn get_stats(&self, session_id: &str) -> Res<PiNativeStats> {
        let worker = self.adapter.live(session_id).await?;
        let stats = self.adapter.ask(&worker, command("get_session_stats")).await?;
        // The per-model split is not an RPC value; Pi's terminal UI derives it from the session entries, and so does this.
        let entries = self.adapter.ask(&worker, command("get_entries")).await;
        let cost_by_model = entries.ok().map(|reply| pi_usage_cost_breakdown(reply.arr_prop("entries").map_or(&[], Vec::as_slice)));
        let tokens = stats.prop("tokens").unwrap_or(&Value::Null);
        let context = stats.prop("contextUsage").filter(|context| context.truthy());
        Ok(PiNativeStats {
            user_messages: number(&stats, "userMessages"),
            assistant_messages: number(&stats, "assistantMessages"),
            tool_calls: number(&stats, "toolCalls"),
            total_messages: number(&stats, "totalMessages"),
            tokens: PiTokens {
                input: number(tokens, "input"),
                output: number(tokens, "output"),
                cache_read: number(tokens, "cacheRead"),
                cache_write: number(tokens, "cacheWrite"),
                total: number(tokens, "total"),
            },
            cost_usd: number(&stats, "cost"),
            cost_by_model,
            context: context.map(|context| PiContextStats {
                tokens: context.f64_prop("tokens"),
                context_window: number(context, "contextWindow"),
                percent: context.f64_prop("percent"),
            }),
        })
    }

    async fn get_tree(&self, session_id: &str) -> Res<PiNativeTree> {
        Ok(pi_native_tree(&*self.read(session_id, command("get_tree")).await?))
    }

    async fn list_fork_points(&self, session_id: &str) -> Res<Vec<(String, String)>> {
        let reply = self.read(session_id, command("get_fork_messages")).await?;
        let points = reply.arr_prop("messages").into_iter().flatten().map(|message| {
            let text = |key: &str| message.str_prop(key).unwrap_or_default();
            (text("entryId").to_owned(), without_private_instructions(text("text")).to_owned())
        });
        Ok(points.collect())
    }

    async fn get_last_assistant_text(&self, session_id: &str) -> Res<Option<String>> {
        Ok(self.read(session_id, command("get_last_assistant_text")).await?.str_prop("text").map(str::to_owned))
    }

    async fn list_tools(&self, session_id: &str) -> Res<Vec<PiNativeTool>> {
        let worker = self.adapter.live(session_id).await?;
        let tools = require_bridge(&worker, "listing tools")?.list_tools().await?;
        Ok(tools.into_iter().map(native_tool).collect())
    }

    fn subscribe(&self, session_id: &str, listener: Listener) -> Unsubscribe {
        let adapter = self.adapter.clone();
        let id = adapter.next_subscriber.get();
        adapter.next_subscriber.set(id + 1);
        adapter.subscribers.borrow_mut().push((session_id.to_owned(), id, listener));
        Unsubscribe::new(move || adapter.subscribers.borrow_mut().retain(|(_, known, _)| *known != id))
    }

    async fn set_model(&self, session_id: &str, model: Option<PiModelRef>) -> Res<PiNativeState> {
        self.choose(session_id, Choice::Model(model)).await
    }

    async fn set_thinking_level(&self, session_id: &str, level: Option<&str>) -> Res<PiNativeState> {
        self.choose(session_id, Choice::Thinking(level.filter(|level| !level.is_empty()).map(str::to_owned))).await
    }

    async fn set_session_name(&self, session_id: &str, name: &str) -> Res {
        let trimmed = trim(name);
        if trimmed.is_empty() {
            return Err(pi_native_rejected("A session name cannot be empty", "invalid", None));
        }
        // The same 200 units as before, cut so that it never leaves half of a surrogate pair.
        self.read(session_id, json!({ "type": "set_session_name", "name": pi_clip(trimmed, 200) })).await.map(drop)
    }

    async fn follow_up(&self, session_id: &str, text: &str, files: Vec<String>) -> Res<String> {
        let text = text.to_owned();
        self.change(session_id, move |adapter, worker| async move {
            let accepts_images = worker.state.borrow().accepts_images();
            let prompt = build_pi_prompt(&text, &files, accepts_images, None).await;
            let request = obj! { "type": "follow_up", "message": prompt.message, "images" ?: (!prompt.images.is_empty()).then_some(prompt.images) };
            let result = adapter.ask(&worker, request).await?;
            let locale = locale_or_en(worker.turn().and_then(|turn| turn.input.locale));
            if let Some(notice) = pi_skipped_images_notice(&prompt.skipped_images, Some(locale)) {
                adapter.publish_ui(&worker, warning(notice), UiSource::Host);
            }
            Ok(disposition(&result).unwrap_or_default())
        })
        .await
    }

    async fn clear_queue(&self, session_id: &str) -> Res<PiQueue> {
        self.change(session_id, move |adapter, worker| async move {
            let cleared = adapter.ask(&worker, command("clear_queue")).await?;
            *worker.queue.borrow_mut() = PiQueue::default();
            adapter.publish_state(&worker);
            Ok(read_queue(&cleared))
        })
        .await
    }

    async fn compact(&self, session_id: &str, instructions: Option<&str>) -> Res<PiNativeCompaction> {
        let instructions = instructions.map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
        self.change(session_id, move |adapter, worker| async move {
            let request = obj! { "type": "compact", "customInstructions" ?: instructions };
            let result = adapter.exclusive(&worker, "compaction", adapter.ask(&worker, request)).await?;
            Ok(PiNativeCompaction {
                summary: result.str_prop("summary").unwrap_or_default().to_owned(),
                tokens_before: result.f64_prop("tokensBefore"),
                estimated_tokens_after: result.f64_prop("estimatedTokensAfter"),
            })
        })
        .await
    }

    async fn abort_retry(&self, session_id: &str) -> Res {
        self.read(session_id, command("abort_retry")).await.map(drop)
    }

    async fn run_user_bash(&self, session_id: &str, input: PiUserBash) -> Res<PiNativeBashResult> {
        if let Some(admitted) = &self.on_user_bash {
            admitted();
        }
        self.change(session_id, move |adapter, worker| async move {
            let off = input.on_output.map(|on_output| {
                worker.client.on_event(move |event| {
                    if event.kind() == "bash_execution_update" {
                        on_output(event.raw.str_prop("delta").unwrap_or_default());
                    }
                })
            });
            let abort = input.abort_signal.map(|signal| {
                let client = worker.client.clone();
                signal.on_abort(move |_| drop(client.request(command("abort_bash"), PiRequestOptions::default())))
            });
            let request = obj! { "type": "bash", "command": input.command, "excludeFromContext" ?: input.exclude_from_context.then_some(true) };
            let id = hash::uuid();
            worker.children.started(&id, false);
            let result = adapter.ask(&worker, request).await;
            worker.children.finished(&id);
            drop(abort);
            if let Some(off) = off {
                off.off();
            }
            let result = result?;
            Ok(PiNativeBashResult {
                output: result.str_prop("output").unwrap_or_default().to_owned(),
                exit_code: result.f64_prop("exitCode"),
                cancelled: cancelled(&result),
                truncated: result.prop("truncated").is_some_and(ValueExt::truthy),
                full_output_path: result.str_prop("fullOutputPath").filter(|path| !path.is_empty()).map(str::to_owned),
            })
        })
        .await
    }

    async fn export_html(&self, session_id: &str, output_path: Option<&str>) -> Res<String> {
        let output_path = output_path.filter(|path| !path.is_empty()).map(str::to_owned);
        self.change(session_id, move |adapter, worker| async move {
            // Pi writes the file but does not create its directory.
            if let Some(output_path) = &output_path {
                fs::mkdir_all(path::dirname(&path::resolve(&[&worker.cwd, output_path])), None).await?;
            }
            let reply = adapter.ask(&worker, obj! { "type": "export_html", "outputPath" ?: output_path }).await?;
            let written = reply.str_prop("path").unwrap_or_default();
            let file = path::resolve(&[&worker.cwd, written]);
            let page = fs::read_text(&file).await?;
            if let Some(sent) = pi_export_as_sent(&page).filter(|sent| *sent != page) {
                fs::write(&file, sent, None, fs::Flag::Replace).await?;
            }
            Ok(written.to_owned())
        })
        .await
    }

    async fn set_active_tools(&self, session_id: &str, names: Vec<String>) -> Res<Vec<PiNativeTool>> {
        self.change(session_id, move |_, worker| async move {
            let tools = require_bridge(&worker, "changing tools")?.set_active_tools(&names).await?;
            Ok(tools.into_iter().map(native_tool).collect())
        })
        .await
    }

    async fn reload(&self, session_id: &str) -> Res {
        self.change(session_id, move |adapter, worker| async move {
            let bridge = require_bridge(&worker, "reload")?;
            let reloading = async {
                bridge.control(&PiBridgeControl::Reload, trigger(&worker), Some(120_000), None).await?;
                adapter.refresh_state(&worker).await?;
                adapter.publish_state(&worker);
                Ok(())
            };
            adapter.exclusive(&worker, "reload", reloading).await
        })
        .await
    }

    async fn set_label(&self, session_id: &str, entry_id: &str, label: Option<&str>) -> Res {
        let (entry_id, label) = (entry_id.to_owned(), label.map(str::to_owned));
        self.change(session_id, move |_, worker| async move { require_bridge(&worker, "labelling an entry")?.set_label(&entry_id, label.as_deref()).await })
            .await
    }

    async fn navigate_tree(&self, session_id: &str, input: PiTreeNavigation) -> Res<PiNavigated> {
        self.change(session_id, move |adapter, worker| async move {
            let bridge = require_bridge(&worker, "tree navigation")?;
            let navigating = async {
                let before = adapter.ask(&worker, command("get_tree")).await?;
                if !pi_native_tree(&before).nodes.iter().any(|node| node.id == input.target_id) {
                    return Err(pi_native_rejected("That entry is not part of this session", "not-found", None));
                }
                let filled = |text: Option<String>| text.filter(|text| !text.is_empty());
                let request = PiBridgeControl::Navigate {
                    target_id: input.target_id.clone(),
                    summarize: input.summarize.then_some(true),
                    custom_instructions: filled(input.custom_instructions),
                    label: filled(input.label),
                };
                let result = bridge.control(&request, trigger(&worker), Some(10 * 60_000), None).await?;
                let after = adapter.ask(&worker, command("get_tree")).await?;
                adapter.refresh_state(&worker).await?;
                adapter.publish_state(&worker);
                // Pi's terminal UI puts a user message back into the editor; over RPC it does not, so hand the text back.
                let editor_text = if result.cancelled { None } else { filled(pi_user_entry_text(&before, &input.target_id)) };
                Ok(PiNavigated { cancelled: result.cancelled, leaf_id: after.str_prop("leafId").map(str::to_owned), editor_text })
            };
            adapter.exclusive(&worker, "tree navigation", navigating).await
        })
        .await
    }

    async fn fork(&self, session_id: &str, entry_id: &str) -> Res<PiReplacedSession> {
        self.replace(session_id, "fork", json!({ "type": "fork", "entryId": entry_id }), "fork").await
    }

    async fn clone_session(&self, session_id: &str) -> Res<PiReplacedSession> {
        self.replace(session_id, "clone", command("clone"), "clone").await
    }

    async fn new_session(&self, session_id: &str) -> Res<PiReplacedSession> {
        self.replace(session_id, "new session", command("new_session"), "new").await
    }

    async fn get_project_trust(&self, session_id: &str) -> Res<PiNativeProjectTrust> {
        let worker = self.adapter.live(session_id).await?;
        self.adapter.describe_trust(&worker).await
    }

    async fn set_project_trust(&self, session_id: &str, decision: &str) -> Res<PiNativeProjectTrust> {
        let decision = decision.to_owned();
        self.change(session_id, move |adapter, worker| async move {
            let changing = async {
                adapter.store.set_trust_decision(&worker.cwd, &decision).await?;
                // Pi reads project files once, at startup.
                let restarted = adapter.restart_worker(&worker).await?;
                adapter.describe_trust(&restarted).await
            };
            adapter.exclusive(&worker, "changing project trust", changing).await
        })
        .await
    }

    async fn export_jsonl(&self, session_id: &str, output_path: &str) -> Res<(String, usize)> {
        let worker = self.adapter.live(session_id).await?;
        let reply = self.adapter.ask(&worker, command("get_entries")).await?;
        let branch = active_branch(reply.arr_prop("entries").map_or(&[], Vec::as_slice), reply.str_prop("leafId"));
        let session_file = worker.state.borrow().session_file.clone();
        let file = match session_file {
            Some(session_file) => self.adapter.store.read_header(&session_file).await,
            None => None,
        };
        // Same shape Pi's own `/export file.jsonl` writes: a fresh header, then the active branch re-linked as one chain.
        let version = file.and_then(|file| file.version).unwrap_or(3.0);
        let header = json!({ "type": "session", "version": version, "id": worker.session_id(), "timestamp": now_iso(), "cwd": worker.cwd });
        let mut text = format!("{}\n", stringify(&header));
        let mut parent = Value::Null;
        for entry in &branch {
            let mut line: Map<String, Value> = pi_entry_as_sent((*entry).clone()).as_object().cloned().unwrap_or_default();
            line.insert("parentId".to_owned(), parent);
            parent = entry.prop("id").cloned().unwrap_or_default();
            text.push_str(&stringify(&Value::Object(line)));
            text.push('\n');
        }
        let target = path::resolve(&[&worker.cwd, output_path]);
        fs::mkdir_all(path::dirname(&target), None).await?;
        fs::write(&target, text, Some(0o600), fs::Flag::Replace).await?;
        Ok((target, branch.len()))
    }

    async fn inspect_import(&self, session_id: &str, path: &str) -> Res<Option<PiImportInspection>> {
        let worker = self.adapter.live(session_id).await?;
        let candidate = self.adapter.import_candidate(&worker, path).await?;
        Ok(candidate.map(|candidate| PiImportInspection {
            session_id: candidate.header.id,
            name: None,
            same_workspace: candidate.same_workspace,
            already_present: candidate.already_present,
        }))
    }

    async fn import_session(&self, session_id: &str, path: &str) -> Res<PiReplacedSession> {
        let path = path.to_owned();
        self.change(session_id, move |adapter, worker| async move {
            let importing = async {
                let invalid = |text: &str| Err(pi_native_rejected(text, "invalid", None));
                let Some(candidate) = adapter.import_candidate(&worker, &path).await? else { return invalid("That file is not a Pi session file") };
                // Pi runs a session's tools in the directory recorded in the session, which must be this Bot's workspace.
                if !candidate.same_workspace {
                    return invalid("That session belongs to another workspace");
                }
                if candidate.already_present {
                    return invalid("That session is already among this Bot's sessions");
                }
                adapter.store.ensure_dirs().await?;
                let destination = adapter.store.import_destination(&candidate.path, &candidate.header.id).await?;
                fs::copy(&candidate.path, &destination, true).await?;
                let switched = adapter.ask(&worker, json!({ "type": "switch_session", "sessionPath": destination })).await;
                if !switched.as_ref().is_ok_and(|result| !cancelled(result)) {
                    fs::rm_all(&destination).await?;
                    switched?;
                    return Ok(PiReplacedSession { session_id: worker.session_id(), text: String::new(), cancelled: true });
                }
                let session_id = adapter.adopt_replacement(&worker, "native", None).await?;
                Ok(PiReplacedSession { session_id, text: String::new(), cancelled: false })
            };
            adapter.exclusive(&worker, "import", importing).await
        })
        .await
    }

    async fn get_model_scope(&self, session_id: &str) -> Res<PiNativeModelScope> {
        let worker = self.adapter.live(session_id).await?;
        self.adapter.describe_scope(&worker).await
    }

    async fn set_model_scope(&self, session_id: &str, models: Vec<PiModelRef>) -> Res<PiNativeModelScope> {
        self.change(session_id, move |adapter, worker| async move {
            let changing = async {
                let native = |model: &PiModelRef| format!("{}/{}", model.provider, model.model_id);
                if let Some(unusable) = models.iter().map(native).find(|model| model.contains(',')) {
                    let text = format!("\"{unusable}\" cannot be scoped: Pi's --models list is comma-separated");
                    return Err(pi_native_rejected(text, "invalid", None));
                }
                if !models.is_empty() {
                    let available = adapter.native_models(&worker).await?;
                    let offered = |model: &PiModelRef| {
                        available.iter().any(|known| known.str_prop("provider") == Some(&model.provider) && known.str_prop("id") == Some(&model.model_id))
                    };
                    let unknown: Vec<String> = models.iter().filter(|model| !offered(model)).map(native).collect();
                    if !unknown.is_empty() {
                        return Err(pi_native_rejected(format!("Not available in Pi: {}", unknown.join(", ")), "model-unavailable", Some(unknown)));
                    }
                }
                // Stored in the Host's canonical form; only the shared codec turns it back into a native pair.
                let stored: Vec<String> = models.iter().map(|model| encode_pi_model(&model.provider, &model.model_id)).collect();
                adapter.store.set_scoped_models(&stored).await?;
                // The scope is a startup flag; other live sessions of this Bot pick it up when their process next starts.
                let restarted = adapter.restart_worker(&worker).await?;
                adapter.describe_scope(&restarted).await
            };
            adapter.exclusive(&worker, "changing the model scope", changing).await
        })
        .await
    }

    async fn set_native_global_setting(&self, session_id: &str, setting: PiNativeGlobalSetting) -> Res {
        let request = match setting {
            PiNativeGlobalSetting::SteeringMode(mode) => json!({ "type": "set_steering_mode", "mode": mode }),
            PiNativeGlobalSetting::FollowUpMode(mode) => json!({ "type": "set_follow_up_mode", "mode": mode }),
            PiNativeGlobalSetting::AutoCompaction(enabled) => json!({ "type": "set_auto_compaction", "enabled": enabled }),
            PiNativeGlobalSetting::AutoRetry(enabled) => json!({ "type": "set_auto_retry", "enabled": enabled }),
        };
        self.change(session_id, move |adapter, worker| async move {
            adapter.ask(&worker, request).await?;
            adapter.refresh_state(&worker).await?;
            adapter.publish_state(&worker);
            Ok(())
        })
        .await
    }
}

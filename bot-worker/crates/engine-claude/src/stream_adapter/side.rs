//! Native side questions and isolated answers.
use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{
    AdapterResponse, IsolatedAnswerInput, IsolatedAnswerResult, OpenSideInput, SideAttachments, SideCapability, SideMessage, SideReadOnly, SideResidue,
    SideSession,
};
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::side_attachments::{AttachmentMode, side_attachment_prompt};
use tb_engine_kit::{ChildProcess, Env, SpawnOptions};
use tb_js::hash::uuid;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, bail};
use tb_state::logical_session::is_logical_session_id;

use super::ClaudeStreamAdapter;
use super::types::*;
use crate::instructions_file::{ClaudeFileName, create_claude_instructions_file};
use crate::isolated_answer::{ClaudeIsolatedAnswer, isolated_answer_error, run_claude_isolated_answer};
use crate::side_question::{
    ClaudeSideExchange, ClaudeSideProcess, ClaudeSideQuestionChannel, SIDE_CHANNEL_CLOSED, SideProcessArgs, bounded_side_history, claude_side_process_args,
    resolve_claude_config_dir,
};

/// A parent turn always has a live worker, and the native side question
/// reads that worker's live messages; without one there is no live turn.
/// side_question takes one string and has no tools: UTF-8 text can be
/// inlined, images and binary documents cannot reach the model.
pub(super) const SIDE_CAPABILITY: SideCapability = SideCapability {
    native_context: true,
    concurrent: true,
    read_only: SideReadOnly::NoTools,
    inherits_tools: false,
    delivery: false,
    residue: SideResidue::None,
    sees_in_progress_turn: true,
    attachments: Some(SideAttachments { images: false, any_file: false, paths: false }),
};

struct Side {
    adapter: ClaudeStreamAdapter,
    source_session_id: String,
    fork_session_id: String,
    workspace_path: Option<String>,
    life: AbortController,
    history: RefCell<Vec<ClaudeSideExchange>>,
    own: RefCell<Option<ClaudeSideProcess>>,
}

impl Side {
    fn check_alive(&self) -> Res {
        if self.life.signal().is_aborted() { Err(JsError::new("expired")) } else { Ok(()) }
    }

    fn live_parent(&self) -> Option<WorkerRef> {
        let worker = self.adapter.worker(&self.source_session_id)?;
        (!worker.retired.get() && worker.session().as_deref() == Some(&self.source_session_id)).then_some(worker)
    }

    async fn isolated(&self) -> Res<ClaudeSideProcess> {
        let own = self.own.read();
        if let Some(own) = own {
            if !own.exited() {
                return Ok(own);
            }
            // Clean the exited fork before its generated session ID is reused.
            own.dispose().await?;
        }
        let own = self.adapter.start_side_process(&self.source_session_id, &self.fork_session_id, self.workspace_path.as_deref()).await?;
        *self.own.borrow_mut() = Some(own.clone());
        if self.life.signal().is_aborted() {
            own.dispose().await?;
            bail!("expired");
        }
        Ok(own)
    }

    async fn ask(&self, turn: SideMessage) -> Res<AdapterResponse> {
        self.check_alive()?;
        if self.adapter.is_destroyed() {
            bail!("expired");
        }
        let signal = AbortSignal::any([turn.abort_signal.clone(), self.life.signal()]);
        if turn.attachments.iter().any(|file| file.kind != "text") {
            bail!("attachment_unsupported");
        }
        // History keeps the inlined text so follow-ups can still refer to it.
        let question = side_attachment_prompt(&turn.text, &turn.attachments, AttachmentMode { paths: false, native: &[] });
        let ask = |channel: &ClaudeSideQuestionChannel| {
            let history = self.history.borrow();
            channel.ask(&question, &history, &signal)
        };
        let answer = match self.live_parent() {
            Some(parent) => {
                let channel = parent
                    .side
                    .borrow_mut()
                    .get_or_insert_with(|| {
                        let (adapter, worker) = (self.adapter.downgrade(), Rc::downgrade(&parent));
                        ClaudeSideQuestionChannel::new(move |payload| {
                            if let (Some(adapter), Some(worker)) = (adapter.upgrade(), worker.upgrade()) {
                                adapter.write_json(&worker, &payload);
                            }
                        })
                    })
                    .clone();
                match ask(&channel).await {
                    // The parent worker stopped or restarted underneath a tool-less
                    // question; ask it again in an isolated fork instead of failing.
                    Err(error) if error.is(SIDE_CHANNEL_CLOSED) && !signal.is_aborted() => None,
                    result => Some(result?),
                }
            }
            None => None,
        };
        let text = match answer {
            Some(text) => text,
            None => {
                let own = self.isolated().await?;
                ask(own.channel()).await?
            }
        };
        self.check_alive()?;
        let mut history = self.history.take();
        history.push(ClaudeSideExchange { question, response: text.clone() });
        *self.history.borrow_mut() = bounded_side_history(&history).to_vec();
        Ok(AdapterResponse { text, ..AdapterResponse::default() })
    }

    async fn close(&self) -> Res {
        if self.life.signal().is_aborted() {
            return Ok(());
        }
        self.life.abort();
        self.history.take();
        let own = self.own.read();
        match own {
            Some(own) => own.dispose().await,
            None => Ok(()),
        }
    }
}

struct ClaudeSideSession(Rc<Side>);

#[async_trait(?Send)]
impl SideSession for ClaudeSideSession {
    fn native_id(&self) -> &str {
        &self.0.fork_session_id
    }

    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let side = self.0.clone();
        Promise::start(async move { side.ask(input).await }).await
    }

    async fn dispose(&self) -> Res {
        let side = self.0.clone();
        Promise::start(async move { side.close().await }).await
    }
}

impl ClaudeStreamAdapter {
    /// Native Claude Code side questions. They are answered from the parent
    /// session's context with no tools and are never written to its transcript.
    /// A live parent worker answers them alongside its turn; otherwise an isolated
    /// `--fork-session --no-session-persistence` process does. Side cancellation
    /// sends `control_cancel_request` and never stops or restarts a parent worker.
    pub(super) fn open_side(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        if input.source_session_id.is_empty() || is_logical_session_id(&input.source_session_id) {
            bail!("no_main_session");
        }
        if self.is_destroyed() {
            bail!("expired");
        }
        tb_js::abort::check(input.abort_signal.as_ref())?;
        Ok(Rc::new(ClaudeSideSession(Rc::new(Side {
            adapter: self.clone(),
            source_session_id: input.source_session_id,
            fork_session_id: uuid(),
            workspace_path: input.workspace_override.or_else(|| self.options.workspace_path.clone()),
            life: AbortController::new(),
            history: RefCell::default(),
            own: RefCell::default(),
        }))))
    }

    /// Uses this Bot's sign-in, model and effort only; its instructions, memory,
    /// permissions, workspace and sessions are never read.
    pub(super) async fn answer_alone(&self, input: IsolatedAnswerInput) -> Res<IsolatedAnswerResult> {
        if self.is_destroyed() {
            return Err(isolated_answer_error("cancelled", None));
        }
        let options = self.load_engine_options().await?;
        let input = IsolatedAnswerInput { abort_signal: AbortSignal::any([input.abort_signal, self.isolated_answers.signal()]), ..input };
        let spawn = |args: Vec<String>, cwd: String, env: Env| self.spawn_claude(args, Some(cwd), env);
        run_claude_isolated_answer(ClaudeIsolatedAnswer {
            input: &input,
            spawn: &spawn,
            env: &self.child_env,
            model: options.model.as_deref(),
            effort: options.effort.as_deref(),
            timeout_ms: None,
        })
        .await
    }

    pub(super) fn spawn_claude(&self, args: Vec<String>, cwd: Option<String>, env: Env) -> Res<ChildProcess> {
        let (command, args) = build_command_invocation(&self.executable, &args, self.options.platform);
        (self.spawn)(&command, &args, SpawnOptions { cwd, env: Some(env), windows_hide: true, ..SpawnOptions::default() })
    }

    async fn start_side_process(&self, source_session_id: &str, fork_session_id: &str, workspace_path: Option<&str>) -> Res<ClaudeSideProcess> {
        let options = self.load_engine_options().await?;
        let instructions_file = create_claude_instructions_file(self.load_instructions().await.as_deref(), ClaudeFileName::Instructions).await?;
        let args = claude_side_process_args(&SideProcessArgs {
            source_session_id,
            fork_session_id,
            effort: options.effort.as_deref(),
            model: options.model.as_deref(),
            workspace_path,
            append_system_prompt_file: instructions_file.as_ref().map(|file| file.path.as_str()),
        });
        let child = match self.spawn_claude(args, workspace_path.map(str::to_owned), (*self.child_env).clone()) {
            Ok(child) => child,
            Err(error) => {
                if let Some(file) = instructions_file {
                    let _ = file.cleanup().await;
                }
                return Err(error);
            }
        };
        // Two questions at once in one side session have a process each, under the same session ID.
        let key = uuid();
        let (adapter, own_key, file) = (self.downgrade(), key.clone(), RefCell::new(instructions_file));
        let on_exit = move || {
            if let Some(adapter) = adapter.upgrade() {
                let ended = adapter.side_processes.borrow_mut().shift_remove(&own_key);
                drop(ended);
            }
            if let Some(file) = file.take() {
                tb_js::promise::spawn_quiet(async move { file.cleanup().await });
            }
        };
        let config_dir = resolve_claude_config_dir(&self.child_env, self.options.platform);
        let side = ClaudeSideProcess::new(child, config_dir, fork_session_id.to_owned(), Some(Box::new(on_exit)));
        self.side_processes.borrow_mut().insert(key, side.clone());
        Ok(side)
    }
}

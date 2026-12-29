//! Native goals. They run beside ordinary turns, so controls must not wait
//! behind one, and none may change a binding the user has since replaced.
use tb_core_api::BridgeWatchGoal;
use tb_engine_api::{ClearGoal, EngineStreamEvent, GoalWatchMode, IsCurrentSession, SetGoal, UpdateGoal, WatchGoal};
use tb_js::Promise;

use super::*;

fn scope_from(goal: &GoalScope) -> ConversationScope {
    ConversationScope { chat_id: goal.chat_id, message_thread_id: None, conversation_key: goal.conversation_key.clone() }
}

fn unavailable() -> JsError {
    JsError::new("Structured goal API is not available for this runtime")
}

fn binding_changed() -> JsError {
    JsError::new("Goal session binding changed")
}

fn only_goal(response: ThreadGoalResponse) -> ThreadGoalResponse {
    ThreadGoalResponse { goal: response.goal, session_id: None }
}

/// Publishes the goal's native session once.
struct Publication {
    bridge: EngineBridge,
    scope: ConversationScope,
    binds: bool,
    running: RefCell<Option<Promise<()>>>,
    confirmed: RefCell<Option<String>>,
    startup: Deferred<()>,
}

impl Publication {
    async fn publish(self: &Rc<Self>, session_id: &str) -> Res {
        let running = self.running.borrow().clone();
        let running = running.unwrap_or_else(|| {
            let (this, session_id) = (self.clone(), session_id.to_owned());
            let started = Promise::start(async move {
                if this.binds {
                    this.bridge.sessions().bind_session(&this.scope, &session_id).await?;
                }
                *this.confirmed.borrow_mut() = Some(session_id);
                this.startup.resolve(());
                Ok(())
            });
            *self.running.borrow_mut() = Some(started.clone());
            started
        });
        running.await
    }
}

impl EngineBridge {
    fn goal_session_is_current(&self, scope: &ConversationScope, session_id: &str, external: Option<IsCurrentSession>) -> IsCurrentSession {
        let (this, scope, session_id) = (self.clone(), scope.clone(), session_id.to_owned());
        Rc::new(move || {
            let (this, scope, session_id, external) = (this.clone(), scope.clone(), session_id.clone(), external.clone());
            Box::pin(async move {
                if !this.history_available(&scope).await {
                    return Ok(false);
                }
                if let Some(external) = external
                    && !external().await?
                {
                    return Ok(false);
                }
                Ok(this.still_bound(&scope, &session_id).await? && !this.shared().is_mutating(&session_id))
            })
        })
    }

    pub(super) async fn read_goal(&self, goal: GoalScope) -> Res<ThreadGoalResponse> {
        if !self.adapter().supports(Method::GetThreadGoal) {
            return Err(unavailable());
        }
        let Some(session_id) = self.sessions().get_existing_session(&scope_from(&goal)).await? else { return Ok(ThreadGoalResponse::default()) };
        // A status query must never change the conversation binding. Only native
        // setup publishes a session; a delayed read cannot undo /reset or /resume.
        self.adapter().get_thread_goal(&session_id, goal.workspace_override.as_deref()).await.map(only_goal)
    }

    pub(super) async fn set_goal(&self, goal: GoalScope, objective: &str, token_budget: Option<Option<u64>>) -> Res<ThreadGoalResponse> {
        if !self.adapter().supports(Method::SetThreadGoal) {
            return Err(unavailable());
        }
        let scope = scope_from(&goal);
        let lock_id = self.scope_lock_id(&scope).await?;
        let (this, change) = (self.clone(), SetGoal { objective: objective.to_owned(), token_budget, workspace_override: goal.workspace_override });
        let set = move || async move {
            let session_id = this.sessions().get_or_create_session(&scope).await?;
            let response = this.adapter().set_thread_goal(&session_id, change).await?;
            if let Some(session_id) = response.session_id.as_deref().filter(|id| !id.is_empty()) {
                this.sessions().bind_session(&scope, session_id).await?;
            }
            Ok(only_goal(response))
        };
        with_bridge_turn_lock(&lock_id, set, BridgeTurnLockOptions::default()).await
    }

    pub(super) async fn update_goal(&self, input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        if !self.adapter().supports(Method::UpdateThreadGoal) {
            bail!("Native goal controls are not available for this runtime");
        }
        let scope = scope_from(&input.scope);
        // Controls must reach a running goal without waiting behind an attached user
        // turn. The adapter serializes these against native goal initialization.
        let session = self.sessions().get_existing_session(&scope).await?;
        let expected = input.scope.session_id.as_ref().filter(|id| !id.is_empty());
        let Some(session_id) = session.filter(|session| expected.is_none_or(|expected| expected == session)) else {
            return Ok(ThreadGoalResponse::default());
        };
        let is_current_session = self.goal_session_is_current(&scope, &session_id, input.scope.is_current_session.clone());
        if !is_current_session().await? {
            return Err(binding_changed());
        }
        let change = UpdateGoal {
            is_current_session: Some(is_current_session),
            status: input.status,
            objective: input.objective,
            token_budget: input.token_budget,
            automatic: input.automatic,
            workspace_override: input.scope.workspace_override,
        };
        // Never rebind a stale control over a concurrent /reset or /resume.
        self.adapter().update_thread_goal(&session_id, change).await.map(only_goal)
    }

    pub(super) async fn watch_goal(&self, input: BridgeWatchGoal) -> Res<ThreadGoalResponse> {
        if !self.adapter().supports(Method::WatchThreadGoal) {
            return Err(unavailable());
        }
        let scope = scope_from(&input.scope);
        let replaces = !matches!(input.mode, Some(GoalWatchMode::Resume | GoalWatchMode::Observe));
        // Existing-goal controls must not wait behind an attached ordinary turn.
        // They observe the existing binding and never publish a new one.
        let pursuit = if replaces {
            let lock_id = self.scope_lock_id(&scope).await?;
            let this = self.clone();
            with_bridge_turn_lock(&lock_id, move || this.start_goal(scope, input, true), BridgeTurnLockOptions::default()).await?
        } else {
            self.clone().start_goal(scope, input, false).await?
        };
        pursuit.await
    }

    /// Holds the conversation lock only through native session establishment, so
    /// ordinary turns can continue while the goal runs in the background.
    async fn start_goal(self, scope: ConversationScope, input: BridgeWatchGoal, replaces: bool) -> Res<Promise<ThreadGoalResponse>> {
        self.sessions().assert_history_available(&scope).await?;
        abort::check(input.abort_signal.as_ref())?;
        let session = if replaces { Some(self.sessions().get_or_create_session(&scope).await?) } else { self.sessions().get_existing_session(&scope).await? };
        let expected = input.scope.session_id.as_ref().filter(|id| !id.is_empty());
        let Some(session_id) = session.filter(|session| expected.is_none_or(|expected| expected == session)) else {
            return Ok(Promise::resolved(ThreadGoalResponse::default()));
        };
        abort::check(input.abort_signal.as_ref())?;
        let publication = Rc::new(Publication {
            bridge: self.clone(),
            scope: scope.clone(),
            binds: replaces,
            running: RefCell::default(),
            confirmed: RefCell::default(),
            startup: Deferred::new(),
        });
        let external = input.scope.is_current_session.clone();
        let is_current_session = if replaces { external } else { Some(self.goal_session_is_current(&scope, &session_id, external)) };
        if let Some(check) = &is_current_session
            && !check().await?
        {
            return Err(binding_changed());
        }
        if self.shared().is_mutating(&session_id) {
            return Err(errors::history_busy());
        }
        let (observed, observer) = (publication.clone(), input.on_engine_event.clone());
        let watch = WatchGoal {
            source_message_id: input.source_message_id,
            is_current_session,
            mode: input.mode,
            objective: input.objective,
            token_budget: input.token_budget,
            workspace_override: input.scope.workspace_override,
            on_engine_event: Some(Rc::new(move |event| {
                let (publication, observer) = (observed.clone(), observer.clone());
                Promise::start(async move {
                    if let EngineStreamEvent::Session { session_id: Some(session_id) } = &event
                        && !session_id.is_empty()
                    {
                        publication.publish(session_id).await?;
                    }
                    match observer {
                        Some(observer) => observer(event).await,
                        None => Ok(()),
                    }
                })
            })),
            on_approval_request: input.on_approval_request,
            abort_signal: input.abort_signal,
        };
        let (adapter, startup) = (self.adapter().clone(), publication.startup.promise());
        let pursuit = Promise::start(async move {
            let result = async {
                let response = adapter.watch_thread_goal(&session_id, watch).await?;
                // Older adapters may only confirm their session in the final response.
                // Once published, never revive it over a later /reset or /resume.
                let published = publication.confirmed.borrow().is_some();
                if let Some(session_id) = response.session_id.as_deref().filter(|id| !published && !id.is_empty()) {
                    publication.publish(session_id).await?;
                }
                let confirmed = publication.confirmed.borrow().clone();
                Ok(ThreadGoalResponse { goal: response.goal, session_id: confirmed.or(response.session_id) })
            }
            .await;
            publication.startup.resolve(());
            result
        });
        startup.await?;
        Ok(pursuit)
    }

    pub(super) async fn clear_goal(&self, goal: GoalScope, automatic: bool) -> Res<bool> {
        if !self.adapter().supports(Method::ClearThreadGoal) {
            return Err(unavailable());
        }
        let scope = scope_from(&goal);
        let given = goal.session_id.filter(|id| !id.is_empty());
        let is_given = given.is_some();
        let session = match given {
            Some(session_id) => Some(session_id),
            None => self.sessions().get_existing_session(&scope).await?,
        };
        let Some(session_id) = session else { return Ok(false) };
        let is_current_session = (!is_given).then(|| self.goal_session_is_current(&scope, &session_id, goal.is_current_session));
        if let Some(check) = &is_current_session
            && !check().await?
        {
            return Err(binding_changed());
        }
        let clear = ClearGoal { workspace_override: goal.workspace_override, automatic, is_current_session };
        Ok(self.adapter().clear_thread_goal(&session_id, clear).await?.0)
    }
}

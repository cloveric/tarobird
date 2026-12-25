//! The conversation's own model and thinking choices, and dropping them.
use std::rc::Rc;

use tb_js::{Promise, Res, Value};

use super::Adapter;
use super::events::{UiSource, warning};
use super::is_thinking_level;
use super::settings::{Authorize, Restore, Runtime, SettingsScope, decode_model};
use super::state::Worker;
use crate::pi_native_types::{PI_NATIVE_UNCERTAIN, PiModelSource, pi_native_rejected};
use crate::pi_rpc_protocol::PiModelRef;
use crate::pi_session_store::{PiRecordPatch, pi_bot_default_fingerprint};

/// `None` drops the choice.
#[derive(Clone)]
pub(super) enum Choice {
    Model(Option<PiModelRef>),
    Thinking(Option<String>),
}

fn model_record(runtime: &Runtime, source: PiModelSource, bot_default: Option<&PiModelRef>) -> PiRecordPatch {
    vec![
        ("appliedBotModelDefault", Some(pi_bot_default_fingerprint(runtime.bot_model.as_deref(), None).into())),
        ("modelSource", Some(source.as_str().into())),
        ("botDefaultModel", bot_default.map(PiModelRef::to_value)),
    ]
}

fn thinking_default(runtime: &Runtime) -> (&'static str, Option<Value>) {
    ("appliedBotThinkingDefault", Some(pi_bot_default_fingerprint(None, runtime.bot_effort.as_deref()).into()))
}

fn thinking_record(runtime: &Runtime, bot_default: Option<&str>) -> PiRecordPatch {
    vec![thinking_default(runtime), ("botDefaultThinking", bot_default.map(Value::from)), ("thinkingBeforeBotDefault", None)]
}

impl Adapter {
    /// Set, or with `None` drop, the conversation's own model or thinking choice.
    /// Dropping applies at once and only to the field named: the model goes to
    /// the Bot default, or to Pi's own default when the Bot has none; the
    /// thinking level goes to the Bot effort, or stays when the Bot has none.
    pub(super) fn choose_for_session(self: &Rc<Self>, worker: &Rc<Worker>, choice: Choice, authorize: Option<Authorize>) -> Promise<()> {
        let (adapter, current) = (self.clone(), worker.clone());
        self.settings_task(worker, &worker.session_id(), true, authorize, move |scope| {
            Box::pin(async move {
                // The caller's check comes first, even when the value asked for is already in place:
                // a request that may not act must not change who is recorded as having chosen it either.
                scope.check().await?;
                adapter.apply_choice(&current, choice, &scope).await
            })
        })
    }

    async fn apply_choice(self: &Rc<Self>, worker: &Rc<Worker>, choice: Choice, scope: &SettingsScope) -> Res {
        // This explicit choice supersedes the Bot default already saved when it
        // starts. A later Bot change must still apply, and the other field remains
        // independent. Capture before any native write; only record after success.
        let runtime = self.load_runtime(None).await?;
        match choice {
            Choice::Model(Some(model)) => {
                self.set_model_exact(worker, &model, scope).await?;
                scope.record(model_record(&runtime, PiModelSource::Session, None)).await
            }
            Choice::Thinking(Some(level)) => {
                self.set_thinking_exact(worker, &level, scope).await?;
                // The conversation chose this level itself; clearing the Bot effort later must not undo it.
                scope.record(thinking_record(&runtime, None)).await
            }
            // Dropping a choice. Model and thinking level are independent: resetting one never moves the other.
            // Pi's `set_model` picks a level of its own (its per-model or default setting, then a clamp), so a
            // level that still follows the Bot is put back afterwards: the conversation never chose another one.
            Choice::Model(None) => {
                let record = self.store.record(scope.session_id()).await?;
                let bot_thinking = runtime.bot_effort.as_deref().filter(|_| record.text("botDefaultThinking").is_some());
                if let Some(bot_model) = &runtime.bot_model {
                    let reference = decode_model(bot_model)?;
                    self.set_model_exact(worker, &reference, scope).await?;
                    scope.record(model_record(&runtime, PiModelSource::BotDefault, Some(&reference))).await?;
                } else {
                    scope.check().await?;
                    if !self.restore_native_default(worker, scope, Restore::default()).await? {
                        let text = "Pi's default model is not available right now; the conversation keeps its current model";
                        return Err(pi_native_rejected(text, "model-unavailable", None));
                    }
                    scope.record(model_record(&runtime, PiModelSource::Native, None)).await?;
                }
                if let Some(level) = bot_thinking {
                    self.thinking_after_reset(worker, &runtime, level, scope).await;
                }
                Ok(())
            }
            Choice::Thinking(None) => match &runtime.bot_effort {
                Some(effort) => {
                    // Checked against the model the session runs now; an unsupported Bot effort is refused, never worked around by switching models.
                    self.set_thinking_exact(worker, effort, scope).await?;
                    scope.record(thinking_record(&runtime, Some(effort))).await
                }
                // No Bot effort to fall back to: the level stays; only the record of who chose it is cleared.
                None => scope.record(thinking_record(&runtime, None)).await,
            },
        }
    }

    /// The model reset is complete and recorded first; putting the level back is a second step whose
    /// failure is reported as such, never as an unknown outcome of the reset.
    async fn thinking_after_reset(self: &Rc<Self>, worker: &Rc<Worker>, runtime: &Runtime, level: &str, scope: &SettingsScope) {
        let put_back = async {
            if self.reapply_thinking(worker, level, scope).await? {
                scope.record(vec![thinking_default(runtime), ("botDefaultThinking", Some(level.into()))]).await?;
            }
            Res::Ok(())
        };
        if let Err(error) = put_back.await {
            let open = if error.is(PI_NATIVE_UNCERTAIN) { " (Pi did not confirm the change; check the level before changing it again)" } else { "" };
            let text = format!("The model was reset, but the Bot's {level} thinking level could not be applied{open}.");
            self.publish_ui(worker, warning(text), UiSource::Host);
        }
    }

    /// After a model change, put back the level that owns the thinking field. Pi chose one of its own on
    /// `set_model`. A level the new model does not offer is left to Pi, with a notice. True when the level is in place.
    async fn reapply_thinking(self: &Rc<Self>, worker: &Rc<Worker>, level: &str, scope: &SettingsScope) -> Res<bool> {
        if !is_thinking_level(level) {
            return Ok(false);
        }
        if worker.state.borrow().thinking_level.as_deref() == Some(level) {
            return Ok(true);
        }
        if !self.available_levels(worker).await?.iter().any(|known| known == level) {
            let now = worker.state.borrow().thinking_level.clone().unwrap_or_else(|| "its default".to_owned());
            self.publish_ui(worker, warning(format!("The model does not support the {level} thinking level; Pi selected {now}.")), UiSource::Host);
            return Ok(false);
        }
        self.write_thinking(worker, level, scope).await?;
        self.refresh_state(worker).await?;
        self.publish_state(worker);
        Ok(true)
    }
}

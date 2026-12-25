//! Connects the settings of `tb-config` with the engine programs, which are the
//! only ones to know their models, and with the core, which shows and changes
//! the settings from commands and cards.
use std::rc::Rc;

use tb_config::custom_catalog_max::verify_custom_codex_max;
use tb_config::effort_settings::{EffortRequest, effort_settings};
use tb_config::model_catalog::{ModelCatalogOptions, model_effort_choices, read_model_catalog};
use tb_config::model_settings::{ModelRequest, model_settings};
use tb_config::model_sources::{ModelSources, RpcCatalogAnswer};
use tb_config::omp_model_discovery::discover_omp_models;
use tb_config::speed_settings::{SpeedRequest, SpeedSessionBridge, speed_settings};
use tb_config::{ActiveTurns, DeepSeekRead};
use tb_core::settings::{OmpCatalog, Settings};
use tb_engine_api::{Effort, Engine};
use tb_engine_deepseek::deepseek_model_discovery::read_deep_seek_catalog;
use tb_engine_kit::env::Env;
use tb_engine_omp::omp_rpc_client::{OmpCatalogQuery, OmpLaunchSpec, query_omp_catalog};
use tb_engine_pi::pi_rpc_client::{PiCatalogQuery, PiLaunchSpec, query_pi_catalog};
use tb_js::promise::LocalFuture;
use tb_js::{Res, Value};

/// The model lists of Pi, OMP and DeepSeek Harness.
pub fn model_sources() -> ModelSources {
    ModelSources {
        pi: Rc::new(|query| {
            Box::pin(async move {
                let launch = PiLaunchSpec { command: query.command, args: Vec::new() };
                let extra_args = query.extra_args.into_iter().map(str::to_owned).collect();
                let found = query_pi_catalog(PiCatalogQuery { extra_args, ..PiCatalogQuery::new(launch, query.cwd, query.env) }).await?;
                let current = found.current.map(|current| (current.provider, current.model_id));
                Ok(RpcCatalogAnswer { models: found.models.into(), current, state: None })
            })
        }),
        omp: Rc::new(|query| {
            Box::pin(async move {
                let launch = OmpLaunchSpec { command: query.command, args: Vec::new() };
                let found = query_omp_catalog(OmpCatalogQuery { launch, cwd: query.cwd, env: query.env, ..Default::default() }).await?;
                Ok(RpcCatalogAnswer { models: found.models.into(), current: found.current, state: Some((*found.state).clone()) })
            })
        }),
        deepseek: Rc::new(|query| Box::pin(read_deep_seek_catalog(query))),
    }
}

/// The core only offers and applies choices between turns: `0` active turns.
fn no_turns() -> ActiveTurns {
    Rc::new(|| 0)
}

struct CoreSettings(ModelSources);

impl Settings for CoreSettings {
    fn model_settings(&self, state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>> {
        let sources = self.0.clone();
        Box::pin(async move {
            let request = ModelRequest {
                state_dir,
                engine,
                active_turns: no_turns(),
                patch,
                cancel: None,
                refresh: false,
                verified: None,
                deepseek: DeepSeekRead::Interactive,
                selected_opencode_model: None,
                env: None,
            };
            model_settings(&sources, request).await
        })
    }

    fn effort_settings(&self, state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>> {
        let sources = self.0.clone();
        Box::pin(async move {
            let request = EffortRequest { state_dir, engine, active_turns: no_turns(), patch, cancel: None, deepseek: DeepSeekRead::Interactive, env: None };
            effort_settings(&sources, request).await
        })
    }

    fn speed_settings(&self, state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>> {
        let sources = self.0.clone();
        Box::pin(async move { bot_speed(&sources, state_dir, engine, patch).await })
    }

    fn verify_custom_codex_max(&self, model: Option<String>, effort: Effort, cwd: Option<String>) -> LocalFuture<'static, bool> {
        Box::pin(async move { verify_custom_codex_max(model.as_deref(), Some(effort.as_str()), &Env::current(), cwd.as_deref()).await })
    }

    fn pi_efforts(&self, model: String, cwd: String) -> LocalFuture<'static, Res<Vec<String>>> {
        let sources = self.0.clone();
        Box::pin(async move {
            let found = read_model_catalog(&sources, Engine::Pi, &Env::current(), Some(&cwd), false, ModelCatalogOptions::default()).await?;
            Ok(model_effort_choices(Engine::Pi, &model, &found.choices).into_iter().map(str::to_owned).collect())
        })
    }

    fn omp_models(&self, cwd: String) -> LocalFuture<'static, Res<OmpCatalog>> {
        let omp = self.0.omp.clone();
        Box::pin(async move {
            let found = discover_omp_models(&omp, &Env::current(), Some(&cwd), false, None).await?;
            let models = found.models.iter().map(|model| (model.id.clone(), model.efforts.iter().map(|effort| (*effort).to_owned()).collect()));
            Ok(OmpCatalog { models: models.collect(), default_model: found.default_model.clone() })
        })
    }
}

async fn bot_speed(sources: &ModelSources, state_dir: String, engine: Engine, patch: Option<Value>) -> Res<Value> {
    let request = SpeedRequest {
        state_dir,
        engine,
        active_turns: no_turns(),
        patch,
        session_bridge: SpeedSessionBridge::default(),
        conversation_scoped: false,
        cancel: None,
        env: None,
    };
    speed_settings(sources, request).await
}

/// Called once, before the Bot can receive anything.
pub fn connect(sources: &ModelSources) {
    tb_gateway::platform_profile::connect();
    tb_core::settings::connect(Rc::new(CoreSettings(sources.clone())));
    tb_core::card_actions::connect_core_approvals();
    let sources = sources.clone();
    tb_cards::speed_settings::connect(Rc::new(move |state_dir, engine| {
        let sources = sources.clone();
        Box::pin(async move { bot_speed(&sources, state_dir, engine, None).await })
    }));
}

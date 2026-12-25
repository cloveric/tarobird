//! What this crate asks of the engine crates, which are built on top of it:
//! the model lists that only Pi, OMP and DeepSeek Harness themselves can give.
use std::rc::Rc;

use tb_engine_kit::Env;
use tb_js::promise::LocalFuture;
use tb_js::{Res, Value};

use crate::deepseek_config_source::DeepSeekConfigSource;
use crate::deepseek_models::DeepSeekModelCatalog;

/// How the RPC program of Pi or OMP is started to list its models. The reader
/// adds the arguments of a session that leaves nothing behind.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcCatalogQuery {
    /// Also the `launch.command` of the original, with no arguments of its own.
    pub command: String,
    pub extra_args: Vec<&'static str>,
    pub cwd: String,
    pub env: Env,
}

/// The answer of `queryPiCatalog` or `queryOmpCatalog`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RpcCatalogAnswer {
    /// The rows as the program sent them.
    pub models: Value,
    /// `(provider, model id)` of the model a new session starts with.
    pub current: Option<(String, String)>,
    /// OMP's `get_state`.
    pub state: Option<Value>,
}

pub type RpcCatalogReader = Rc<dyn Fn(RpcCatalogQuery) -> LocalFuture<'static, Res<RpcCatalogAnswer>>>;

/// Whether what was read still describes this program, profile and catalog.
pub type StillCurrent = Rc<dyn Fn() -> LocalFuture<'static, Res<bool>>>;

/// The arguments of `discoverDeepSeekModels`.
#[derive(Clone)]
pub struct DeepSeekCatalogQuery {
    pub env: Env,
    pub cwd: Option<String>,
    pub fresh: bool,
    /// The caller can wait: `deepSeekInteractiveCatalogTiming` applies too.
    pub interactive: bool,
    pub reread: bool,
    pub source: Option<DeepSeekConfigSource>,
    pub catalog_home: Option<String>,
    pub on_read: Option<Rc<dyn Fn(StillCurrent)>>,
}

pub type DeepSeekCatalogReader = Rc<dyn Fn(DeepSeekCatalogQuery) -> LocalFuture<'static, Res<DeepSeekModelCatalog>>>;

#[derive(Clone)]
pub struct ModelSources {
    /// `queryPiCatalog` of `src/codex/pi-rpc-client.ts`
    pub pi: RpcCatalogReader,
    /// `queryOmpCatalog` of `src/codex/omp-rpc-client.ts`
    pub omp: RpcCatalogReader,
    /// `discoverDeepSeekModels` of `src/runtime/deepseek-model-discovery.ts`
    pub deepseek: DeepSeekCatalogReader,
}

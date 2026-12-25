//! Helpers for the tests inside this crate.
use std::future::Future;
use std::rc::Rc;

use tb_engine_kit::Env;
use tb_js::json::{ValueExt, stringify};
use tb_js::{Res, Value, bail, json};

use crate::config_text::as_javascript;
use crate::deepseek_models::DeepSeekModelCatalog;
use crate::model_sources::{DeepSeekCatalogReader, ModelSources, RpcCatalogAnswer, RpcCatalogReader};

pub struct Temp(String);

impl Temp {
    pub fn path(&self) -> &str {
        &self.0
    }
    pub fn join(&self, name: &str) -> String {
        tb_js::path::join(&[&self.0, name])
    }
    /// Writes a file, with its directories.
    pub fn write(&self, name: &str, text: &str) -> String {
        let path = self.join(name);
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.join(name)).unwrap()
    }
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.0).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn temp(name: &str) -> Temp {
    let path = tb_js::path::join(&[&tb_js::path::tmp(), &format!("tb-config-{name}-{}", tb_js::hash::uuid())]);
    std::fs::create_dir_all(&path).unwrap();
    // macOS keeps its temporary directory behind a symlink.
    Temp(std::fs::canonicalize(&path).map(tb_js::path::plain).unwrap().to_string_lossy().into_owned())
}

/// Runs a test the way the worker runs: one thread with a local task set.
pub fn local<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

pub fn env(entries: &[(&str, &str)]) -> Env {
    entries.iter().copied().collect()
}

/// Without the difference between `10` and `10.0`, or between key orders.
pub fn plain(value: Value) -> Value {
    tb_js::json::parse(&stringify(&as_javascript(&value))).unwrap()
}

/// `{ ok }` or `{ error }`, as the generators write it.
pub fn outcome(result: Res<Value>) -> Value {
    result.map_or_else(|error| json!({ "error": format!("{}: {}", error.name(), error.message()) }), |value| json!({ "ok": value }))
}

/// Fake programs for every engine: `vectors/config-engine.mjs`.
pub struct Programs {
    pub root: Temp,
    pub env: Env,
}

impl Programs {
    pub fn new(plan: &Value, files: &Value) -> Self {
        let root = temp("programs");
        std::fs::create_dir_all(root.join("work")).unwrap();
        for (name, text) in files.as_object().into_iter().flatten() {
            root.write(name, text.as_str().unwrap());
        }
        root.write("plan.json", &stringify(plan));
        let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/config-engine.mjs");
        let home = root.join("home");
        let path = std::env::var("PATH").unwrap();
        let mut env = env(&[
            ("PATH", &path),
            ("HOME", &home),
            ("USERPROFILE", &home),
            ("CODEX_HOME", &root.join("home/.codex")),
            ("FAKE_ENGINE", &root.join("plan.json")),
        ]);
        for name in ["CODEX", "CLAUDE", "ANTIGRAVITY", "OPENCODE", "PI", "OMP"] {
            env.set(format!("{name}_EXECUTABLE"), fake);
        }
        Self { root, env }
    }
    /// The directory of a Bot; the programs keep their own files in its `home`.
    pub fn bot(plan: &Value, files: &Value, fill: impl Fn(&Value, &str) -> Value) -> Self {
        let mut programs = Self::new(plan, &Value::Null);
        std::fs::remove_dir(programs.root.join("work")).unwrap();
        std::fs::remove_file(programs.root.join("plan.json")).unwrap();
        for (name, text) in fill(files, programs.root.path()).as_object().unwrap() {
            programs.root.write(name, text.as_str().unwrap());
        }
        let plan_file = programs.root.write("home/plan.json", &stringify(plan));
        programs.env.set("FAKE_ENGINE", plan_file);
        if plan.prop("off").is_some() {
            programs.env.set("TAROBOT_MODEL_DISCOVERY", "0");
        }
        programs
    }
    /// What the programs were asked, one JSON text a line.
    pub fn log(&self) -> String {
        let log = std::fs::read_to_string(self.root.join("plan.json.log")).unwrap_or_default().replace(self.root.path(), "$R");
        tb_js::re!(r#""[^"]*/tarobird-opencode-catalog-[^"]*""#).replace_all(&log, r#""$$T""#)
    }
}

/// `queryPiCatalog`, `queryOmpCatalog`: the plan's answer, without a process.
fn rpc_reader(omp: bool) -> RpcCatalogReader {
    Rc::new(move |query| {
        Box::pin(async move {
            assert_eq!(query.extra_args, if omp { vec![] } else { vec!["--no-mcp"] });
            if !std::path::Path::new(&query.cwd).is_dir() {
                bail!("could not be started");
            }
            let plan = tb_js::json::parse(&std::fs::read_to_string(query.env.get("FAKE_ENGINE").unwrap()).unwrap()).unwrap();
            let Some(rpc) = plan.prop("rpc") else { bail!("exited during startup") };
            let state = rpc.prop("state").cloned().unwrap_or_else(|| json!({}));
            let part = |key: &str| state.prop("model")?.str_prop(key).filter(|part| !part.is_empty()).map(str::to_owned);
            let current = part("provider").zip(part("id")).filter(|(provider, id)| omp || (provider != "unknown" || id != "unknown"));
            Ok(RpcCatalogAnswer { models: rpc.prop("models").cloned().unwrap_or_default(), current, state: omp.then_some(state) })
        })
    })
}

/// Pi and OMP answer the plan; DeepSeek gives what `deepseek` returns.
pub fn sources_with(deepseek: DeepSeekCatalogReader) -> ModelSources {
    ModelSources { pi: rpc_reader(false), omp: rpc_reader(true), deepseek }
}

pub fn sources() -> ModelSources {
    sources_with(Rc::new(|_| Box::pin(async { Ok(DeepSeekModelCatalog::unavailable(None)) })))
}

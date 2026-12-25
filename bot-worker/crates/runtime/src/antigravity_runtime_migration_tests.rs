//! From `tests/legacy-antigravity-runtime.test.ts`: the part that concerns the
//! migration. The original test runs a synthetic CLI; here the probes answer
//! what that CLI makes them say.
use std::cell::RefCell;

use tb_js::obj;

use super::*;
use crate::testing::{Temp, local};

/// What a probe was asked, and what happens to the settings meanwhile.
struct Probes {
    version: &'static str,
    resume: &'static str,
    calls: RefCell<Vec<String>>,
    meanwhile: Option<(String, Value)>,
}

impl Probes {
    fn new(version: &'static str, resume: &'static str) -> Self {
        Self { version, resume, calls: RefCell::default(), meanwhile: None }
    }
}

#[async_trait(?Send)]
impl AntigravityProbes for Probes {
    fn resolve_antigravity_executable(&self, env: &Env) -> String {
        env.get("ANTIGRAVITY_EXECUTABLE").unwrap_or("agy").to_owned()
    }
    async fn probe_antigravity_acp_version(&self, executable: &str, _: &Env) -> &'static str {
        self.calls.borrow_mut().push(format!("version {executable}"));
        self.version
    }
    async fn probe_antigravity_acp_resume(&self, executable: &str, _: &Env, mode: ApprovalMode) -> &'static str {
        self.calls.borrow_mut().push(format!("resume {executable} {}", mode.as_str()));
        if let Some((path, config)) = &self.meanwhile {
            std::fs::write(path, json::stringify(config)).unwrap();
        }
        self.resume
    }
}

fn legacy() -> Value {
    obj! { "engine": "antigravity", "approvalMode": "full-auto", "locale": "en", "workspacePath": "/fixture/workspace", "model": "fixture-model", "effort": "high" }
}
fn with(mut config: Value, key: &str, value: impl Into<Value>) -> Value {
    config.as_object_mut().unwrap().insert(key.to_owned(), value.into());
    config
}
fn spec() -> Value {
    obj! { "requestId": "fixture_legacy", "name": "Fixture", "engine": "antigravity", "workspace": "/fixture/workspace", "model": "", "effort": "" }
}

fn bot(config: &Value, spec: &Value) -> Temp {
    let state = Temp::new();
    state.write("config.json", json::stringify(config));
    state.write("managed-bot-spec.json", json::stringify(spec));
    state
}

fn migrate(state: &Temp, probes: &Probes) -> (Value, Vec<String>) {
    let env = Env::from_iter([("ANTIGRAVITY_EXECUTABLE".to_owned(), "/fixture/agy".to_owned())]);
    local(migrate_managed_legacy_antigravity_runtime(state.path(), &env, probes)).unwrap();
    (json::parse(&state.read("config.json")).unwrap(), probes.calls.take())
}

#[test]
fn a_runtime_that_cannot_resume_defers_the_move() {
    for (version, resume, asked) in [
        ("unsupported", SUPPORTED, 1),
        ("unavailable", SUPPORTED, 1),
        ("timed_out", SUPPORTED, 1),
        (SUPPORTED, "resume_unsupported", 2),
        (SUPPORTED, "timed_out", 2),
    ] {
        let state = bot(&legacy(), &spec());
        let before = state.read("config.json");
        let (_, calls) = migrate(&state, &Probes::new(version, resume));
        assert_eq!(state.read("config.json"), before);
        assert_eq!(calls.len(), asked, "{version} {resume}");
    }
}

#[test]
fn an_ordinary_bot_moves_to_acp_and_keeps_its_other_settings() {
    let state = bot(&legacy(), &spec());
    let (config, calls) = migrate(&state, &Probes::new(SUPPORTED, SUPPORTED));
    assert_eq!(config, with(legacy(), "antigravityRuntime", "acp"));
    assert_eq!(calls, ["version /fixture/agy", "resume /fixture/agy full-auto"]);
    // Once moved there is nothing to ask.
    let (_, calls) = migrate(&state, &Probes::new(SUPPORTED, SUPPORTED));
    assert!(calls.is_empty());
}

#[test]
fn normal_mode_moves_with_the_approval_before_each_turn() {
    let normal = with(legacy(), "approvalMode", "normal");
    let (config, calls) = migrate(&bot(&normal, &spec()), &Probes::new(SUPPORTED, SUPPORTED));
    assert_eq!(config, with(with(normal, "antigravityRuntime", "acp"), "antigravityAcpLegacyTurnApproval", true));
    // The saved session is probed the way it will run.
    assert_eq!(calls, ["version /fixture/agy", "resume /fixture/agy full-auto"]);
}

#[test]
fn an_explicit_runtime_a_role_or_another_engine_stays_as_it_is() {
    let codex = with(legacy(), "engine", "codex");
    let cases = [
        (with(legacy(), "antigravityRuntime", "print"), spec()),
        (with(legacy(), "role", "dispatcher"), with(spec(), "role", "dispatcher")),
        // A worker names its role in its specification only.
        (legacy(), with(spec(), "role", "worker")),
        (codex, spec()),
        // Not a specification the App wrote.
        (legacy(), with(spec(), "name", "")),
        (legacy(), Value::Null),
    ];
    for (config, spec) in cases {
        let state = bot(&config, &spec);
        let before = state.read("config.json");
        let (_, calls) = migrate(&state, &Probes::new(SUPPORTED, SUPPORTED));
        assert_eq!(state.read("config.json"), before);
        assert!(calls.is_empty(), "{config} {spec}");
    }
}

#[test]
fn unreadable_files_move_nothing() {
    let state = bot(&legacy(), &spec());
    for (name, text) in [("managed-bot-spec.json", "{bad"), ("config.json", "{bad")] {
        state.write(name, text);
        let env = Env::default();
        let probes = Probes::new(SUPPORTED, SUPPORTED);
        local(migrate_managed_legacy_antigravity_runtime(state.path(), &env, &probes)).unwrap();
        assert!(probes.calls.take().is_empty());
        assert_eq!(state.read(name), text);
    }
}

#[test]
fn a_change_made_while_probing_wins() {
    let changes = [with(legacy(), "antigravityRuntime", "print"), with(legacy(), "approvalMode", "normal"), with(legacy(), "engine", "codex")];
    for changed in changes {
        let state = bot(&legacy(), &spec());
        let probes = Probes { meanwhile: Some((state.join("config.json"), changed.clone())), ..Probes::new(SUPPORTED, SUPPORTED) };
        let (config, calls) = migrate(&state, &probes);
        assert_eq!(config, changed);
        assert_eq!(calls.len(), 2);
    }
    // Any other change is kept together with the move.
    let state = bot(&legacy(), &spec());
    let changed = with(legacy(), "model", "other-model");
    let probes = Probes { meanwhile: Some((state.join("config.json"), changed.clone())), ..Probes::new(SUPPORTED, SUPPORTED) };
    assert_eq!(migrate(&state, &probes).0, with(changed, "antigravityRuntime", "acp"));
}

//! Replays what `bot-worker/vectors/config-settings.ts` recorded from the
//! original: a few steps on the files of one Bot, with the same fake programs.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{Effort, Engine, ObservedSpeed, SettingsCancellation, SpeedFailure, SpeedTier};
use tb_js::json::ValueExt;
use tb_js::{AbortController, JsError, Res, Value, json, re};

use crate::chrome_settings::chrome_settings;
use crate::deepseek_models::DeepSeekCatalogFailure;
use crate::effort_settings::{EffortRequest, effort_settings};
use crate::files::now_ms;
use crate::model_catalog::{ModelCatalogRead, PreparedDeepSeekCatalog};
use crate::model_choice::{CatalogStatus, ModelChoice};
use crate::model_settings::{CodexPickerCatalogRead, ModelRequest, model_settings};
use crate::permissions_settings::permission_settings;
use crate::persona_settings::persona_settings;
use crate::settings::{ActiveTurns, DeepSeekRead};
use crate::speed_settings::{ApplySpeed, GetSpeed, SpeedRequest, SpeedSessionBridge, speed_settings};
use crate::testing::{Programs, local, outcome, plain, sources};
use crate::workspace_settings::workspace_settings;

/// Longer than a persona may be; `$L` in the recording.
const LONG: usize = 40_000;

thread_local!(static VECTORS: Value = tb_js::json::parse(include_str!("../../../vectors/config-settings.json")).unwrap());

/// Random texts get numbers in the order they turn up in one case.
#[derive(Default)]
struct Names(Vec<String>);

impl Names {
    fn normal(&mut self, value: &Value, root: &str, exact: bool) -> Value {
        let text = tb_js::json::stringify(value).replace(root, "$R").replace(&"p".repeat(LONG), "$L");
        if exact {
            return tb_js::json::parse(&text).unwrap();
        }
        let stale = "a".repeat(64);
        let mut number = |kind: &str, found: &str| {
            let known = self.0.iter().position(|name| name == found).unwrap_or_else(|| {
                self.0.push(found.to_owned());
                self.0.len() - 1
            });
            format!("{kind}{known}")
        };
        let text =
            re!("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").replace_all_with(&text, |found| number("U", found.get(0).unwrap_or_default()));
        let text = re!(r#"(?<=")[0-9a-f]{64}(?=")"#).replace_all_with(&text, |found| match found.get(0).unwrap_or_default() {
            found if found == stale => stale.clone(),
            found => number("H", found),
        });
        tb_js::json::parse(&text).unwrap()
    }
}

/// The Bot's files with their texts.
fn files(root: &str, below: &str, found: &mut serde_json::Map<String, Value>) {
    let mut entries: Vec<_> = std::fs::read_dir(tb_js::path::join(&[root, below])).unwrap().map(|entry| entry.unwrap()).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = tb_js::path::join(&[below, &entry.file_name().to_string_lossy()]);
        if name == "home" {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            files(root, &name, found);
        } else {
            found.insert(name, String::from_utf8(std::fs::read(entry.path()).unwrap()).unwrap().into());
        }
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}

fn choices(value: &Value) -> Vec<ModelChoice> {
    let known = |effort: &Value| Effort::from_name(effort.as_str().unwrap()).map_or("", Effort::as_str);
    let row = |row: &Value| ModelChoice {
        id: text(row, "id").unwrap(),
        label: text(row, "label"),
        provider: text(row, "provider"),
        model_id: text(row, "modelId"),
        efforts: row.arr_prop("efforts").unwrap().iter().map(known).collect(),
    };
    value.arr_prop("choices").unwrap().iter().map(row).collect()
}

/// `EngineObservedSpeedState`, from what a session is said to have answered.
fn observed(value: &Value) -> ObservedSpeed {
    let tier = |key: &str| value.str_prop(key).and_then(SpeedTier::from_name);
    let status = |status: &str| ["active", "off", "fallback", "unverified"].into_iter().find(|known| *known == status);
    ObservedSpeed {
        model: text(value, "model"),
        configured: tier("configured"),
        effective: tier("effective"),
        effective_status: value.str_prop("effectiveStatus").and_then(status),
        reason: text(value, "reason"),
        reason_code: text(value, "reasonCode"),
        service_tiers: value.arr_prop("serviceTiers").map(|tiers| tiers.iter().map(|tier| tier.as_str().unwrap().to_owned()).collect()),
        service_tier_cost: value.obj_prop("serviceTierCost").map(|costs| costs.iter().map(|(tier, cost)| (tier.clone(), cost.as_f64().unwrap())).collect()),
        slow_mode_supported: value.bool_prop("slowModeSupported"),
        fast_mode_state_on: value.str_prop("fastModeState").map(|state| state == "on"),
        fast_mode_disabled_reason: text(value, "fastModeDisabledReason"),
        fast_mode_supported: value.bool_prop("fastModeSupported"),
        fast_mode_enabled: value.bool_prop("fastModeEnabled"),
        fast_mode_active: value.bool_prop("fastModeActive"),
        live: value.bool_prop("live") == Some(true),
        supports_ultrafast_command: value.bool_prop("supportsUltrafastCommand"),
        ..ObservedSpeed::default()
    }
}

/// The error names of `SpeedFailure` are constants.
fn failure(value: &Value) -> SpeedFailure {
    let error = ["speed_session_busy", "speed_apply_failed"].into_iter().find(|error| value.str_prop("error") == Some(error)).unwrap();
    SpeedFailure { error, detail: text(value, "detail") }
}

/// What a step gives the settings function besides its patch.
struct Tools {
    active: ActiveTurns,
    cancel: Option<SettingsCancellation>,
    commits: Rc<Cell<[i64; 2]>>,
    used: Rc<RefCell<Vec<Value>>>,
}

fn tools(step: &Value) -> Tools {
    let controller = AbortController::new();
    let stop = || JsError::new("gateway_call_timeout");
    let counts: Vec<usize> = step.arr_prop("active").map_or_else(|| vec![0], |counts| counts.iter().map(|count| count.as_f64().unwrap() as usize).collect());
    let (abort_at, calls, stopped) = (step.prop("abortAt").and_then(Value::as_f64).map(|at| at as usize), Cell::new(0), controller.clone());
    let active: ActiveTurns = Rc::new(move || {
        calls.set(calls.get() + 1);
        if abort_at == Some(calls.get()) {
            stopped.abort_with(stop());
        }
        counts[(calls.get() - 1).min(counts.len() - 1)]
    });
    let kind = step.str_prop("cancel");
    // The original replaces a reason that is no error by this one.
    if matches!(kind, Some("aborted" | "reason")) {
        controller.abort_with(stop());
    }
    let commits = Rc::new(Cell::new([0, 0]));
    let cancel = (kind.is_some() || abort_at.is_some()).then(|| {
        let (counted, late, stopped) = (commits.clone(), kind == Some("late"), controller.clone());
        let on_commit_start = Rc::new(move || {
            counted.set([counted.get()[0] + 1, counted.get()[1]]);
            if late {
                stopped.abort_with(stop());
            }
            let counted = counted.clone();
            Box::new(move || counted.set([counted.get()[0], counted.get()[1] + 1])) as Box<dyn FnOnce()>
        });
        SettingsCancellation {
            signal: Some(controller.signal()),
            deadline_at: Some(now_ms() + if kind == Some("expired") { -1 } else { 600_000 }),
            on_commit_start: Some(on_commit_start),
        }
    });
    Tools { active, cancel, commits, used: Rc::default() }
}

impl Tools {
    /// Gives the listed answers one after the other, and then the last one again.
    fn answers(&self, value: &Value) -> impl Fn() -> bool + use<> {
        let values: Vec<bool> = value.arr_prop("current").unwrap().iter().map(|value| value == true).collect();
        let (used, asked) = (self.used.clone(), Cell::new(0));
        move || {
            used.borrow_mut().push("current".into());
            asked.set(asked.get() + 1);
            values[(asked.get() - 1).min(values.len() - 1)]
        }
    }
    fn verified(&self, step: &Value) -> Option<CodexPickerCatalogRead> {
        let read = step.prop("verified")?;
        let answers = self.answers(read);
        Some(CodexPickerCatalogRead {
            choices: choices(read),
            revision: text(read, "revision").unwrap(),
            needs_refresh: read.bool_prop("needsRefresh") == Some(true),
            current: Rc::new(move || {
                let answer = answers();
                Box::pin(async move { Ok(answer) })
            }),
        })
    }
    fn deepseek(&self, step: &Value) -> DeepSeekRead {
        let Some(read) = step.prop("prepared") else { return DeepSeekRead::Interactive };
        let Some(catalog) = read.prop("catalog") else { return DeepSeekRead::Short };
        let answers = self.answers(read);
        let status = [CatalogStatus::Ready, CatalogStatus::NoModels, CatalogStatus::Unavailable]
            .into_iter()
            .find(|status| Some(status.as_str()) == catalog.str_prop("status"));
        DeepSeekRead::Prepared(Rc::new(PreparedDeepSeekCatalog {
            catalog: Rc::new(ModelCatalogRead {
                choices: choices(catalog),
                status,
                answered: status != Some(CatalogStatus::Unavailable),
                deepseek_source_unavailable: false,
                failure_reason: catalog.prop("failureReason").is_some().then_some(DeepSeekCatalogFailure::Timeout),
            }),
            current: Rc::new(move |_, _| {
                let answer = answers();
                Box::pin(async move { Ok(answer) })
            }),
        }))
    }
    fn bridge(&self, step: &Value) -> SpeedSessionBridge {
        let part = |key: &str| step.prop("bridge").and_then(|bridge| bridge.prop(key)).cloned();
        let used = self.used.clone();
        SpeedSessionBridge {
            get_speed_state: part("get").map(|answer| {
                let get: GetSpeed = Rc::new(move || {
                    let answer = answer.clone();
                    Box::pin(async move {
                        match answer.as_str() {
                            Some(error) => Err(JsError::new(error)),
                            None => Ok(answer.is_object().then(|| observed(&answer))),
                        }
                    })
                });
                get
            }),
            // These recordings predate Bot-wide live updates. Their setter
            // implements only the OMP conversation contract.
            apply_saved_speed: None,
            set_speed_state: part("set").map(|answer| {
                let set: ApplySpeed = Rc::new(move |tier, cancel, model| {
                    used.borrow_mut().push(json!([tier.as_str(), cancel.is_some(), model]));
                    let answer = answer.clone();
                    Box::pin(async move {
                        match (answer.as_str(), answer.prop("state")) {
                            (Some(error), _) => Err(JsError::new(error)),
                            (_, Some(state)) => Ok(Ok(observed(state))),
                            _ => Ok(Err(failure(&answer))),
                        }
                    })
                });
                set
            }),
        }
    }
}

async fn run(kind: &str, programs: &Programs, engine: Engine, patch: Option<Value>, step: &Value, tools: &Tools) -> Res<Value> {
    let (state_dir, active_turns, env, cancel) = (programs.root.path().to_owned(), tools.active.clone(), Some(programs.env.clone()), tools.cancel.clone());
    match kind {
        "persona" => persona_settings(&state_dir, active_turns, patch).await,
        "permissions" => permission_settings(&state_dir, engine, active_turns, patch).await,
        "chrome" => chrome_settings(&state_dir, engine, active_turns, patch).await,
        "workspace" => workspace_settings(&state_dir, active_turns, patch).await,
        "effort" => effort_settings(&sources(), EffortRequest { state_dir, engine, active_turns, patch, cancel, deepseek: tools.deepseek(step), env }).await,
        "model" => {
            let request = ModelRequest {
                state_dir,
                engine,
                active_turns,
                patch,
                cancel,
                refresh: step.bool_prop("refresh") == Some(true),
                verified: tools.verified(step),
                deepseek: tools.deepseek(step),
                selected_opencode_model: text(step, "selected"),
                env,
            };
            model_settings(&sources(), request).await
        }
        _ => {
            let conversation_scoped = step.bool_prop("conversation") == Some(true);
            let request = SpeedRequest { state_dir, engine, active_turns, patch, session_bridge: tools.bridge(step), conversation_scoped, cancel, env };
            speed_settings(&sources(), request).await
        }
    }
}

/// Texts with `$R` for the Bot's directory and `$L` for the long text.
fn filled(value: &Value, root: &str) -> Value {
    let text = tb_js::json::stringify(value).replace("$R", root).replace("$L", &"p".repeat(LONG));
    tb_js::json::parse(&text).unwrap()
}

/// Most steps start a program, so several Bots are looked at side by side.
const LANES: usize = 8;

fn replay(kind: &'static str) {
    local(async {
        let cases = Rc::new(VECTORS.with(|all| all.arr_prop(kind).unwrap().clone()));
        let next = Rc::new(Cell::new(0));
        let lanes: Vec<_> = (0..LANES)
            .map(|_| {
                let (cases, next) = (cases.clone(), next.clone());
                tokio::task::spawn_local(async move {
                    while let Some(case) = cases.get(next.replace(next.get() + 1)) {
                        replay_bot(kind, case).await;
                    }
                })
            })
            .collect();
        for lane in lanes {
            lane.await.unwrap();
        }
    });
}

async fn replay_bot(kind: &str, case: &Value) {
    let [engine, plan, initial, exact, steps] = case.as_array().unwrap().as_slice() else { panic!() };
    let programs = Programs::bot(plan, initial, filled);
    let root = programs.root.path();
    let (mut names, mut shown, mut before) = (Names::default(), Vec::<String>::new(), Value::Null);
    for (index, step) in steps.as_array().unwrap().iter().enumerate() {
        let [step, wanted, wanted_files, commits, used] = step.as_array().unwrap().as_slice() else { panic!() };
        if let Some(text) = step.str_prop("write") {
            programs.root.write("config.json", &text.replace("$R", root));
        }
        let mut patch = step.prop("patch").map(|patch| filled(patch, root));
        let recall = |back: usize| shown.len().checked_sub(back).map_or_else(|| "a".repeat(64), |index| shown[index].clone());
        if let Some(revision) = patch.as_mut().and_then(|patch| patch.as_object_mut()?.get_mut("revision")) {
            match revision.as_str() {
                Some("$last") => *revision = recall(1).into(),
                Some("$old") => *revision = recall(2).into(),
                _ => {}
            }
        }
        let tools = tools(step);
        let result = outcome(run(kind, &programs, Engine::from_name(engine.as_str().unwrap()).unwrap(), patch, step, &tools).await);
        if let Some(revision) = result.prop("ok").and_then(|ok| ok.prop("settings")?.str_prop("revision")) {
            shown.push(revision.to_owned());
            if let Some(exact) = exact.as_str().filter(|_| index == 0) {
                assert_eq!(revision, exact, "{case}");
            }
        }
        let exact = kind == "persona";
        let place = format!("{kind} step {index} {step} of {}", initial.to_string().chars().take(1500).collect::<String>());
        assert_eq!(plain(names.normal(&result, root, exact)), *wanted, "{place} {plan}");
        let mut found = serde_json::Map::new();
        files(root, "", &mut found);
        let now = names.normal(&found.into(), root, exact);
        assert_eq!(&now, if wanted_files.is_null() { &before } else { wanted_files }, "{place}");
        before = now;
        assert_eq!(json!(tools.commits.get()), *commits, "{place}");
        assert_eq!(names.normal(&tools.used.borrow().clone().into(), root, exact), *used, "{place}");
    }
}

#[test]
fn persona_settings_are_the_original_s() {
    replay("persona");
}

#[test]
fn permission_settings_are_the_original_s() {
    replay("permissions");
}

#[test]
fn chrome_settings_are_the_original_s() {
    replay("chrome");
}

#[test]
fn workspace_settings_are_the_original_s() {
    replay("workspace");
}

#[test]
fn effort_settings_are_the_original_s() {
    replay("effort");
}

#[test]
fn model_settings_are_the_original_s() {
    replay("model");
}

#[test]
fn speed_settings_are_the_original_s() {
    replay("speed");
}

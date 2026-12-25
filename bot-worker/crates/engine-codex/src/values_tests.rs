//! The pure functions against what the originals returned, recorded by
//! `vectors/engine-codex/values.ts`.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::ApprovalDecision;
use tb_engine_kit::Env;
use tb_engine_kit::child::{ExecFn, ExecHandle, ExecOutput};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::{JsError, Map, Promise, Value, json, obj};

use crate::agent_states::bounded_codex_agent_states;
use crate::codex_mcp_elicitation::normalize_codex_mcp_elicitation;
use crate::codex_permissions::{APPROVAL_SCOPES, normalize_codex_permissions};
use crate::codex_user_input::normalize_codex_user_input;
use crate::interaction::NativeQuestion;
use tb_config::custom_catalog_max::{codex_catalog_file, declared_codex_max_models, is_custom_codex_max};
use tb_engine_kit::generated_files::{append_saved_artifact_delivery_tags, append_unique_send_image_tag, extract_generated_image_path};
use tb_engine_kit::thread_writer_lock::{describe_lock_holder_app, find_thread_writer_lock_holder, render_thread_writer_lock_diagnosis};

fn recorded(name: &str) -> Vec<Value> {
    thread_local! {
        static RESULTS: Value = parse(include_str!("../../../vectors/engine-codex.json")).unwrap();
    }
    let list = RESULTS.with(|results| results.arr_prop(name).cloned().unwrap());
    assert!(!list.is_empty());
    list
}

/// Compares the text, so that the order of keys and the look of numbers count.
#[track_caller]
fn same(actual: &Value, expected: Option<&Value>, case: &Value) {
    assert_eq!(stringify(actual), expected.map(stringify).unwrap_or_default(), "{}", stringify(case).chars().take(1500).collect::<String>());
}

fn runs<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!("tb-codex-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn path(&self, file: &str) -> String {
        self.0.join(file).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn decision(answered: &Value, tool_input: &Value) -> ApprovalDecision {
    if let Some(answers) = answered.arr_prop("answers") {
        let trims = answered.prop("trim").is_some();
        let mut by_question = Map::new();
        for (question, answer) in tool_input.arr_prop("questions").unwrap().iter().zip(answers) {
            let text = question.str_prop("question").unwrap();
            by_question.insert(if trims { tb_js::string::trim(text) } else { text }.to_owned(), answer.clone());
        }
        return ApprovalDecision::Allow { session: false, updated_input: Some(json!({ "answers": by_question })), on_answer_progress: None };
    }
    let decision = answered.prop("decision").unwrap();
    if decision.str_prop("behavior") == Some("deny") {
        return ApprovalDecision::Deny;
    }
    ApprovalDecision::Allow {
        session: decision.str_prop("scope") == Some("session"),
        updated_input: decision.prop("updatedInput").cloned(),
        on_answer_progress: None,
    }
}

fn check_forms(name: &str, normalize: impl Fn(&Value) -> Option<(NativeQuestion, Value)>) {
    let mut offered = 0;
    for case in recorded(name) {
        let found = normalize(case.prop("input").unwrap());
        let Some((form, shown)) = found else {
            assert!(case.prop("form").is_none(), "refused {}", stringify(&case));
            continue;
        };
        offered += 1;
        let mut expected = case.prop("form").cloned().unwrap_or_else(|| panic!("accepted {}", stringify(&case).chars().take(1500).collect::<String>()));
        let expected = expected.as_object_mut().unwrap();
        let actual = shown.as_object().unwrap();
        for (key, value) in actual {
            same(value, expected.get(key), case.prop("input").unwrap());
            expected.shift_remove(key);
        }
        // The original's form also has the parsed request; nobody reads that.
        expected.retain(|key, value| key != "questions" && !value.is_null());
        assert!(expected.is_empty(), "missing {expected:?}");
        for answered in case.arr_prop("answers").unwrap() {
            let response = (form.response)(&decision(answered, &form.tool_input));
            same(&response, answered.prop("response"), &json!([answered, form.tool_input]));
        }
    }
    assert!(offered > 5);
}

fn shown(form: &NativeQuestion) -> Value {
    obj! {
        "threadId": form.thread_id, "turnId" ?: form.turn_id.as_ref(), "itemId" ?: form.item_id.as_ref(),
        "isBlocking" ?: form.is_blocking, "toolInput": form.tool_input,
    }
}

#[test]
fn mcp_forms_and_their_answers() {
    check_forms("elicitations", |input| normalize_codex_mcp_elicitation(input).map(|form| (form.clone(), shown(&form))));
}

#[test]
fn native_questions_and_their_answers() {
    check_forms("questions", |input| normalize_codex_user_input(input).map(|form| (form.clone(), shown(&form))));
}

#[test]
fn additional_permissions_and_their_answers() {
    check_forms("permissions", |input| {
        normalize_codex_permissions(input).map(|permission| {
            let mut shown = shown(&permission.question);
            shown["cwd"] = permission.cwd.into();
            shown["toolName"] = crate::codex_permissions::TOOL_NAME.into();
            shown["approvalScopes"] = json!({ "once": APPROVAL_SCOPES.once, "session": APPROVAL_SCOPES.session });
            (permission.question, shown)
        })
    });
}

#[test]
fn states_of_child_agents() {
    for case in recorded("agentStates") {
        let states = bounded_codex_agent_states(case.prop("input"));
        same(&obj! { "output" ?: states.output, "truncated" ?: states.truncated.then_some(true) }, case.prop("output"), &case);
    }
}

#[test]
fn generated_images() {
    for case in recorded("images") {
        assert_eq!(json!(extract_generated_image_path(case.prop("input").unwrap())), case["output"], "{case}");
    }
    for case in recorded("tags") {
        assert_eq!(append_unique_send_image_tag(case.str_prop("text").unwrap(), case.str_prop("file").unwrap()), case["output"]);
    }
}

#[test]
fn saved_artifacts_become_delivery_tags() {
    let root = TempDir::new();
    for file in [
        "workspace/chart.png",
        "workspace/report data.csv",
        "workspace/.private/secret.png",
        "outside.png",
        "workspace/state.json",
        "workspace/deep/文档.pdf",
        "workspace/a.docx",
        "workspace/movie.mp4",
    ] {
        root.write(file, "x");
    }
    root.write("workspace/empty.png", "");
    let workspace = root.path("workspace");
    let home = format!("{workspace}/");
    runs(async {
        for case in recorded("saved") {
            let text = case.str_prop("text").unwrap().replace('@', &home);
            let output = append_saved_artifact_delivery_tags(&text, &workspace).await;
            assert_eq!(output.replace(&home, "@"), case["output"], "{case}");
        }
    });
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_workspace_is_not_delivered() {
    let root = TempDir::new();
    root.write("outside.png", "x");
    root.write("workspace/inside.png", "x");
    std::os::unix::fs::symlink(root.path("outside.png"), root.path("workspace/escaped.png")).unwrap();
    let text = format!("saved {}", root.path("workspace/escaped.png"));
    assert_eq!(runs(append_saved_artifact_delivery_tags(&text, &root.path("workspace"))), text);
}

#[test]
fn the_holder_of_a_thread_lock() {
    for case in recorded("commands") {
        assert_eq!(json!(describe_lock_holder_app(case.str_prop("command").unwrap())), case.prop("label").cloned().unwrap_or_default(), "{case}");
    }
    if cfg!(windows) {
        return;
    }
    for case in recorded("holders") {
        let outputs = (case.str_prop("pids").map(str::to_owned), case.str_prop("command").map(str::to_owned));
        let asked = Rc::new(RefCell::new(Vec::new()));
        let log = asked.clone();
        let exec: ExecFn = Rc::new(move |file, args, options| {
            assert_eq!(options.timeout_ms, Some(3000));
            log.borrow_mut().push(format!("{file} {}", args.join(" ")));
            let stdout = if file == "lsof" { &outputs.0 } else { &outputs.1 };
            let result = stdout.clone().map(|stdout| ExecOutput { stdout, stderr: String::new() }).ok_or_else(|| JsError::new("spawn ENOENT"));
            ExecHandle::new(result.map_or_else(Promise::rejected, Promise::resolved), || ())
        });
        let holder = runs(find_thread_writer_lock_holder("/home/a/.codex", "thread-1", Some(999), Some(exec)));
        assert_eq!(asked.borrow()[0], "lsof -t /home/a/.codex/thread-writer-locks/thread-1.lock");
        assert_eq!(render_thread_writer_lock_diagnosis(holder.as_ref()), case["text"], "{case}");
        let holder =
            holder.map(|holder| obj! { "pid": holder.pid, "command" ?: holder.command, "isOwnChild": holder.is_own_child, "appLabel" ?: holder.app_label });
        assert_eq!(json!(holder), case["holder"]);
    }
}

#[test]
fn models_of_the_users_own_catalog() {
    for case in recorded("customMax") {
        assert_eq!(json!(is_custom_codex_max(case.str_prop("model"), case.str_prop("effort"))), case["output"], "{case}");
    }
    for case in recorded("declared") {
        let home = TempDir::new();
        if let Some(config) = case.str_prop("config") {
            home.write("config.toml", config);
        }
        if let Some(catalog) = case.prop("catalog") {
            home.write("models.json", &stringify(catalog));
        }
        let env: Env = [("CODEX_HOME", home.path("")), ("HOME", home.path(""))].into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
        let (file, models) = runs(async { (codex_catalog_file(&env).await, declared_codex_max_models(&env).await) });
        let root = home.path("").trim_end_matches('/').to_owned();
        assert_eq!(json!(file.map(|file| file.replace(&root, "<HOME>"))), case.prop("file").cloned().unwrap_or_default(), "{case}");
        let mut models: Vec<String> = models.into_iter().collect();
        models.sort();
        let mut expected = case["models"].as_array().unwrap().clone();
        expected.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        assert_eq!(json!(models), Value::Array(expected), "{case}");
    }
}

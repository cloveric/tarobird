//! Compares the pure parts of the engine with what the TypeScript made of the
//! same input (`bot-worker/vectors/antigravity.ts`).
mod common;

use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use common::{TempDir, run};
use tb_config::antigravity_acp_support::*;
use tb_config::antigravity_models::{AntigravityModel, antigravity_effort_choices, parse_antigravity_models};
use tb_engine_antigravity::antigravity_swarm::*;
use tb_engine_antigravity::antigravity_task_plan::*;
use tb_engine_antigravity::antigravity_tasks::{self as tasks, ReadAntigravityTasksOptions};
use tb_engine_kit::{Env, Platform};
use tb_js::json::ValueExt;
use tb_js::{Map, Value, json, obj, time};

fn recorded() -> Value {
    json::parse(include_str!("../../../vectors/antigravity.json")).unwrap()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.arr_prop(key).unwrap_or_else(|| panic!("no list {key}"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.str_prop(key).unwrap_or_else(|| panic!("no text {key}"))
}

/// The first difference. A time that was "now" for the original has to be now
/// here as well.
fn difference(now: f64, at: &str, expected: &Value, got: &Value) -> Option<String> {
    let report = || Some(format!("{at}: expected {expected}, got {got}"));
    match (expected, got) {
        (Value::Object(left), Value::Object(right)) => {
            if let Some(extra) = right.keys().find(|key| !left.contains_key(*key)) {
                return Some(format!("{at}: extra {extra} = {}", right[extra]));
            }
            left.iter().find_map(|(key, value)| match right.get(key) {
                Some(other) => difference(now, &format!("{at}.{key}"), value, other),
                None => Some(format!("{at}: missing {key} = {value}")),
            })
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
            left.iter().zip(right).enumerate().find_map(|(index, (left, right))| difference(now, &format!("{at}[{index}]"), left, right))
        }
        (Value::Array(_), Value::Array(_)) => report(),
        (Value::Number(left), Value::Number(right)) => {
            let (left, right) = (left.as_f64().unwrap(), right.as_f64().unwrap());
            // Times of files are fractions of a millisecond.
            if left == right || (left > 1e12 && (left - right).abs() < 0.01) || (left == now && (right - time::now_ms() as f64).abs() < 120_000.0) {
                None
            } else {
                report()
            }
        }
        _ if expected == got => None,
        _ => report(),
    }
}

struct Check {
    now: f64,
    failures: Vec<String>,
    count: usize,
}

impl Check {
    fn new(data: &Value) -> Self {
        Self { now: data.f64_prop("now").unwrap(), failures: Vec::new(), count: 0 }
    }
    fn same(&mut self, at: impl std::fmt::Display, expected: Option<&Value>, got: Value) {
        self.count += 1;
        if let Some(difference) = difference(self.now, &at.to_string(), expected.unwrap_or(&Value::Null), &got) {
            self.failures.push(difference.chars().take(600).collect());
        }
    }
    fn done(self) {
        assert!(self.count > 0);
        let shown = self.failures.iter().take(12).cloned().collect::<Vec<_>>().join("\n");
        assert!(self.failures.is_empty(), "{} of {} differ:\n{shown}", self.failures.len(), self.count);
    }
}

fn plan_items(items: &[tb_engine_api::PlanItem]) -> Value {
    serde_json::to_value(items).unwrap()
}

fn plan_summary(summary: &AntigravityTaskPlanSummary) -> Value {
    obj! { "todos": plan_items(&summary.todos), "total": summary.total, "completed": summary.completed, "truncated": summary.truncated }
}

fn models(list: &[AntigravityModel]) -> Value {
    list.iter().map(|model| obj! { "id": model.id.clone(), "label": model.label.clone(), "efforts": model.efforts.clone() }).collect()
}

#[test]
fn versions_environment_and_models() {
    let data = recorded();
    let mut check = Check::new(&data);
    for case in list(&data, "versions") {
        let version = text(case, "text");
        check.same(format!("acp {version:?}"), case.prop("acp"), antigravity_version_supports_acp(version).into());
        check.same(format!("swarm {version:?}"), case.prop("swarm"), antigravity_version_supports_swarm(version).into());
    }
    for case in list(&data, "environments") {
        let env: Env = case.obj_prop("env").unwrap().iter().map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned())).collect();
        let platform = if case.str_prop("platform") == Some("win32") { Platform::Win32 } else { Platform::Darwin };
        let got: Map<String, Value> = apply_antigravity_child_env(&env, platform).iter().map(|(key, value)| (key.to_owned(), Value::from(value))).collect();
        check.same("env", case.prop("result"), got.into());
    }
    for case in list(&data, "lists") {
        let parsed = parse_antigravity_models(text(case, "text"));
        check.same("models", case.prop("models"), models(&parsed));
        for choice in list(case, "choices") {
            check.same("efforts", choice.prop("efforts"), antigravity_effort_choices(&parsed, text(choice, "model")).into());
        }
    }
    check.done();
}

#[test]
fn task_lists() {
    let data = recorded();
    let mut check = Check::new(&data);
    for case in list(&data, "markdown") {
        check.same("markdown", case.prop("parsed"), plan_summary(&parse_antigravity_task_markdown_summary(text(case, "text"))));
    }
    for case in list(&data, "structured") {
        check.same("structured", case.prop("parsed"), plan_summary(&parse_structured_step_items(case.prop("entries"))));
    }
    let session = text(&data, "session");
    for (index, case) in list(&data, "plans").iter().enumerate() {
        let empty = Value::Null;
        let options = case.prop("options").unwrap_or(&empty);
        let result = extract_antigravity_task_plan(
            case.prop("update").unwrap(),
            session,
            case.str_prop("previous"),
            &ExtractAntigravityTaskPlanOptions {
                tool_kind: options.str_prop("toolKind"),
                tool_name: options.str_prop("toolName"),
                tool_title: options.str_prop("toolTitle"),
                tool_status: options.str_prop("toolStatus"),
                tool_raw_input: options.prop("toolRawInput"),
                tool_diff_new_text: options.str_prop("toolDiffNewText"),
                already_task_artifact: options.bool_prop("alreadyTaskArtifact") == Some(true),
            },
        );
        let got = result.map_or(Value::Null, |result| {
            obj! {
                "isTaskArtifact": true,
                "markdown" ?: result.markdown.clone(),
                "todos": plan_items(&result.todos),
                "truncated" ?: result.truncated.map(|_| true),
                "total" ?: result.truncated.map(|(total, _)| total),
                "completed" ?: result.truncated.map(|(_, completed)| completed),
            }
        });
        check.same(format!("plan {index}"), case.prop("result"), got);
    }
    check.done();
}

fn member(member: &AcpSwarmMember) -> Value {
    obj! {
        "name": member.name.clone(),
        "role" ?: member.role.clone(),
        "helper" ?: member.helper.then_some(true),
        "state": member.state.as_str(),
        "model" ?: member.model.clone(),
        "latestActivity" ?: member.latest_activity.clone(),
        "updatedAt" ?: member.updated_at,
        "startedAt" ?: member.started_at,
        "conversationId" ?: member.conversation_id.clone(),
        "inferredState" ?: member.inferred_state,
    }
}

fn posts(posts: &[Rc<SwarmPost>]) -> Value {
    posts.iter().map(|post| serde_json::to_value(&**post).unwrap()).collect()
}

fn swarm_files(files: &ParsedSwarmFiles) -> Value {
    obj! {
        "found": files.found, "formatUnknown": files.format_unknown, "active": files.active,
        "explicitlyStopped" ?: files.explicitly_stopped.then_some(true),
        "title" ?: files.title.clone(),
        "members": files.members.iter().map(member).collect::<Value>(),
        "posts": posts(&files.posts),
        "updatedAt": files.updated_at,
        "fileMtimeMs" ?: files.file_mtime_ms,
        "membersMtimeMs" ?: files.members_file.as_ref().map(|file| file.mtime_ms),
        "membersSize" ?: files.members_file.as_ref().map(|file| file.size),
        "membersHash" ?: files.members_file.as_ref().map(|file| file.hash.clone()),
    }
}

fn put(root: &TempDir, name: &str, content: &str, at: f64) {
    set_time(&root.write(name, content), at);
}

fn set_time(path: &str, at: f64) {
    let when = SystemTime::UNIX_EPOCH + Duration::from_nanos((at * 1000.0).round() as u64 * 1000);
    std::fs::File::open(path).unwrap().set_modified(when).unwrap();
}

/// The recorded values leave out what is false or missing; so does this.
fn without_false(value: &Value, keys: &[&str]) -> Value {
    let mut value = value.clone();
    if let Value::Object(map) = &mut value {
        map.retain(|key, value| !(keys.contains(&key.as_str()) && *value == Value::Bool(false)));
        for value in map.values_mut() {
            *value = without_false(value, keys);
        }
    } else if let Value::Array(items) = &mut value {
        for item in items {
            *item = without_false(item, keys);
        }
    }
    value
}

#[test]
fn swarm_boards() {
    run(async {
        let data = recorded();
        let base = data.f64_prop("base").unwrap();
        let mut check = Check::new(&data);
        let root = TempDir::new("swarm");
        for (index, case) in list(&data, "boards").iter().enumerate() {
            let id = format!("s{index}");
            for (name, key, at) in [("members.json", "members", 1000.0), ("board.jsonl", "board", 2000.0)] {
                if let Some(content) = case.str_prop(key) {
                    put(&root, &format!("{id}/.system_generated/swarm/{name}"), content, base + at);
                }
            }
            let files = read_swarm_board_files(&root.text(), &id, 0.0).await;
            let optional = ["helper", "explicitlyStopped"];
            check.same(format!("files {index}"), case.prop("files").map(|files| without_false(files, &optional)).as_ref(), swarm_files(&files));
            let state = case.arr_prop("updates").map(|updates| {
                let mut state = AcpSwarmState {
                    active: true,
                    stopped_by_user: case.bool_prop("stoppedByUser").unwrap(),
                    timed_out: case.bool_prop("timedOut").unwrap(),
                    started_at: base,
                    updated_at: base,
                    ..AcpSwarmState::default()
                };
                for (at, update) in updates.iter().enumerate() {
                    apply_swarm_acp_update(&mut state, update.prop("update").unwrap(), base + 4000.0 + at as f64, update.bool_prop("other").unwrap());
                }
                state
            });
            let got = state.as_ref().map(|state| {
                obj! {
                    "active": state.active, "explicitlyEnded": state.explicitly_ended, "title" ?: state.title.clone(), "updatedAt": state.updated_at,
                    "members": state.members.values().map(member).collect::<Value>(), "posts": posts(&state.posts),
                }
            });
            check.same(format!("state {index}"), case.prop("state").map(|state| without_false(state, &["helper"])).as_ref(), got.into());
            let merged = merge_swarm_snapshots(state.as_ref(), &files);
            let got = merged.as_ref().map(|board| {
                let Value::Object(mut snapshot) = to_swarm_v1_snapshot(board) else { panic!() };
                snapshot.insert("states".into(), board.members.iter().map(|member| Value::from(member.state.as_str())).collect());
                snapshot
            });
            check.same(format!("merged {index}"), case.prop("merged"), got.into());
            check.same(format!("executing {index}"), case.prop("executing"), has_active_swarm_execution(merged.as_ref()).into());
            let tasks = swarm_members_to_engine_tasks(&id, merged.as_ref(), Some(base));
            check.same(format!("tasks {index}"), case.prop("tasks"), serde_json::to_value(&tasks).unwrap());
            let summary: Value = [false, true].map(|chinese| render_swarm_board_summary(merged.as_ref(), chinese)).to_vec().into();
            check.same(format!("summary {index}"), case.prop("summary"), summary);
        }
        check.done();
    });
}

#[test]
fn a_worker_asleep_on_the_board_waits_although_its_phase_stays_running() {
    run(async {
        let root = TempDir::new("asleep");
        let member = |id: &str, role: &str| obj! { "conversation_id": id, "role": role, "phase": "RUNNING", "wake_mode": "mentions", "killed": false };
        let members = obj! { "reader": member("c-reader", "worker"), "writer": member("c-writer", "worker"), "coordinator": member("s0", "coordinator") };
        put(&root, "s0/.system_generated/swarm/members.json", &obj! { "members": members }.to_string(), 1e12);
        let step = |id: &str, step: Value| put(&root, &format!("{id}/.system_generated/logs/transcript.jsonl"), &format!("{{}}\n{step}\n"), 1e12);
        let call = obj! { "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": vec![obj! { "name": "run_command" }] };
        let parked = obj! { "type": "GENERIC", "status": "DONE", "content": "Created At: x\nCompleted At: y\nWaiting for a message that calls on you by name, or on @all posted after #2." };
        let woken = obj! { "type": "SYSTEM_MESSAGE", "status": "DONE", "content": "[swarm] new board message #5" };
        let answered = obj! { "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Finished." };
        let states = |files: &ParsedSwarmFiles| files.members.iter().map(|member| member.state.as_str()).collect::<Vec<_>>().join(" ");
        let mut cache = None;
        for (reader, writer, expected) in [
            (None, Some(&call), "working working unknown"),
            (Some(&parked), Some(&call), "waiting working unknown"),
            (Some(&woken), Some(&answered), "working waiting unknown"),
        ] {
            reader.into_iter().for_each(|line| step("c-reader", line.clone()));
            writer.into_iter().for_each(|line| step("c-writer", line.clone()));
            assert_eq!(states(&read_swarm_board_files(&root.text(), "s0", 0.0).await), expected);
            let (next, files) = read_swarm_board_files_sync(&root.text(), "s0", 0.0, cache.as_ref());
            cache = next;
            assert_eq!(states(&files), expected);
            assert!(files.active);
        }
    });
}

#[test]
fn a_worker_of_an_earlier_agy_process_is_not_shown_as_working() {
    run(async {
        let root = TempDir::new("earlier");
        let members = obj! {
            "reader": obj! { "conversation_id": "c-cut", "role": "worker", "phase": "RUNNING" }, "early": obj! { "role": "worker", "phase": "RUNNING" },
        };
        put(&root, "s1/.system_generated/swarm/members.json", &obj! { "members": members }.to_string(), 1e12);
        let step = |step: Value| put(&root, "c-cut/.system_generated/logs/transcript.jsonl", &format!("{step}\n"), 1e12);
        let states = async |live_since: f64| {
            let files = read_swarm_board_files(&root.text(), "s1", live_since).await;
            assert_eq!(read_swarm_board_files_sync(&root.text(), "s1", live_since, None).1.members, files.members);
            files.members.iter().map(|member| member.state.as_str()).collect::<Vec<_>>().join(" ")
        };
        step(obj! { "type": "PLANNER_RESPONSE", "status": "DONE", "tool_calls": vec![obj! { "name": "run_command" }] });
        assert_eq!(states(1e12 - 1_000.0).await, "working working");
        assert_eq!(states(1e12 + 1_000.0).await, "waiting working");
        assert_eq!(states(f64::INFINITY).await, "waiting waiting");
        // agy notes the tool that its own end cut off.
        step(obj! { "type": "GENERIC", "status": "CANCELED", "content": "Created At: x" });
        assert_eq!(states(0.0).await, "waiting working");
    });
}

fn workflow_agent(agent: &tasks::workflow::ParsedWorkflowAgent) -> Value {
    obj! {
        "key": agent.key.clone(), "conversationId" ?: agent.conversation_id.clone(), "typeName" ?: agent.type_name.clone(), "role": agent.role.clone(),
        "phase": agent.phase.clone(), "status": agent.status.as_str(), "resultPreview" ?: agent.result_preview.clone(),
    }
}

#[test]
fn workflow_logs_and_completion_notices() {
    let data = recorded();
    let base = data.f64_prop("base").unwrap();
    let mut check = Check::new(&data);
    for case in list(&data, "completion") {
        let content = text(case, "text");
        check.same(content, case.prop("notice"), tasks::workflow::is_background_task_start_notice(content).into());
        check.same(content, case.prop("workflow"), tasks::workflow::infer_completion_status(true, content).as_str().into());
        check.same(content, case.prop("shell"), tasks::workflow::infer_completion_status(false, content).as_str().into());
    }
    for case in list(&data, "stripped") {
        let content = text(case, "text");
        check.same(content, case.prop("steps"), tasks::transcript::strip_step_timestamps(content).into());
        check.same(content, case.prop("uris"), tasks::workflow::strip_internal_log_uri_lines(content).into());
    }
    for (index, case) in list(&data, "logs").iter().enumerate() {
        let log = tasks::workflow::parse_workflow_log(text(case, "text"), false, base);
        let phases: Value =
            log.phases.iter().map(|phase| obj! { "name": phase.name.clone(), "agents": phase.agents.iter().map(workflow_agent).collect::<Value>() }).collect();
        let got = obj! {
            "phases": phases, "agents": log.agents.iter().map(workflow_agent).collect::<Value>(), "logs": log.logs.clone(), "output" ?: log.output.clone(),
            "truncated": log.truncated, "mtimeMs": log.mtime_ms,
        };
        check.same(format!("log {index}"), case.prop("parsed"), got);
    }
    check.done();
}

fn sorted(names: &HashSet<String>) -> Value {
    let mut names: Vec<&String> = names.iter().collect();
    names.sort_by_key(|name| name.encode_utf16().collect::<Vec<_>>());
    names.into_iter().map(|name| Value::from(name.as_str())).collect()
}

#[test]
fn background_tasks() {
    run(async {
        let data = recorded();
        let base = data.f64_prop("base").unwrap();
        let mut check = Check::new(&data);
        let root = TempDir::new("tasks");
        for (index, case) in list(&data, "listings").iter().enumerate() {
            let id = text(case, "id");
            let mut folders = HashSet::new();
            for (name, file) in case.obj_prop("files").unwrap() {
                put(&root, name, text(file, "text"), file.f64_prop("at").unwrap());
                let mut folder = name.as_str();
                while let Some((parent, _)) = folder.rsplit_once('/') {
                    folders.insert(parent.to_owned());
                    folder = parent;
                }
            }
            for folder in &folders {
                set_time(&root.path(folder), base + 45_000.0);
            }
            let options = case.prop("options").unwrap();
            let options = || ReadAntigravityTasksOptions {
                worker_live: options.bool_prop("workerLive").unwrap(),
                worker_started_at: options.f64_prop("workerStartedAt"),
                exclude_conversation_ids: list(options, "excludeConversationIds").iter().map(|id| id.as_str().unwrap().to_owned()).collect(),
                exclude_swarm: options.bool_prop("excludeSwarm").unwrap(),
            };
            let listed = tasks::read_antigravity_tasks(&root.text(), id, options()).await;
            check.same(format!("tasks {index}"), case.prop("tasks"), serde_json::to_value(&listed.tasks).unwrap());
            check.same(format!("roles {index}"), case.prop("roles"), sorted(&listed.subagent_roles));
            check.same(format!("workflows {index}"), case.prop("workflows"), sorted(&listed.workflow_labels));
            check.same(format!("commands {index}"), case.prop("commands"), sorted(&listed.shell_commands));
            for (at, task) in list(case, "tasks").iter().enumerate() {
                let detail = tasks::read_antigravity_task_detail(&root.text(), id, text(task, "id"), options()).await;
                check.same(format!("detail {index}.{at} {}", text(task, "id")), list(case, "details").get(at), detail.into());
            }
            let bounded: Value = tasks::bound_antigravity_tasks(Vec::new(), listed.tasks, Vec::new(), 3).into_iter().map(|task| Value::from(task.id)).collect();
            check.same(format!("bounded {index}"), case.prop("bounded"), bounded);
        }
        check.done();
    });
}

/// The fixtures of the original's own tests, call by call.
#[cfg(unix)]
#[test]
fn background_tasks_of_the_original_tests() {
    run(async {
        let data = json::parse(include_str!("../../../vectors/antigravity-tasks-tests.json")).unwrap();
        let (texts, records) = (list(&data, "texts"), list(&data, "records"));
        assert!(records.len() > 50);
        for (index, record) in records.iter().enumerate() {
            let mut check = Check { now: record.f64_prop("now").unwrap(), failures: Vec::new(), count: 0 };
            let root = TempDir::new("tasks-tests");
            for entry in list(record, "files") {
                let (name, at) = (text(entry, "path"), entry.f64_prop("at").unwrap());
                if let Some(target) = entry.str_prop("link") {
                    let link = root.0.join(name);
                    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
                    std::os::unix::fs::symlink(root.path(target), link).unwrap();
                    continue;
                }
                let path = root.path(name);
                match entry.f64_prop("text") {
                    Some(number) => {
                        let content = texts[number as usize].as_str().unwrap().replace("{{brain}}", &root.text());
                        put(&root, name, &content.replace("{{filler}}", &"later step ".repeat(100)), at);
                    }
                    None => {
                        std::fs::create_dir_all(&path).unwrap();
                        set_time(&path, at);
                    }
                }
            }
            let args = list(record, "args");
            if args[0] == "parent-wf-head-cache-01" {
                // Depends on what was read before; tests/scoped_events.rs has it.
                continue;
            }
            if cfg!(not(target_os = "macos")) && args[0] == "parent-wf-late-log-01" {
                // Depends on when a file was created, which only macOS lets a program set.
                continue;
            }
            let argument = |index: usize| args.get(index).and_then(Value::as_str);
            let options = |index: usize| {
                let options = args.get(index);
                let ids = options.and_then(|options| options.arr_prop("excludeConversationIds"));
                ReadAntigravityTasksOptions {
                    worker_live: options.and_then(|options| options.bool_prop("workerLive")) == Some(true),
                    worker_started_at: options.and_then(|options| options.f64_prop("workerStartedAt")),
                    exclude_conversation_ids: ids.into_iter().flatten().filter_map(|id| id.as_str().map(str::to_owned)).collect(),
                    exclude_swarm: options.and_then(|options| options.bool_prop("excludeSwarm")) == Some(true),
                }
            };
            let (brain, name) = (root.text(), text(record, "name"));
            let got = match name {
                "readAntigravityTasks" => {
                    let found = tasks::read_antigravity_tasks(&brain, argument(0).unwrap(), options(1)).await;
                    obj! {
                        "tasks": serde_json::to_value(&found.tasks).unwrap(), "subagentRoles": sorted(&found.subagent_roles),
                        "workflowLabels": sorted(&found.workflow_labels), "shellCommands": sorted(&found.shell_commands),
                    }
                }
                "readAntigravityTaskDetail" => tasks::read_antigravity_task_detail(&brain, argument(0).unwrap(), argument(1).unwrap(), options(2)).await.into(),
                _ => match tasks::validate_workflow_child(&brain, argument(0).unwrap(), argument(1), args.get(2).and_then(Value::as_f64), &HashSet::new()) {
                    tasks::WorkflowChildValidation::Reject => obj! { "status": "reject" },
                    tasks::WorkflowChildValidation::Allow { readable } => obj! { "status": "allow", "readable": readable },
                },
            };
            let got = json::parse(&json::stringify(&got).replace(&brain, "{{brain}}")).unwrap();
            check.same(format!("{name} {index}"), record.prop("result"), got);
            check.done();
        }
    });
}

//! Replays the function calls recorded by `bot-worker/vectors/protocol.ts`.
mod common;

use std::rc::Rc;

use common::{digest, unpack, vectors};
use serde::de::DeserializeOwned;
use tb_engine_api::TaskSnapshot;
use tb_js::json::{Map, Value, ValueExt, json, parse, stringify};
use tb_js::{Res, obj};
use tb_protocol::antigravity_presets::Choice;
use tb_protocol::permission_options::PermissionChoice;
use tb_protocol::run::{RunEntry, RunSummary};
use tb_protocol::swarm_member_status::SwarmMemberOutcome;
use tb_protocol::teamwork_question::{NormalizedTeamworkQuestionOption, ResolveContext};
use tb_protocol::*;

/// The arguments of one call. `undefined` is recorded as an empty `×`.
struct Args(Vec<Value>);

impl Args {
    fn get(&self, index: usize) -> Option<&Value> {
        self.0.get(index).filter(|value| value.arr_prop("×").is_none())
    }
    fn value(&self, index: usize) -> &Value {
        self.get(index).unwrap()
    }
    fn text(&self, index: usize) -> &str {
        self.opt(index).unwrap()
    }
    fn opt(&self, index: usize) -> Option<&str> {
        self.get(index).and_then(Value::as_str)
    }
    fn list(&self, index: usize) -> &[Value] {
        self.value(index).as_array().unwrap()
    }
    fn map(&self, index: usize) -> Map<String, Value> {
        self.value(index).as_object().unwrap().clone()
    }
    fn is(&self, index: usize) -> bool {
        self.get(index) == Some(&Value::Bool(true))
    }
    fn typed<T: DeserializeOwned>(&self, index: usize) -> T {
        serde_json::from_value(self.value(index).clone()).unwrap()
    }
}

/// The run entries of a call, owned and as their users share them.
fn entries(args: &Args) -> (Vec<RunEntry>, Vec<Rc<RunEntry>>) {
    let entries: Vec<RunEntry> = args.typed(0);
    let shared = entries.iter().cloned().map(Rc::new).collect();
    (entries, shared)
}

fn run(name: &str, args: &Args) -> Res<Option<Value>> {
    let known = |value: Value| Ok(Some(value));
    let maybe = |value: Option<&str>| Ok(value.map(Value::from));
    let tier = |value: Option<tb_engine_api::SpeedTier>| Ok(value.map(|tier| json!(tier)));
    match name {
        "is_side_effect_confirmation_card" => known(teamwork_question::is_side_effect_confirmation_card(args.value(0)).into()),
        "resolve_autonomous_ask_user_question" => {
            let context = args.value(1);
            let found = teamwork_question::resolve_autonomous_ask_user_question(
                args.value(0),
                ResolveContext {
                    node_id: context.str_prop("nodeId"),
                    node_label: context.str_prop("nodeLabel"),
                    upstream_answer_text: context.str_prop("upstreamAnswerText"),
                    conversation_id: context.str_prop("conversationId"),
                },
            );
            let records = found.records.iter().map(|record| {
                let mut record = json!(record);
                let record = record.as_object_mut().unwrap();
                let id = record.shift_remove("id").unwrap();
                assert!(tb_js::re!("^twq_[0-9a-f]{16}$").test(id.as_str().unwrap()));
                assert!(record.shift_remove("resolvedAt").unwrap().as_f64().unwrap() > 0.0);
                Value::Object(record.clone())
            });
            known(obj! {
                "answers": found.answers, "formValues": found.form_values, "summaryText": found.summary_text,
                "records": records.collect::<Value>(),
            })
        }
        "has_teamwork_owner_confirmation_marker" => known(teamwork_question::has_teamwork_owner_confirmation_marker(args.text(0)).into()),
        "match_upstream_answer_to_options" => {
            let options: Vec<_> = args
                .list(1)
                .iter()
                .map(|option| NormalizedTeamworkQuestionOption { label: option.str_prop("label").unwrap().into(), description: None })
                .collect();
            known(json!(teamwork_question::match_upstream_answer_to_options(args.text(0), &options, args.is(2))))
        }
        "format_autonomous_question_audit_markdown" => {
            let records: Vec<teamwork::TeamworkResolvedQuestion> = args.typed(0);
            known(teamwork_question::format_autonomous_question_audit_markdown(&records, args.text(1)).into())
        }
        "parse_run_plan" => {
            let plan = run_plan::parse_run_plan(args.opt(0));
            known(obj! {
                "items": json!(plan.items), "total": plan.total, "completed": plan.completed, "knownTotal": plan.known_total,
                "truncated": plan.truncated,
            })
        }
        "serialize_run_plan_input" => known(run_plan::serialize_run_plan_input(args.get(0), args.typed(1)).into()),
        "public_plan_preview" => {
            let (entries, shared) = entries(args);
            let preview = run_plan::public_plan_preview(&entries, &args.typed(1));
            assert_eq!(preview, run_plan::public_plan_preview(&shared, &args.typed(1)));
            Ok(preview)
        }
        "public_thinking_preview" => {
            let (entries, shared) = entries(args);
            let preview = run_thinking::public_thinking_preview(&entries, &args.typed(1));
            assert_eq!(preview, run_thinking::public_thinking_preview(&shared, &args.typed(1)));
            Ok(preview)
        }
        "native_run" => Ok(run::native_run(args.value(0)).map(|run| json!(run))),
        "any_run" => Ok(run::any_run(args.value(0)).map(|run| json!(run))),
        "scoped_journal" => Ok(run::scoped_journal(args.value(0), &args.typed::<RunSummary>(1)).map(|journal| json!(journal))),
        "is_run_active" => known(run::is_run_active(args.typed(0)).into()),
        "is_context_maintenance" => known(run::is_context_maintenance(args.typed(0), args.opt(1)).into()),
        "run_plan_activity" => Ok(run_plan::run_plan_activity(args.value(0))),
        "run_tool_action" => known(run_tools::run_tool_action(args.text(0), args.get(1)).as_str().into()),
        "run_tool_labels" => {
            let labels = run_tools::run_tool_labels(args.value(0), args.opt(1));
            known(Value::Object(labels.into_iter().map(|(key, text)| (key.to_owned(), text.into())).collect()))
        }
        "resolve_approval_mode" => known(json!(approval_mode::resolve_approval_mode(args.get(0)))),
        "normalize_approval_mode" => Ok(approval_mode::normalize_approval_mode(args.get(0)).map(|mode| json!(mode))),
        "resolve_approval_mode_for_engine" => known(json!(approval_mode::resolve_approval_mode_for_engine(args.text(0), args.get(1), args.is(2)))),
        "render_approval_mode_status" => known(approval_mode::render_approval_mode_status(args.text(0), args.get(1), args.text(2), args.is(3)).into()),
        "render_antigravity_legacy_command_unavailable" => {
            known(approval_mode::render_antigravity_legacy_command_unavailable(args.text(0), args.text(1)).into())
        }
        "permission_options" => known(json!(permission_options::permission_options(args.text(0), args.opt(1)))),
        "default_permission" => known(json!(permission_options::default_permission(args.text(0)))),
        "current_permission" => known(json!(permission_options::current_permission(args.text(0), &args.map(1)))),
        "permission_runtime" => maybe(permission_options::permission_runtime(args.text(0), &args.map(1))),
        "apply_permission" => {
            let mut config = args.map(0);
            permission_options::apply_permission(&mut config, args.text(1), args.typed::<PermissionChoice>(2))?;
            known(config.into())
        }
        "is_taro_cub_core_slash_command" => known(slash_command_registry::is_taro_cub_core_slash_command(args.opt(0)).into()),
        "format_schema_error" => {
            Ok(config_file_schema::config_file_schema().safe_parse(args.get(0)).err().map(|issues| config_file_schema::format_schema_error(&issues).into()))
        }
        "blocks_text" => known(blocks_text(args.list(0)).into()),
        "message_attachment_ids" => known(json!(forwarding::message_attachment_ids(args.list(0)))),
        "attachment_mime" => known(attachment_mime::attachment_mime(args.text(0)).into()),
        "decode_base64" => base64::decode_base64(args.text(0)).map(|bytes| Some(json!(bytes))),
        "normalized_link" => Ok(links::normalized_link(args.text(0)).map(Value::from)),
        "is_bot_control" => known(bot_messages::is_bot_control(args.text(0)).into()),
        "has_visible_agent_bus_text" => known(agent_bus::has_visible_agent_bus_text(args.text(0)).into()),
        "is_generated_voice_filename" => known(voice_presentation::is_generated_voice_filename(args.text(0)).into()),
        "report_fallback" => known(report::report_fallback(args.value(0)).into()),
        "widget_block" => widget::widget_block(args.value(0)).map(Some),
        "read_widget" => Ok(widget::read_widget(args.value(0))),
        "read_report" => Ok(widget::read_report(args.value(0))),
        "workbench_published_source" => workbench_published_source(args.value(0)),
        "workbench_chart_source_error" => maybe(workbench_chart_source_error(args.value(0))),
        "workbench_markdown_error" => maybe(workbench_markdown_error(args.value(0))),
        "workbench_design_error" => maybe(workbench_design::workbench_design_error(args.value(0))),
        "workbench_request_shape_error" => maybe(workbench_request_shape_error(args.value(0))),
        "is_canvas_request" => known(workbench_design::is_canvas_request(args.value(0)).into()),
        "is_slides_request" => known(workbench_design::is_slides_request(args.value(0)).into()),
        "design_operation_capability" => maybe(workbench_design::design_operation_capability(args.text(0))),
        "workbench_opener_only" => known(workbench_opener_only(args.get(0)).into()),
        "is_canvas_tool_name" => known(infinite_canvas::is_canvas_tool_name(args.text(0)).into()),
        "parse_canvas_tool_input" => infinite_canvas::parse_canvas_tool_input(args.text(0), args.get(1)).map(Some),
        "antigravity_preset" => {
            Ok(antigravity_presets::antigravity_preset(args.text(0)).map(|(family, effort)| obj! { "family": family, "effort": json!(effort) }))
        }
        "antigravity_presets" => {
            let efforts = |choice: &Value| choice.arr_prop("efforts").unwrap().iter().map(|effort| effort.as_str().unwrap().into()).collect();
            let choices: Vec<_> = args.list(0).iter().map(|choice| Choice { id: choice.str_prop("id").unwrap().into(), efforts: efforts(choice) }).collect();
            let presets = antigravity_presets::antigravity_presets(&choices, args.text(1));
            known(presets.into_iter().map(|(id, effort)| obj! { "id": id, "effort": json!(effort) }).collect())
        }
        "supports_bot_message_steer_engine" => known(bot_message_delivery::supports_bot_message_steer_engine(args.text(0)).into()),
        "supports_group_workspaces" => known(group_workspaces::supports_group_workspaces(args.opt(0)).into()),
        "supports_native_speed_engine" => known(speed::supports_native_speed_engine(args.opt(0)).into()),
        "normalize_codex_service_tier" => tier(speed::normalize_codex_service_tier(args.get(0))),
        "normalize_omp_service_tier" => tier(speed::normalize_omp_service_tier(args.get(0))),
        "workspace_labels" => known(json!(group_workspaces::workspace_labels(&args.typed::<Vec<String>>(0)))),
        "swarm_member_status_copy" => {
            let (en, zh) = swarm_member_status::swarm_member_status_copy(args.typed::<SwarmMemberOutcome>(0), args.is(1));
            known(obj! { "en": en, "zh": zh })
        }
        "is_terminal_swarm_member_state" => known(swarm_member_status::is_terminal_swarm_member_state(args.typed(0)).into()),
        "group_project_assign_instructions" => known(group_turn_guidance::group_project_assign_instructions(args.opt(0)).into()),
        "group_room_member_identity" => known(group_turn_guidance::group_room_member_identity(args.value(0)).into()),
        "isolated_payload_bytes" => known(json!(isolated_answer::isolated_payload_bytes(args.value(0)))),
        "pi_session_commands" => known(pi_commands::pi_session_commands(args.list(0)).into()),
        "strip_task_detail_fields" => known(json!(engine_tasks::strip_task_detail_fields(&args.typed::<TaskSnapshot>(0)))),
        "strip_swarm_task_fields" => known(json!(engine_tasks::strip_swarm_task_fields(&args.typed::<TaskSnapshot>(0)))),
        "quota_reading_expired" => known(engine_quota::quota_reading_expired(args.value(0), args.typed(1)).into()),
        other => panic!("{other} is not replayed"),
    }
}

/// A validation error as its `path:code` list, any other as it is.
fn error_text(message: &str) -> String {
    let Ok(Value::Array(issues)) = parse(message) else { return message.to_owned() };
    let part = |key: &Value| key.as_str().map_or_else(|| stringify(key), str::to_owned);
    let path = |issue: &Value| issue.arr_prop("path").unwrap().iter().map(part).collect::<Vec<_>>().join(".");
    issues.iter().map(|issue| format!("{}:{}", path(issue), issue.str_prop("code").unwrap())).collect::<Vec<_>>().join(" ")
}

#[test]
fn calls_match() {
    let all = vectors();
    let mut wrong = Vec::new();
    let calls = all.arr_prop("calls").unwrap();
    for call in calls {
        let [Value::String(name), args, expected] = call.as_array().unwrap().as_slice() else { panic!("{call}") };
        let args = Args(args.as_array().unwrap().iter().map(unpack).collect());
        let found = match run(name, &args) {
            Ok(value) => obj! { "ok" ?: value },
            Err(error) => obj! { "error": error_text(error.message()) },
        };
        let found = stringify(&found);
        let same = match expected.as_str() {
            Some(expected) => digest(&found) == expected,
            None => stringify(&unpack(expected)) == found,
        };
        if !same {
            wrong.push(format!("{name} {}\n  expected {expected}\n  found    {found}", stringify(&Value::Array(args.0))));
        }
    }
    let list: Vec<String> = wrong.iter().take(40).map(|text| text.chars().take(1500).collect()).collect();
    assert!(wrong.is_empty(), "{} of {} differ:\n{}", wrong.len(), calls.len(), list.join("\n"));
}

#[test]
fn a_native_command_list_is_bounded() {
    let raw: Vec<Value> = (0..2001).map(|index| obj! { "name": format!("n{index}"), "source": "skill" }).collect();
    assert_eq!(pi_commands::pi_session_commands(&raw).len(), 2000);
}

//! Replays what the original's pure functions returned: see `bot-worker/vectors/claude.mjs`.
use std::collections::HashSet;

use tb_engine_api::{AdapterUsage, ApprovalDecision, ApprovalRequest, Locale, NativeInputControlResult};
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::turn_instructions::combine_instructions;
use tb_engine_kit::{Env, Platform};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::{JsError, Value, json, obj};

use crate::app_mcp::claude_app_instructions;
use crate::errors::{claude_assistant_error, claude_result_repeats_error};
use crate::history::{ClaudeHistoryReply, MessageType, parse_claude_history_reply};
use crate::isolated_answer::{claude_isolated_answer_args, isolated_child_env, isolated_prompt};
use crate::native_goal::*;
use crate::side_question::*;
use crate::text::*;
use crate::turn_recovery::{claude_no_response_error, is_claude_no_response_placeholder};
use crate::visible_text::{PartialText, sanitize};

/// The arguments of one call.
struct Input<'a>(&'a [Value]);

impl<'a> Input<'a> {
    fn value(&self, index: usize) -> Option<&'a Value> {
        self.0.get(index).filter(|value| value.prop("$undefined").is_none())
    }
    /// The first argument, which is always there.
    fn frame(&self) -> &'a Value {
        self.value(0).unwrap()
    }
    fn text(&self, index: usize) -> &'a str {
        self.0[index].as_str().unwrap()
    }
    fn optional(&self, index: usize) -> Option<&'a str> {
        self.value(index).and_then(Value::as_str)
    }
    fn strings(&self, index: usize) -> Vec<String> {
        self.0[index].as_array().unwrap().iter().map(|item| item.as_str().unwrap().to_owned()).collect()
    }
    fn locale(&self, index: usize) -> Option<Locale> {
        self.optional(index).map(|name| Locale::from_name(name).unwrap())
    }
    fn env(&self) -> Env {
        self.frame().as_object().unwrap().iter().map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned())).collect()
    }
}

/// `undefined` and `null` answers of functions that have one Rust `None` for both.
fn or_null(value: Option<Value>) -> Option<Value> {
    Some(value.unwrap_or(Value::Null))
}

fn goal_command(command: &ClaudeGoalCommand) -> Value {
    match command {
        ClaudeGoalCommand::Set(condition) => json!({ "kind": "set", "condition": condition }),
        other => json!({ "kind": other.kind() }),
    }
}

fn goal_stdout(answer: ClaudeGoalStdout) -> Value {
    match answer {
        ClaudeGoalStdout::Set { condition } => json!({ "kind": "set", "condition": condition }),
        ClaudeGoalStdout::Cleared { condition } => json!({ "kind": "cleared", "condition": condition }),
        ClaudeGoalStdout::None => json!({ "kind": "none" }),
        ClaudeGoalStdout::Active { condition, evaluations, last_reason } => {
            obj! { "kind": "active", "condition": condition, "evaluations": evaluations, "lastReason" ?: last_reason }
        }
        ClaudeGoalStdout::Rejected { reason, message } => json!({ "kind": "rejected", "reason": reason, "message": message }),
        ClaudeGoalStdout::Unknown { text } => json!({ "kind": "unknown", "text": text }),
    }
}

fn history_reply(reply: ClaudeHistoryReply) -> Value {
    match reply {
        ClaudeHistoryReply::Ok { session_id, messages, has_conversation_messages, head } => {
            let messages = messages.map(|messages| {
                let kind = |kind| match kind {
                    MessageType::User => "user",
                    MessageType::Assistant => "assistant",
                    MessageType::System => "system",
                };
                messages.iter().map(|item| json!({ "uuid": item.uuid, "type": kind(item.kind) })).collect::<Vec<_>>()
            });
            obj! { "v": 1, "ok": true, "sessionId": session_id, "messages" ?: messages, "hasConversationMessages" ?: has_conversation_messages, "head" ?: head }
        }
        ClaudeHistoryReply::Refused { phase, code, message } => json!({ "v": 1, "ok": false, "phase": phase, "error": { "code": code, "message": message } }),
    }
}

fn metadata(value: &TaskMetadata) -> Value {
    obj! {
        "taskId" ?: value.task_id.as_ref(), "toolUseId" ?: value.tool_use_id.as_ref(), "status" ?: value.status.as_ref(), "summary" ?: value.summary.as_ref(),
        "outputFile" ?: value.output_file.as_ref(), "isMonitorEvent" ?: value.is_monitor_event,
    }
}

fn metadata_from(value: &Value) -> TaskMetadata {
    let text = |key| value.str_prop(key).map(str::to_owned);
    TaskMetadata {
        task_id: text("taskId"),
        tool_use_id: text("toolUseId"),
        status: text("status"),
        summary: text("summary"),
        output_file: text("outputFile"),
        is_monitor_event: value.bool_prop("isMonitorEvent"),
    }
}

fn usage(value: Option<&Value>) -> Option<AdapterUsage> {
    value.map(|value| serde_json::from_value(value.clone()).unwrap())
}

fn approval(request: ApprovalRequest) -> Value {
    let scopes = request.approval_scopes.unwrap();
    obj! {
        "engine": "claude", "toolName": request.tool_name, "toolInput": request.tool_input, "cwd" ?: request.cwd, "sessionId" ?: request.session_id,
        "permissionSuggestions" ?: request.permission_suggestions, "approvalScopes": json!({ "once": scopes.once, "session": scopes.session }),
    }
}

fn decision(value: &Value) -> ApprovalDecision {
    if value.str_prop("behavior") == Some("deny") {
        return ApprovalDecision::Deny;
    }
    ApprovalDecision::Allow {
        session: value.str_prop("scope") == Some("session"),
        updated_input: value.prop("updatedInput").cloned(),
        on_answer_progress: None,
    }
}

fn evidence(evidence: ToolEvidence) -> Value {
    let changes = evidence.changes.map(|changes| changes.iter().map(|change| json!({ "path": change.path, "diff": change.diff })).collect::<Vec<_>>());
    let sources = evidence.sources.map(|sources| sources.iter().map(|source| obj! { "url": source.url, "title" ?: source.title.as_ref() }).collect::<Vec<_>>());
    obj! { "changes" ?: changes, "sources" ?: sources, "durationMs" ?: evidence.duration_ms }
}

fn rejection(result: NativeInputControlResult) -> Value {
    json!({ "outcome": "rejected", "reason": result.reason })
}

fn side_history(value: &Value) -> usize {
    let history: Vec<ClaudeSideExchange> = value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let text = |index: usize| item[0].as_str().unwrap().repeat(item[index].as_u64().unwrap() as usize);
            ClaudeSideExchange { question: text(1), response: text(2) }
        })
        .collect();
    bounded_side_history(&history).len()
}

fn answer(name: &str, input: &Input) -> Option<Value> {
    let first = input.value(0);
    Some(match name {
        "parseClaudeGoalCommand" => return or_null(parse_claude_goal_command(input.text(0)).as_ref().map(goal_command)),
        "claudeGoalFrameContent" => {
            let command = match input.frame().str_prop("kind").unwrap() {
                "status" => ClaudeGoalCommand::Status,
                "clear" => ClaudeGoalCommand::Clear,
                _ => ClaudeGoalCommand::Set(input.frame()["condition"].as_str().unwrap().to_owned()),
            };
            claude_goal_frame_content(&command, input.text(1)).into_iter().map(|text| json!({ "type": "text", "text": text })).collect()
        }
        "claudeLocalCommandStdout" => return claude_local_command_stdout(first).map(Value::from),
        "parseClaudeGoalStdout" => goal_stdout(parse_claude_goal_stdout(input.text(0))),
        "parseClaudeGoalFeedback" => {
            let feedback = parse_claude_goal_feedback(input.text(0), input.optional(1));
            return or_null(feedback.map(|(condition, reason)| json!({ "condition": condition, "reason": reason })));
        }
        "parseClaudeHistoryReply" => return parse_claude_history_reply(input.text(0)).map(history_reply),
        "claudeAssistantError" => return claude_assistant_error(input.frame()).map(Value::from),
        "claudeResultRepeatsError" => claude_result_repeats_error(input.optional(0), input.optional(1)).into(),
        "isClaudeNoResponsePlaceholder" => is_claude_no_response_placeholder(input.text(0)).into(),
        "claudeNoResponseError" => claude_no_response_error(input.locale(0)).message().into(),
        "boundedSideHistory" => side_history(input.frame()).into(),
        "claudeSideProcessArgs" => {
            let text = |key| input.frame().str_prop(key);
            claude_side_process_args(&SideProcessArgs {
                source_session_id: text("sourceSessionId").unwrap(),
                fork_session_id: text("forkSessionId").unwrap(),
                effort: text("effort"),
                model: text("model"),
                workspace_path: text("workspacePath"),
                append_system_prompt_file: text("appendSystemPromptFile"),
            })
            .into()
        }
        "claudeIsolatedAnswerArgs" => {
            let text = |key| input.frame().str_prop(key);
            claude_isolated_answer_args(text("instructions").unwrap(), text("model"), text("effort")).into()
        }
        "isolatedPrompt" => isolated_prompt(input.frame()).into(),
        "isolatedChildEnv" => Value::Object(isolated_child_env(&input.env()).iter().map(|(name, value)| (name.to_owned(), value.into())).collect()),
        "claudeAppInstructions" => claude_app_instructions(input.text(0)).into(),
        "markerList" => marker_list(first, input.value(1)).into(),
        "backgroundedTaskId" => return backgrounded_task_id(first).map(Value::from),
        "looksLikeClaudeStreamJsonLine" => looks_like_claude_stream_json_line(input.text(0)).into(),
        "combineInstructions" => return or_null(combine_instructions(input.optional(0), input.optional(1)).map(Value::from)),
        "sumUsage" => return sum_segments(usage(first), usage(input.value(1))).map(|usage| serde_json::to_value(usage).unwrap()),
        "withSendNowCutNotice" => with_send_now_cut_notice(input.text(0), input.locale(1)).into(),
        "withInterruptedAnswerNotice" => with_interrupted_answer_notice(input.text(0), input.locale(1)).into(),
        "nativeControlRejection" => rejection(native_control_rejection(&JsError::new(input.text(0)))),
        "withDroppedSteerNotice" => with_dropped_steer_notice(input.text(0), input.0[1].as_u64().unwrap() as usize, input.locale(2)).into(),
        "appendAssistantText" => append_assistant_text(input.text(0), input.text(1)).into(),
        "claudeAutoModeUncheckedNotice" => return claude_auto_mode_unchecked_notice(input.frame(), input.locale(1)).map(Value::from),
        "readClaudeMcpServerWarnings" => read_claude_mcp_server_warnings(first).into(),
        "appendClaudeMcpWarnings" => append_claude_mcp_warnings(input.text(0), &input.strings(1)).into(),
        "renderBackgroundTaskTurnResult" => render_background_task_turn_result(&metadata_from(input.frame()), input.optional(1)).into(),
        "flattenClaudeToolResultContent" => return flatten_claude_tool_result_content(first).map(Value::from),
        "parseClaudeTaskOutputTerminal" => {
            return or_null(parse_claude_task_output_terminal(first).map(|(task_id, status)| json!({ "taskId": task_id, "status": status })));
        }
        "claudeToolEvidence" => evidence(claude_tool_evidence(first)),
        "isExplicitBackgroundToolInput" => is_explicit_background_tool_input(first).into(),
        "taskOutputTaskId" => return or_null(task_output_task_id(input.optional(0), input.value(1)).map(Value::from)),
        "hasDeliveryTag" => has_delivery_tag(input.text(0)).into(),
        "isTaskNotificationResult" => is_task_notification_result(input.frame()).into(),
        "toTaskNotificationMetadata" => metadata(&to_task_notification_metadata(input.frame())),
        "toUserTaskNotificationMetadata" => return or_null(to_user_task_notification_metadata(input.frame()).as_ref().map(metadata)),
        "mergeIntermediateDeliveryText" => merge_intermediate_delivery_text(input.text(0), input.text(1)).into(),
        "toApprovalInput" => approval(to_approval_input(input.frame(), input.optional(1))),
        "sessionApprovalKey" => session_approval_key(&to_approval_input(input.frame(), None)).into(),
        "renderPermissionResponse" => render_permission_response(&decision(input.frame()), input.0[1].clone()),
        "renderClaudeStreamError" => render_claude_stream_error(input.frame(), input.text(1)).into(),
        "renderClaudeStreamExitError" => render_claude_stream_exit_error(input.frame().as_i64(), input.text(1)).into(),
        "claudeTransientRetryReason" => return claude_transient_retry_reason(input.frame()).map(|reason| reason.as_str().into()),
        "buildClaudeCommandInvocation" => {
            let (command, args) = build_command_invocation(input.text(0), &input.strings(1), Platform::from_name(input.text(2)));
            json!({ "command": command, "args": args })
        }
        "resolveClaudeConfigDir" => resolve_claude_config_dir(&input.env(), Platform::Darwin).into(),
        "sanitize" => sanitize(input.text(0)).into(),
        "sanitizePartial" => {
            let mut text = PartialText::default();
            input.strings(0).iter().map(|piece| text.push(piece)).collect()
        }
        other => panic!("{other} is recorded but not replayed"),
    })
}

/// Equal with the same order of keys, and `1` the same as `1.0`.
fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => left.len() == right.len() && left.iter().zip(right).all(|(left, right)| same(left, right)),
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|((name, left), (other, right))| name == other && same(left, right))
        }
        _ => left == right,
    }
}

#[test]
fn the_pure_functions_answer_as_the_original_did() {
    let recorded = parse(include_str!("../../../../vectors/claude.json")).expect("vectors");
    let (mut count, mut wrong, mut unordered) = (0, Vec::new(), HashSet::new());
    for (name, cases) in recorded.as_object().unwrap() {
        for case in cases.as_array().unwrap() {
            count += 1;
            let (found, expected) = (answer(name, &Input(case["in"].as_array().unwrap())), case.get("out"));
            let ordered = match (&found, expected) {
                (Some(found), Some(expected)) => same(found, expected),
                (None, None) => true,
                _ => false,
            };
            if !ordered && found.as_ref() == expected {
                // An object that never leaves the adapter has fields in no order.
                if name != "toTaskNotificationMetadata" {
                    unordered.insert(name.clone());
                }
            } else if !ordered {
                let show = |value: Option<&Value>| value.map_or("undefined".to_owned(), stringify);
                wrong.push(format!("{name}({})\n  found    {}\n  recorded {}", stringify(&case["in"]), show(found.as_ref()), show(expected)));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {count} differ:\n{}", wrong.len(), wrong[..wrong.len().min(20)].join("\n"));
    assert!(unordered.is_empty(), "the order of keys differs: {unordered:?}");
    assert!(count > 1_500, "{count}");
}

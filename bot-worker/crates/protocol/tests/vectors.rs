//! Compares with results recorded from the original by
//! `bot-worker/vectors/protocol.ts`.
mod common;

use std::collections::BTreeMap;

use common::{digest, unpack, vectors};
use tb_js::json::{Value, ValueExt, json, parse, stringify};
use tb_js::string::len16;
use tb_js::z::{Issue, Key, Schema, zod_error};

/// `module: item item;` as a list of `(name, item)`.
macro_rules! items {
    ($($module:ident: $($item:ident)+;)+) => {
        vec![$($((stringify!($item), json!(tb_protocol::$module::$item))),+),+]
    };
}
macro_rules! schemas {
    ($($module:ident: $($item:ident)+;)+) => {
        vec![$($((stringify!($item), tb_protocol::$module::$item as Port)),+),+]
    };
}

fn constants() -> Vec<(&'static str, Value)> {
    items! {
    agent_bus: AGENT_BUS_INSTRUCTION_CHARS AGENT_BUS_WORKER_CAPABILITY AGENT_BUS_LEGACY_WORKER_CAPABILITY AGENT_BUS_RECORD_TEXT_BYTES
        AGENT_BUS_RECORD_PROMPT_CHARS;
    approval_mode: DEFAULT_APPROVAL_MODE;
    background_task_group: BACKGROUND_TASK_GROUP_CAPABILITY;
    bot_message_delivery: BOT_MESSAGE_STEER_CAPABILITY BOT_MESSAGE_STEER_ENGINES;
    config_file_schema: EFFORT_LEVELS;
    context_usage: CONTEXT_USAGE_CAPABILITY;
    conversation_history: CONVERSATION_HISTORY_CAPABILITY CLAUDE_HISTORY_PREVIEW BOUND_HISTORY_PREVIEW;
    conversation_title: TITLE_SUMMARY_CAPABILITY TITLE_SUMMARY_UNSUPPORTED_CAPABILITY;
    deepseek_catalog_timing: DEEPSEEK_CATALOG_PREPARATION_MS DEEPSEEK_CATALOG_QUERY_MS DEEPSEEK_CATALOG_REFRESH_DEADLINE_MS;
    dispatch: DISPATCH_ENGINES DISPATCH_MAX_CONCURRENT;
    engine_quota: ENGINE_QUOTA_CAPABILITY ANTIGRAVITY_UNIFIED_QUOTA_REVISION_PREFIX ENGINE_QUOTA_TTL_MS ENGINE_QUOTA_REFRESH_MS;
    engine_tasks: SWARM_TASKS_CAPABILITY ENGINE_TASK_DETAILS_CAPABILITY;
    fragments: MAX_LOGICAL_FRAME_BYTES FRAGMENT_CAPABILITY FRAGMENT_BYTES;
    group_discussion: GROUP_DISCUSSION_WORKER_CAPABILITY GROUP_DISCUSSION_REMOTE_WORKER_CAPABILITY GROUP_DISCUSSION_MAX_MEMBERS
        GROUP_DISCUSSION_MAX_ROUNDS GROUP_DISCUSSION_TEXT_LIMIT GROUP_DISCUSSION_MAX_STEPS GROUP_DISCUSSION_PROPOSAL_LIMIT
        GROUP_DISCUSSION_SUMMARY_LIMIT GROUP_STANCE_FENCE GROUP_DISCUSSION_LATE_REPLY_CAPABILITY;
    group_discussion_peer: GROUP_DISCUSSION_PEER_ADMISSION_CAPABILITY;
    group_handoff: GROUP_PROJECT_TASKS_CAPABILITY GROUP_HANDOFFS_CAPABILITY GROUP_ROOM_MEMBER_IDENTITY_CAPABILITY GROUP_ROOM_TURN_RULES
        GROUP_PROJECT_TASK_RULES GROUP_TASK_QUESTION_RULES;
    group_members: GROUP_MAX_TOTAL_MEMBERS GROUP_AVATAR_LIMIT;
    group_schedules: GROUP_SCHEDULES_CAPABILITY GROUP_SCHEDULE_UNREGISTERED;
    group_workspaces: GROUP_WORKSPACES_CAPABILITY GROUP_WORKSPACES_LIMIT;
    index: MAX_FRAME_BYTES MAX_TEXT_BYTES CHUNK_BYTES MAX_FILE_BYTES AUDIO_RECORDING_CAPABILITY;
    infinite_canvas: CANVAS_AGENT_HOST_CAPABILITY CANVAS_TOOL_NAMES;
    instance: EXTERNAL_ROUTE_ALERT_UNCONFIGURED DEFERRED_DELIVERY_CAPABILITY;
    isolated_answer: ISOLATED_ANSWER_CAPABILITY ISOLATED_ANSWER_METHOD ISOLATED_ANSWER_CANCEL_METHOD ISOLATED_MESSAGE_CHARS
        ISOLATED_REPLY_CHARS ISOLATED_DOCUMENT_CHARS ISOLATED_OPEN_LIMIT ISOLATED_PAYLOAD_BYTES;
    model: DEEPSEEK_SETTINGS_CAPABILITY DEEPSEEK_SHORT_PREPARE_CAPABILITY OPENCODE_MODEL_PROBE_CAPABILITY MODEL_REFRESH_CAPABILITY
        CODEX_PICKER_CATALOG_CAPABILITY;
    native_input: NATIVE_INPUT_CAPABILITY NATIVE_REVIEW_INPUT_CAPABILITY;
    permission_options: PERMISSION_CHOICES;
    persona: PERSONA_MAX_LENGTH;
    pi_commands: PI_LIVE_COMMANDS;
    pi_session: PI_SESSION_CAPABILITY;
    plugin_agent: PLUGIN_AGENT_HOST_CAPABILITY MAX_PLUGIN_AGENT_TOOLS;
    prompt_queue: PROMPT_QUEUE_CAPABILITY PROMPT_QUEUE_PULL_CAPABILITY QUEUE_STEER_CAPABILITY PROMPT_QUEUE_ENGINES;
    run: RUN_CAPABILITY RUN_RECOVERY_CAPABILITY RUN_SCOPES_CAPABILITY RUN_FINAL_ANSWER_ELEMENT RUN_DELIVERY_ANSWER_ELEMENT
        RUN_ENTRY_LIMIT RUN_BYTE_LIMIT;
    run_changes: RUN_CHANGES_CAPABILITY;
    run_plan: MAX_RUN_PLAN_ITEMS MAX_RUN_PLAN_ITEM_CHARS MAX_RUN_PLAN_INPUT_CHARS RUN_PLAN_ACTIVITY;
    run_steer_marks: MAX_RUN_STEER_MARKS;
    side: SIDE_QUESTION_LIMIT SIDE_ANSWER_LIMIT SIDE_HISTORY_LIMIT SIDE_LEASE_MS SIDE_ATTACHMENT_COUNT_LIMIT SIDE_ATTACHMENT_FILE_BYTES
        SIDE_ATTACHMENT_IMAGE_BYTES SIDE_ATTACHMENT_TOTAL_BYTES;
    slash_command_registry: CORE_SLASH_COMMANDS;
    speed: SPEED_SETTINGS_CAPABILITY;
    steering_outcome: STEERING_OUTCOME_CAPABILITY STEERING_WORKBENCH_CAPABILITY;
    teamwork: TEAMWORK_OWNER_CONFIRMATION_MARKER;
    teamwork_progress: TEAMWORK_INPUT_STATUS_CAPABILITY;
    teamwork_question: TEAMWORK_AUTO_RESOLVE_ANSWER_NOTE;
    teamwork_stop: TEAMWORK_STOP_CAPABILITY;
    voice_settings: VOICE_POLICY_CAPABILITY;
    widget: MAX_WIDGET_BYTES;
    widget_settings: WIDGET_POLICY_CAPABILITY;
    workbench: WORKBENCH_CAPABILITY WORKBENCH_MARKDOWN_CAPABILITY WORKBENCH_MAX_BYTES WORKBENCH_RESULT_BYTES WORKBENCH_MARKDOWN_BYTES
        WORKBENCH_MARKDOWN_READ_MAX WORKBENCH_MARKDOWN_EDITS WORKBENCH_OPERATIONS MARKDOWN_MUTATIONS;
    workbench_design: WORKBENCH_DESIGN_OPEN_CAPABILITY WORKBENCH_SLIDES_CAPABILITY WORKBENCH_DESIGN_COMMENTS_CAPABILITY
        WORKBENCH_DESIGN_HISTORY_CAPABILITY DESIGN_FILE_BYTES;
    workspace_diff: WORKSPACE_DIFF_MAX_LINES WORKSPACE_DIFF_LINE_CHARS;
    }
}

type Port = fn() -> Schema;

fn schemas() -> Vec<(&'static str, Port)> {
    schemas! {
    agent_bus: agent_bus_mode_schema agent_bus_instruction_schema agent_bus_dispatch_schema agent_bus_event_schema;
    answer_followup: answer_followup_schema;
    background_task: background_task_schema;
    background_task_group: background_task_group_schema background_task_group_source_schema;
    bot_messages: bot_source_schema delivery_turn_outcome_schema;
    bot_restart: restart_blocker_schema;
    bots: create_bot_schema deepseek_source_settings_schema deepseek_source_patch_schema deepseek_source_error_schema
        deepseek_source_result_schema;
    capabilities: bot_capabilities_schema;
    chrome: chrome_settings_schema chrome_patch_schema chrome_error_schema;
    config_file_schema: resume_state_file_schema group_mode_file_schema workspace_profile_file_schema meeting_config_file_schema
        config_file_schema;
    context_usage: context_usage_schema;
    conversation_history: history_boundary_schema history_reason_schema history_capabilities_schema history_snapshot_schema
        history_action_schema history_context_schema history_origin_schema history_native_result_schema history_internal_snapshot_schema
        history_native_anchor_schema history_anchor_evidence_schema;
    custom_agents: custom_agent_id_schema custom_agent_path_schema custom_agent_arg_schema custom_agent_model_option_schema
        custom_agent_capabilities_schema custom_agent_probe_input_schema custom_agent_probe_failure_code_schema
        custom_agent_probe_result_schema;
    dashboard: dashboard_usage_bucket_schema bot_dashboard_schema;
    deepseek_config_source: deepseek_config_source_schema;
    diagnostics: diagnostic_query_schema diagnostic_event_schema diagnostic_page_schema;
    dispatch: bot_role_schema dispatch_engine_schema dispatch_mode_schema host_dispatch_preference_schema dispatcher_node_settings_schema
        dispatcher_settings_schema conversation_ticket_schema;
    effort: effort_value_schema effort_settings_schema effort_patch_schema effort_error_schema;
    engine_quota: quota_engine_schema quota_state_schema quota_availability_schema quota_reason_schema quota_auth_mode_schema
        quota_help_schema quota_window_schema quota_balance_schema quota_constraint_schema quota_pool_schema quota_snapshot_schema
        quota_scope_schema native_quota_request_schema native_quota_reply_schema;
    engine_settings: host_engine_schema discovery_rule_schema;
    engine_tasks: scoped_task_label_schema swarm_member_state_schema swarm_member_schema swarm_post_schema swarm_snapshot_schema
        engine_task_schema engine_task_detail_entry_schema engine_task_detail_workflow_agent_schema
        engine_task_detail_workflow_phase_schema engine_task_detail_usage_schema engine_task_detail_schema
        engine_task_detail_response_schema engine_task_snapshot_schema engine_task_control_result_schema engine_task_stop_schema
        engine_session_recovery_schema;
    group_discussion: group_discussion_speaker_schema group_stance_schema group_discussion_dispatch_schema;
    group_members: remote_group_avatar_member_schema group_local_session_dispatch_schema;
    group_recipients: remote_group_recipient_key_schema group_recipient_key_schema group_recipient_keys_schema;
    group_schedules: group_schedule_fire_result_schema group_schedule_turn_schema;
    group_workspaces: extra_workspace_paths_schema;
    index: id_schema text_schema json_schema extra_schema card_element_schema block_schema forwarding_schema
        group_discussion_message_schema message_schema conversation_schema;
    infinite_canvas: canvas_op_schema;
    instance: bot_runtime_status_schema;
    isolated_answer: isolated_exchange_schema isolated_unread_reason_schema isolated_answer_request_schema isolated_cancel_request_schema
        isolated_result_schema isolated_answer_error_schema isolated_answer_reply_schema;
    links: link_url_schema link_preview_style_schema link_preview_schema;
    model: model_value_schema model_choice_schema model_settings_schema model_patch_schema model_error_schema;
    native_input: native_input_capability_schema native_input_progress_schema native_input_action_schema
        native_input_control_result_schema;
    permissions: permission_choice_schema permission_option_schema permission_settings_schema permission_patch_schema
        permission_error_schema;
    persona: persona_settings_schema persona_patch_schema persona_error_schema;
    pi_commands: pi_session_command_schema;
    pi_session: pi_session_thinking_schema pi_session_ui_schema pi_session_state_schema pi_session_snapshot_schema
        pi_session_change_schema pi_session_rejection_schema pi_session_result_schema;
    plugin_agent: plugin_agent_id_schema plugin_agent_tool_name_schema plugin_agent_turn_summary_schema;
    queue_notice: queue_notice_schema;
    report: report_schema;
    routes: route_name_schema;
    run: run_scope_schema run_entry_schema run_summary_schema run_stop_reason_schema run_outcome_hint_schema scoped_journal_schema;
    run_plan: run_plan_item_schema;
    run_steer_marks: run_steer_marks_schema;
    saved_workspaces: bot_workspace_settings_schema bot_workspace_patch_schema bot_workspace_error_schema bot_workspace_result_schema;
    schedules: schedule_timing_schema schedule_settings_schema schedule_mutation_schema scheduled_task_schema;
    side: side_error_schema side_attachment_capability_schema side_capability_schema side_scope_schema side_attachment_ref_schema
        side_exchange_attachment_schema side_delivery_schema side_exchange_schema side_view_schema side_reply_schema;
    speed: speed_tier_id_schema speed_billing_impact_schema speed_reason_code_schema speed_tier_option_schema speed_settings_schema
        speed_patch_schema speed_error_schema speed_result_schema;
    steering: steer_reason_schema steer_request_schema steer_status_call_schema steer_call_schema steer_result_schema
        native_input_control_request_schema bot_steer_status_call_schema bot_steer_call_schema bot_steer_reconcile_call_schema;
    steering_outcome: steering_application_schema;
    teamwork: teamwork_question_policy_schema teamwork_resolved_question_schema;
    teamwork_stop: teamwork_stop_input_schema teamwork_work_outcome_schema teamwork_task_stop_receipt_schema teamwork_worker_stop_schema;
    teamwork_turn: teamwork_turn_schema;
    voice_presentation: transcription_state_schema;
    voice_settings: voice_routing_mode_schema;
    widget: widget_input_schema widget_schema;
    workbench: workbench_context_omitted_schema workbench_source_schema workbench_target_schema workbench_open_target_schema
        workbench_context_schema markdown_create_schema markdown_read_schema markdown_replace_schema markdown_patch_schema
        workbench_request_schema workbench_receipt_schema;
    workbench_design: design_format_schema design_path design_create_schema design_read_schema design_open_schema design_publish_schema
        design_history_list_schema;
    workspace_diff: workspace_diff_line_schema workspace_diff_hunk_schema;
    }
}

/// The case's input: a base value with one place replaced or removed.
fn input(bases: &[Value], case: &[Value]) -> Option<Value> {
    let base = &bases[case[1].as_u64().unwrap() as usize];
    let Some(path) = case.get(2).map(|path| path.as_array().unwrap()) else { return Some(base.clone()) };
    let value = case.get(3).map(unpack);
    let Some((last, parents)) = path.split_last() else { return value };
    let mut out = base.clone();
    let mut parent = &mut out;
    for key in parents {
        parent = match key {
            Value::String(name) => &mut parent[name.as_str()],
            index => &mut parent[index.as_u64().unwrap() as usize],
        };
    }
    match (last, value) {
        (Value::String(name), Some(value)) => parent[name.as_str()] = value,
        (Value::String(name), None) => {
            parent.as_object_mut().unwrap().shift_remove(name);
        }
        (index, value) => parent[index.as_u64().unwrap() as usize] = value.unwrap(),
    }
    Some(out)
}

fn issues(issues: &[Issue], message: bool) -> String {
    let key = |key: &Key| match key {
        Key::Name(name) => name.clone(),
        Key::Index(index) => index.to_string(),
    };
    let list: Vec<String> = issues.iter().map(|issue| format!("{}:{}", issue.path.iter().map(key).collect::<Vec<_>>().join("."), issue.code)).collect();
    let list = list.join(" ");
    // Sorted keys: only the order inside some issues differs from Zod.
    let sorted = || stringify(&sorted(&parse(zod_error(issues).message()).unwrap()));
    if message { format!("{list} {}", digest(&sorted())) } else { list }
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(entries) => {
            let entries: BTreeMap<_, _> = entries.iter().collect();
            Value::Object(entries.into_iter().map(|(key, value)| (key.clone(), sorted(value))).collect())
        }
        other => other.clone(),
    }
}

fn short(value: Option<&Value>) -> String {
    value.map_or("undefined".to_owned(), |value| stringify(value).chars().take(4000).collect())
}

#[test]
fn constants_match() {
    let all = vectors();
    let expected = all.obj_prop("constants").unwrap();
    let constants = constants();
    assert_eq!(constants.len(), expected.len());
    for (name, value) in constants {
        assert_eq!(Some(&value), expected.get(name), "{name}");
    }
}

#[test]
fn schemas_match() {
    let all = vectors();
    let mut ported: BTreeMap<_, _> = schemas().into_iter().collect();
    let mut wrong = Vec::new();
    for entry in all.arr_prop("validation").unwrap() {
        let name = entry.str_prop("schema").unwrap();
        let schema = ported.remove(name).unwrap_or_else(|| panic!("{name} is not in the list above"))();
        let bases: Vec<Value> = entry.arr_prop("bases").unwrap().iter().map(unpack).collect();
        for case in entry.arr_prop("cases").unwrap() {
            let case = case.as_array().unwrap();
            let input = input(&bases, case);
            let found = match schema.safe_parse(input.as_ref()) {
                Ok(out) if out.as_ref().map(stringify) == input.as_ref().map(stringify) => json!(0),
                Ok(out) => json!([out.as_ref().map(|out| {
                    let text = stringify(out);
                    if len16(&text) > 400 { format!("#{}", digest(&text)) } else { text }
                })]),
                // Issues without a digest differ in their message on purpose.
                Err(found) => issues(&found, !case[0].as_str().is_some_and(|text| text.ends_with(|ch: char| !ch.is_ascii_hexdigit()))).into(),
            };
            if found != case[0] {
                wrong.push(format!("{name} {}\n  expected {}\n  found    {}", short(input.as_ref()), case[0], short(Some(&found))));
            }
        }
    }
    assert!(ported.is_empty(), "not recorded, run the generator: {:?}", ported.keys());
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}

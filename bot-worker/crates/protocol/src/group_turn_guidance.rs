//! `src/client-protocol/group-turn-guidance.ts`
use tb_js::Value;
use tb_js::json::stringify;

pub fn group_project_assign_instructions(message_id: Option<&str>) -> String {
    let context = message_id.unwrap_or("CURRENT_MESSAGE");
    let args = format!(r#"groups assign --to NAME --text "assignment" --context-message {context} --request-id UNIQUE_ID"#);
    let mut lines = vec![
        "When a project task is requested and shell tools are available, use the matching bundled Host CLI (quote both environment values).".to_owned(),
        format!(r#"POSIX: `"$TAROBOT_NODE_EXECUTABLE" "$TAROBOT_CLI_ENTRYPOINT" {args}`."#),
        format!(r#"PowerShell: `& "$env:TAROBOT_NODE_EXECUTABLE" "$env:TAROBOT_CLI_ENTRYPOINT" {args}`."#),
    ];
    // `messageId ? [] : [...]` treats an empty id as missing, `??` above does not.
    if message_id.unwrap_or("").is_empty() {
        lines.push("Replace CURRENT_MESSAGE with the local message ID from this turn's Cross-Bot CLI context.".to_owned());
    }
    lines.push("Use one request ID per assignment. If delivery is uncertain, retry the same recipient and text with the same ID. Use the [task] text fallback only if the matching CLI is unavailable or explicitly unsupported, never after acceptance or an uncertain receipt.".to_owned());
    lines.join("\n")
}

/// `member` is `{ name, hostName, memberKey?, botId? }`.
pub fn group_room_member_identity(member: &Value) -> String {
    format!(
        "Assigned group member for this turn: {}. Use this member's name and host when identifying yourself. \
         Use the assigned identity even when the sender or quoted history names another member. Keep routing identifiers out of your reply.",
        stringify(member)
    )
}

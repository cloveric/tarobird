//! What the native commands answer, in the three languages of the App.
//! Converted by script from the tables in `src/codex/pi-native-commands.ts`;
//! `vectors/pi-native-copy.ts` records every entry of the original.
use tb_js::json::number_text;
use tb_js::string::join_present;
use tb_locale::Locale;

use super::{number, one_line};

/// One language. A template that takes values is a function.
pub(super) struct Copy {
    pub cancelled: &'static str,
    pub unchanged: &'static str,
    pub done: &'static str,
    pub no_arguments: fn(&str) -> String,
    pub busy: fn(&str) -> String,
    pub bridge_unavailable: fn(&str) -> String,
    pub uncertain: fn(&str) -> String,
    pub rejected_model: &'static str,
    pub rejected_thinking: fn(&str) -> String,
    pub rejected_not_found: &'static str,
    pub rejected_invalid: fn(&str) -> String,
    pub failed: fn(&str, &str) -> String,
    pub invalid_choice: &'static str,
    pub too_many_rounds: &'static str,
    pub narrow_hint: fn(f64, f64) -> String,
    pub narrow_none: fn(&str) -> String,
    pub more: fn(f64) -> String,
    pub current: &'static str,
    pub mark: fn(&str) -> String,
    pub quote: fn(&str) -> String,
    pub list: fn(&[String]) -> String,
    pub sentences: fn(&[String]) -> String,
    pub no_models: &'static str,
    pub model_provider_title: &'static str,
    pub model_provider_message: &'static str,
    pub model_provider_count: fn(f64) -> String,
    pub model_title: &'static str,
    pub model_message: &'static str,
    pub model_placeholder: &'static str,
    pub model_candidates: fn(&str) -> String,
    pub model_no_match: fn(&str) -> String,
    pub model_list_header: fn(f64) -> String,
    pub model_list_hint: &'static str,
    pub model_set: fn(&str, &str, &str, Option<&str>) -> String,
    pub thinking_title: &'static str,
    pub thinking_message: &'static str,
    pub thinking_unsupported: &'static str,
    pub thinking_unknown: fn(&str, &str) -> String,
    pub thinking_set: fn(&str) -> String,
    pub thinking_list: fn(&str, &str) -> String,
    pub name_show: fn(&str) -> String,
    pub name_usage: &'static str,
    pub name_set: fn(&str) -> String,
    pub session_title: fn(&str, Option<&str>) -> String,
    pub session_model: fn(&str, &str) -> String,
    pub session_no_model: &'static str,
    pub session_messages: fn(f64, f64, f64, f64) -> String,
    pub session_tokens: fn(f64, f64, f64, f64, f64) -> String,
    pub session_cost: fn(&str) -> String,
    pub session_cost_by_model: fn(&str, &str, &str) -> String,
    pub session_cost_other: &'static str,
    pub session_context: fn(&str, f64) -> String,
    pub session_context_pending: fn(f64) -> String,
    pub session_state: fn(&str) -> String,
    pub state_idle: &'static str,
    pub state_running: &'static str,
    pub state_compacting: &'static str,
    pub copy_none: &'static str,
    pub compact_done: fn(Option<f64>, Option<f64>) -> String,
    pub export_jsonl_done: fn(&str, f64) -> String,
    pub export_no_output: &'static str,
    pub export_done: fn(&str) -> String,
    pub export_done_workspace: fn(&str) -> String,
    pub export_redirected: &'static str,
    pub import_usage: &'static str,
    pub import_not_found: fn(&str) -> String,
    pub import_not_session: fn(&str) -> String,
    pub import_other_workspace: fn(&str) -> String,
    pub import_already_present: fn(&str) -> String,
    pub import_needs_card: &'static str,
    pub import_title: &'static str,
    pub import_confirm: fn(&str, &str) -> String,
    pub import_yes: &'static str,
    pub import_no: &'static str,
    pub import_done: fn(&str) -> String,
    pub import_cancelled: &'static str,
    pub trust_title: &'static str,
    pub trust_no_files: &'static str,
    pub trust_notice: &'static str,
    pub trust_recorded_yes: &'static str,
    pub trust_recorded_no: &'static str,
    pub trust_recorded_none: &'static str,
    pub trust_loaded: &'static str,
    pub trust_not_loaded: &'static str,
    pub trust_yes: &'static str,
    pub trust_no: &'static str,
    pub trust_hint: &'static str,
    pub trust_usage: &'static str,
    pub trust_set_yes: fn(Option<bool>) -> String,
    pub trust_set_no: &'static str,
    pub trust_already_yes: &'static str,
    pub trust_already_no: &'static str,
    pub scope_title: &'static str,
    pub scope_current: fn(&str) -> String,
    pub scope_none: &'static str,
    pub scope_native: fn(&str) -> String,
    pub scope_native_none: &'static str,
    pub scope_effect: &'static str,
    pub scope_hint: &'static str,
    pub scope_card_message: &'static str,
    pub scope_provider_message: &'static str,
    pub scope_provider_count: fn(f64, f64) -> String,
    pub scope_models_message: &'static str,
    pub scope_save: fn(f64) -> String,
    pub scope_in_scope: &'static str,
    pub scope_nothing: &'static str,
    pub scope_not_saved: &'static str,
    pub scope_set: fn(&str) -> String,
    pub scope_cleared: fn(bool) -> String,
    pub scope_already_clear: &'static str,
    pub scope_unknown: fn(&str) -> String,
    pub scope_ambiguous: fn(&str) -> String,
    pub model_all: &'static str,
    pub model_scope_message: &'static str,
    pub reload_done: &'static str,
    pub clone_done: &'static str,
    pub clone_cancelled: &'static str,
    pub new_done: &'static str,
    pub new_cancelled: &'static str,
    pub fork_none: &'static str,
    pub fork_title: &'static str,
    pub fork_message: &'static str,
    pub fork_placeholder: &'static str,
    pub fork_list_header: &'static str,
    pub fork_list_hint: &'static str,
    pub fork_done: fn(&str) -> String,
    pub fork_cancelled: &'static str,
    pub tree_none: &'static str,
    pub tree_none_filtered: fn(&str) -> String,
    pub tree_title: &'static str,
    pub tree_message: &'static str,
    pub tree_placeholder: &'static str,
    pub tree_list_header: &'static str,
    pub tree_list_hint: &'static str,
    pub tree_leaf: &'static str,
    pub tree_on_branch: &'static str,
    pub tree_other_branch: &'static str,
    pub tree_kind: fn(&str) -> String,
    pub tree_already: &'static str,
    pub tree_summary_title: &'static str,
    pub tree_summary_message: &'static str,
    pub tree_summary_no: &'static str,
    pub tree_summary_yes: &'static str,
    pub tree_summary_custom: &'static str,
    pub tree_summary_instructions: &'static str,
    pub tree_done: fn(&str) -> String,
    pub tree_cancelled: &'static str,
    pub tree_label_set: fn(&str) -> String,
    pub tree_label_cleared: &'static str,
    pub settings_title: &'static str,
    pub settings_message: &'static str,
    pub settings_value_title: fn(&str) -> String,
    pub settings_confirm_title: &'static str,
    pub settings_confirm_message: fn(&str, &str) -> String,
    pub settings_confirm_yes: &'static str,
    pub settings_confirm_no: &'static str,
    pub settings_done: fn(&str, &str) -> String,
    pub settings_list: fn(&str) -> String,
    pub settings_needs_confirm: fn(&str, &str, &str) -> String,
    pub settings_unknown: fn(&str) -> String,
    pub settings_line: fn(&str, &str, &str) -> String,
    pub setting_steering: &'static str,
    pub setting_follow_up: &'static str,
    pub setting_auto_compaction: &'static str,
    pub setting_auto_retry: &'static str,
    pub value_all: &'static str,
    pub value_one: &'static str,
    pub value_on: &'static str,
    pub value_off: &'static str,
    pub value_unknown: &'static str,
    pub host_resume: &'static str,
    pub host_quit: &'static str,
    pub terminal_login: fn(&str) -> String,
    pub terminal_logout: &'static str,
    pub terminal_share: &'static str,
    pub terminal_bug: &'static str,
    pub terminal_hotkeys: &'static str,
    pub terminal_changelog: &'static str,
    pub terminal_only: fn(&str) -> String,
    pub bash_needs_approval: &'static str,
    pub bash_denied: &'static str,
    pub bash_exit: fn(f64) -> String,
    pub bash_cancelled: &'static str,
    pub bash_no_exit: &'static str,
    pub bash_excluded: &'static str,
    pub bash_no_output: &'static str,
    pub bash_tail: &'static str,
    pub bash_truncated: fn(&str) -> String,
}

pub(super) fn copy(locale: Locale) -> &'static Copy {
    match locale {
        Locale::En => &EN,
        Locale::Zh => &ZH,
        Locale::Ja => &JA,
    }
}

static EN: Copy = Copy {
    cancelled: "Cancelled. Nothing was changed.",
    unchanged: "Nothing was changed.",
    done: "Done.",
    no_arguments: |name| format!("/{name} takes no arguments. Nothing was changed."),
    busy: |name| format!("The session is busy. {name} needs it idle; send it again when the current reply has finished."),
    bridge_unavailable: |name| format!("The TaroBird bridge is not connected for this session, so {name} cannot run."),
    uncertain: |name| {
        format!(
            "An earlier model or thinking change in this session got no confirmed answer and may still take effect, so {name} was not attempted. Restart the Bot to change them again."
        )
    },
    rejected_model: "That model is not available in this session. Its provider may not be signed in.",
    rejected_thinking: |allowed| {
        format!(
            "The current model does not support that thinking level.{}",
            if !allowed.is_empty() { format!(" Supported: {allowed}.") } else { String::new() }
        )
    },
    rejected_not_found: "That entry was not found in this session.",
    rejected_invalid: |allowed| format!("That value was not accepted.{}", if !allowed.is_empty() { format!(" Allowed: {allowed}.") } else { String::new() }),
    failed: |name, detail| format!("{name} failed.{}", if !detail.is_empty() { format!(" {detail}") } else { String::new() }),
    invalid_choice: "That choice is not in the list. Nothing was changed.",
    too_many_rounds: "The list is still too long to choose from. Send the command with a more specific value.",
    narrow_hint: |shown, total| format!("{} entries; the first {} are shown. Type part of a name to narrow the list.", number(total), number_text(shown)),
    narrow_none: |text| format!("Nothing matches \"{}\".", one_line(text, 60)),
    more: |count| format!("… and {} more.", number(count)),
    current: "current",
    mark: |text| format!(" ({text})"),
    quote: |text| format!("\"{text}\""),
    list: |items| items.join(", "),
    sentences: |parts| join_present(parts, " "),
    no_models: "No model is available. Sign in to a provider in a terminal with `pi auth login <provider>`; TaroBird uses the same sign-in.",
    model_provider_title: "Provider",
    model_provider_message: "Choose a provider, then a model.",
    model_provider_count: |count| format!("{} models", number(count)),
    model_title: "Model",
    model_message: "Choose a model for this conversation.",
    model_placeholder: "Type a model id or part of its name",
    model_candidates: |reference| format!("\"{}\" matches several models.", one_line(reference, 60)),
    model_no_match: |reference| format!("No available model matches \"{}\". Nothing was changed.", one_line(reference, 60)),
    model_list_header: |count| format!("{} models are available:", number(count)),
    model_list_hint: "Send `/model <provider>/<id>` to switch.",
    model_set: |name, reference, level, before| {
        format!(
            "Model set to {name} ({reference}). Thinking level: {level}{}. This changes the current conversation only; the Bot default is a separate setting.",
            if before.is_some_and(|text| !text.is_empty()) && before != Some(level) { format!(" (was {})", before.unwrap_or_default()) } else { String::new() }
        )
    },
    thinking_title: "Thinking level",
    thinking_message: "Choose a thinking level for this conversation.",
    thinking_unsupported: "The current model does not support thinking. The level stays off.",
    thinking_unknown: |value, allowed| format!("Unknown thinking level \"{}\". Available levels: {allowed}.", one_line(value, 40)),
    thinking_set: |level| format!("Thinking level: {level}. This changes the current conversation only."),
    thinking_list: |level, allowed| format!("Thinking level: {level}. Available: {allowed}. Send `/thinking <level>` to change it."),
    name_show: |name| format!("Session name: {name}"),
    name_usage: "This session has no name. Send `/name <name>` to set one.",
    name_set: |name| format!("Session name set: {name}"),
    session_title: |id, name| {
        if name.is_some_and(|text| !text.is_empty()) { format!("Session {} ({id})", name.unwrap_or_default()) } else { format!("Session {id}") }
    },
    session_model: |reference, level| format!("Model: {reference} · thinking {level}"),
    session_no_model: "Model: none available",
    session_messages: |total, user, assistant, tools| {
        format!("Messages: {} ({} from you, {} replies, {} tool calls)", number(total), number(user), number(assistant), number(tools))
    },
    session_tokens: |input, output, read, write, total| {
        format!("Tokens: {} in · {} out · {} cache read · {} cache write · {} total", number(input), number(output), number(read), number(write), number(total))
    },
    session_cost: |cost| format!("Cost: {cost} at list price"),
    session_cost_by_model: |key, cost, tokens| format!("  {key}: {cost} ({tokens} tokens)"),
    session_cost_other: "Tool and summary calls",
    session_context: |percent, window| format!("Context: {percent} of {} tokens", number(window)),
    session_context_pending: |window| format!("Context: not measured yet after compaction (window {} tokens)", number(window)),
    session_state: |state| format!("State: {state}"),
    state_idle: "idle",
    state_running: "replying",
    state_compacting: "compacting",
    copy_none: "There is no reply to copy yet.",
    compact_done: |before, after| {
        format!(
            "Context compacted.{}{}",
            before.map_or_else(String::new, |before| format!(" Before: {} tokens.", number(before))),
            after.map_or_else(String::new, |after| format!(" After: about {} tokens.", number(after)))
        )
    },
    export_jsonl_done: |file, entries| {
        format!(
            "Session exported to {file}: {} entries of the current branch, in Pi's own session format. The file is delivered in this conversation.",
            number(entries)
        )
    },
    export_no_output: "Exports from TaroBird are delivered through the conversation, and there is no output to deliver one to here. Nothing was written.",
    export_done: |file| format!("Session exported to {file}. The file is delivered in this conversation."),
    export_done_workspace: |file| format!("Session exported to {file} in the workspace."),
    export_redirected: "The requested location was not used; exports from TaroBird go to the conversation's own output.",
    import_usage: "Send `/import <path>` with the path of a Pi session file (.jsonl) on this computer.",
    import_not_found: |file| format!("{file} was not found or cannot be read. Nothing was imported."),
    import_not_session: |file| format!("{file} is not a Pi session file. Nothing was imported."),
    import_other_workspace: |file| {
        format!(
            "{file} was recorded in a different working directory. Pi runs a session's tools in the directory recorded in that session, which is not this Bot's workspace, so it is not imported here."
        )
    },
    import_already_present: |file| format!("{file} is already among this Bot's sessions. Open it from the session list with /resume."),
    import_needs_card: "Importing switches this conversation to another session, so it needs a confirmation card, and this surface cannot show one. Nothing was imported.",
    import_title: "Import session",
    import_confirm: |file, name| {
        format!(
            "Continue this conversation in the session from {file}{}? The current session stays available to resume. The file is copied on this computer; nothing is uploaded.",
            if !name.is_empty() { format!(" (\"{name}\")") } else { String::new() }
        )
    },
    import_yes: "Import and switch",
    import_no: "Keep the current session",
    import_done: |file| format!("Imported {file}. This conversation now continues in that session; the previous one can still be resumed."),
    import_cancelled: "The import was cancelled. Nothing was changed.",
    trust_title: "Project files",
    trust_no_files: "This workspace has no project-local Pi files (a .pi folder or .agents/skills), so there is nothing to decide.",
    trust_notice: "This workspace has project-local Pi files, which can include settings, extensions, skills, prompts and MCP servers. Extensions and MCP servers in the project run code on this computer. Your answer applies to this workspace for this Bot only; Pi's own trust list, which the terminal uses, is not changed.",
    trust_recorded_yes: "Recorded answer: trusted.",
    trust_recorded_no: "Recorded answer: do not load.",
    trust_recorded_none: "No answer is recorded yet.",
    trust_loaded: "The running Pi process has loaded them.",
    trust_not_loaded: "The running Pi process has not loaded them.",
    trust_yes: "Trust and load",
    trust_no: "Do not load",
    trust_hint: "Send `/trust yes` to trust and load them, or `/trust no` to leave them out.",
    trust_usage: "Use `/trust yes` or `/trust no`. Nothing was changed.",
    trust_set_yes: |loaded| {
        format!(
            "Project files are now trusted for this workspace and this Bot.{} Pi's own trust list is unchanged.",
            if loaded == Some(true) {
                " Pi has loaded them.".to_owned()
            } else if loaded == Some(false) {
                " Pi has not loaded them yet.".to_owned()
            } else {
                String::new()
            }
        )
    },
    trust_set_no: "Project files will not be loaded for this workspace and this Bot. Pi's own trust list is unchanged.",
    trust_already_yes: "Project files are already trusted and loaded for this workspace. Nothing was changed.",
    trust_already_no: "Project files are already left out for this workspace. Nothing was changed.",
    scope_title: "Model scope",
    scope_current: |list| format!("This Bot's scope: {list}."),
    scope_none: "This Bot has no model scope.",
    scope_native: |list| {
        format!(
            "Your global Pi list (enabledModels) is {list}. It applies while this Bot has no scope of its own, and it is changed in a Pi terminal with /scoped-models because it affects every Pi session."
        )
    },
    scope_native_none: "Your global Pi list (enabledModels) is not set. That list is changed in a Pi terminal with /scoped-models because it affects every Pi session.",
    scope_effect: "Models in scope are listed first in /model. A new session starts on Pi's default model if it is in scope, otherwise on the first scoped model. Sessions that already exist keep their model.",
    scope_hint: "Send `/scoped-models <provider>/<id>,<provider>/<id>` to set this Bot's scope, or `/scoped-models clear` to remove it.",
    scope_card_message: "Choose the models for this Bot's scope. Your selection replaces the current scope.",
    scope_provider_message: "Choose a provider to pick models from.",
    scope_provider_count: |count, selected| {
        format!("{} models{}", number(count), if selected != 0.0 { format!(" · {} selected", number(selected)) } else { String::new() })
    },
    scope_models_message: "Choose the models to add from this provider.",
    scope_save: |count| format!("Save the {} selected models", number(count)),
    scope_in_scope: "in scope",
    scope_nothing: "Nothing was selected, so the scope is unchanged. `/scoped-models clear` removes it.",
    scope_not_saved: "Nothing was saved: the selection was never confirmed with Save, so this Bot's scope is unchanged. Send `/scoped-models` again, or name the models directly: `/scoped-models provider/id, provider/id`.",
    scope_set: |list| format!("This Bot's scope is now {list}."),
    scope_cleared: |native| {
        format!(
            "This Bot's scope is cleared.{}",
            if native { " Your global Pi list applies again.".to_owned() } else { " Every available model is offered as before.".to_owned() }
        )
    },
    scope_already_clear: "This Bot has no model scope to clear. Nothing was changed.",
    scope_unknown: |list| format!("No available model matches {list}."),
    scope_ambiguous: |list| format!("More than one model matches {list}; write each as provider/id."),
    model_all: "All models",
    model_scope_message: "The models in this Bot's scope come first.",
    reload_done: "Reloaded extensions, skills, prompt templates and context files.",
    clone_done: "Cloned to a new session. This conversation now continues in the copy.",
    clone_cancelled: "The clone was cancelled. Nothing was changed.",
    new_done: "Started a new session. This conversation now continues there.",
    new_cancelled: "Starting a new session was cancelled. Nothing was changed.",
    fork_none: "There are no messages to fork from yet.",
    fork_title: "Fork",
    fork_message: "Choose the message to fork from. The new session ends just before it.",
    fork_placeholder: "Type part of the message",
    fork_list_header: "Messages you can fork from, newest first:",
    fork_list_hint: "Send `/fork <number>` to fork from one.",
    fork_done: |text| {
        format!(
            "Forked to a new session. This conversation now continues there.{}",
            if !text.is_empty() { format!(" The message at the fork point, ready to send again:\n\n{text}") } else { String::new() }
        )
    },
    fork_cancelled: "The fork was cancelled. Nothing was changed.",
    tree_none: "This session has no entries yet.",
    tree_none_filtered: |filter| format!("No entries match Pi's tree filter \"{filter}\". Send `/tree <entry id>` to go to a specific entry."),
    tree_title: "Session tree",
    tree_message: "Choose the point to go back to.",
    tree_placeholder: "Type part of a message or label",
    tree_list_header: "Points in this session, newest first:",
    tree_list_hint: "Send `/tree <number>` to go there, `/tree <number> summarize [instructions]` to summarize the branch you leave, or `/tree label <number> [text]` to set or clear a label.",
    tree_leaf: "current position",
    tree_on_branch: "current branch",
    tree_other_branch: "other branch",
    tree_kind: |kind| {
        match kind {
            "assistant" => "reply",
            "toolResult" => "tool result",
            "bashExecution" => "shell",
            "compaction" => "compaction",
            "branch_summary" => "branch summary",
            "custom_message" => "extension message",
            other => other,
        }
        .to_owned()
    },
    tree_already: "Already at this point.",
    tree_summary_title: "Summarize branch?",
    tree_summary_message: "A summary of the branch you leave can be kept in the session.",
    tree_summary_no: "No summary",
    tree_summary_yes: "Summarize",
    tree_summary_custom: "Summarize with custom instructions",
    tree_summary_instructions: "Summary instructions",
    tree_done: |text| {
        format!(
            "Moved to the selected point.{}",
            if !text.is_empty() { format!(" The message at that point, ready to send again:\n\n{text}") } else { String::new() }
        )
    },
    tree_cancelled: "Navigation was cancelled. Nothing was changed.",
    tree_label_set: |label| format!("Label set: {label}"),
    tree_label_cleared: "Label removed.",
    settings_title: "Pi settings",
    settings_message: "These are global Pi settings: a change applies to every Pi session on this computer, the terminal included. Other settings are edited in Pi's settings.json or with /settings in a Pi terminal.",
    settings_value_title: |label| label.to_owned(),
    settings_confirm_title: "Change global Pi setting",
    settings_confirm_message: |label, value| format!("Set {label} to {value} for every Pi session on this computer, the terminal included?"),
    settings_confirm_yes: "Change it",
    settings_confirm_no: "Keep the current value",
    settings_done: |label, value| format!("{label} is now {value}. This is a global Pi setting, so it also applies in the terminal."),
    settings_list: |lines| {
        format!(
            "Global Pi settings that can be changed here:\n{lines}\nSend `/settings <name> <value> confirm` to change one; it applies to every Pi session, the terminal included. Other settings are edited in Pi's settings.json or with /settings in a Pi terminal."
        )
    },
    settings_needs_confirm: |label, value, form| {
        format!("This would set {label} to {value} for every Pi session on this computer, the terminal included. Send `{form}` to apply it.")
    },
    settings_unknown: |allowed| format!("Use one of: {allowed}. Nothing was changed."),
    settings_line: |name, label, value| format!("- {name} ({label}): {value}"),
    setting_steering: "Steering mode",
    setting_follow_up: "Follow-up mode",
    setting_auto_compaction: "Auto-compaction",
    setting_auto_retry: "Auto-retry",
    value_all: "all at once (all)",
    value_one: "one at a time (one-at-a-time)",
    value_on: "on",
    value_off: "off",
    value_unknown: "not reported by Pi",
    host_resume: "TaroBird resumes Pi sessions from its own session list. Nothing was changed here.",
    host_quit: "TaroBird starts and stops the Pi process itself, so there is nothing to quit here.",
    terminal_login: |provider| format!("Signing in needs a terminal: run `pi auth login {provider}` there. TaroBird uses the same sign-in."),
    terminal_logout: "Signing out is done in a terminal: run `pi auth logout <provider>` there. TaroBird uses the same sign-in, so it applies here too.",
    terminal_share: "Sharing uploads the session to an outside service, and TaroBird does not do that from a conversation. Nothing was uploaded. /export gives you a local HTML copy.",
    terminal_bug: "Bug reports are sent from a Pi terminal with /bug. Nothing was uploaded from TaroBird.",
    terminal_hotkeys: "Keyboard shortcuts belong to Pi's terminal interface and do not apply here.",
    terminal_changelog: "The changelog is shown in a Pi terminal with /changelog, and in Pi's release notes.",
    terminal_only: |name| format!("/{name} only works in Pi's terminal interface. Nothing was done here."),
    bash_needs_approval: "Shell commands need your approval in this mode, and this surface cannot ask for it. Nothing was run.",
    bash_denied: "Not approved. Nothing was run.",
    bash_exit: |code| format!("Exit code {}.", number_text(code)),
    bash_cancelled: "The command was cancelled.",
    bash_no_exit: "The command ended without an exit code.",
    bash_excluded: "The output is kept out of the model's context.",
    bash_no_output: "(no output)",
    bash_tail: "Earlier output is omitted here.",
    bash_truncated: |file| format!("Pi truncated the output; the full log is at {file}."),
};

static ZH: Copy = Copy {
    cancelled: "已取消，没有任何改动。",
    unchanged: "没有任何改动。",
    done: "已完成。",
    no_arguments: |name| format!("/{name} 不带参数，没有任何改动。"),
    busy: |name| format!("会话正在运行，{name} 需要等它空闲。当前回复结束后再发一次。"),
    bridge_unavailable: |name| format!("这个会话没有连上 TaroBird 桥接，{name} 无法执行。"),
    uncertain: |name| format!("这个会话里之前一次模型或思考级别的更改没有得到确认，可能稍后才生效，所以没有执行 {name}。重启 Bot 后可以再改。"),
    rejected_model: "这个会话里用不了该模型，可能是对应的 provider 还没登录。",
    rejected_thinking: |allowed| {
        format!("当前模型不支持这个思考级别。{}", if !allowed.is_empty() { format!("支持的级别：{allowed}。") } else { String::new() })
    },
    rejected_not_found: "这个会话里找不到该条目。",
    rejected_invalid: |allowed| format!("这个值没有被接受。{}", if !allowed.is_empty() { format!("可用的值：{allowed}。") } else { String::new() }),
    failed: |name, detail| format!("{name} 没有成功。{detail}"),
    invalid_choice: "列表里没有这个选项，没有任何改动。",
    too_many_rounds: "候选仍然太多，无法选择。请在命令里写得更具体一些。",
    narrow_hint: |shown, total| format!("共 {} 项，这里列出前 {} 项。输入名称的一部分可以缩小范围。", number(total), number_text(shown)),
    narrow_none: |text| format!("没有匹配“{}”的项。", one_line(text, 60)),
    more: |count| format!("……还有 {} 项。", number(count)),
    current: "当前",
    mark: |text| format!("（{text}）"),
    quote: |text| format!("“{text}”"),
    list: |items| items.join("、"),
    sentences: |parts| join_present(parts, ""),
    no_models: "目前没有可用的模型。请在终端里用 `pi auth login <provider>` 登录一个 provider，TaroBird 与终端共用登录状态。",
    model_provider_title: "Provider",
    model_provider_message: "先选 provider，再选模型。",
    model_provider_count: |count| format!("{} 个模型", number(count)),
    model_title: "模型",
    model_message: "为当前对话选择模型。",
    model_placeholder: "输入模型 id 或名称的一部分",
    model_candidates: |reference| format!("“{}”对应多个模型。", one_line(reference, 60)),
    model_no_match: |reference| format!("没有可用模型匹配“{}”，没有任何改动。", one_line(reference, 60)),
    model_list_header: |count| format!("共 {} 个可用模型：", number(count)),
    model_list_hint: "发送 `/model <provider>/<id>` 切换。",
    model_set: |name, reference, level, before| {
        format!(
            "已切换到 {name}（{reference}），思考级别 {level}{}。只对当前对话生效，Bot 的默认模型是另一项设置。",
            if before.is_some_and(|text| !text.is_empty()) && before != Some(level) {
                format!("（原为 {}）", before.unwrap_or_default())
            } else {
                String::new()
            }
        )
    },
    thinking_title: "思考级别",
    thinking_message: "为当前对话选择思考级别。",
    thinking_unsupported: "当前模型不支持思考，级别保持 off。",
    thinking_unknown: |value, allowed| format!("没有“{}”这个思考级别。可用级别：{allowed}。", one_line(value, 40)),
    thinking_set: |level| format!("思考级别已设为 {level}，只对当前对话生效。"),
    thinking_list: |level, allowed| format!("当前思考级别 {level}。可用级别：{allowed}。发送 `/thinking <级别>` 修改。"),
    name_show: |name| format!("会话名称：{name}"),
    name_usage: "这个会话还没有名称。发送 `/name <名称>` 设置。",
    name_set: |name| format!("会话名称已设为：{name}"),
    session_title: |id, name| {
        if name.is_some_and(|text| !text.is_empty()) { format!("会话 {}（{id}）", name.unwrap_or_default()) } else { format!("会话 {id}") }
    },
    session_model: |reference, level| format!("模型：{reference} · 思考级别 {level}"),
    session_no_model: "模型：暂无可用模型",
    session_messages: |total, user, assistant, tools| {
        format!("消息：{} 条（你发的 {} 条，回复 {} 条，工具调用 {} 次）", number(total), number(user), number(assistant), number(tools))
    },
    session_tokens: |input, output, read, write, total| {
        format!("Token：输入 {} · 输出 {} · 缓存读取 {} · 缓存写入 {} · 合计 {}", number(input), number(output), number(read), number(write), number(total))
    },
    session_cost: |cost| format!("成本：{cost}（按标价计算）"),
    session_cost_by_model: |key, cost, tokens| format!("  {key}：{cost}（{tokens} token）"),
    session_cost_other: "工具与摘要调用",
    session_context: |percent, window| format!("上下文：已用 {percent}，窗口 {} token", number(window)),
    session_context_pending: |window| format!("上下文：压缩后尚未重新计量（窗口 {} token）", number(window)),
    session_state: |state| format!("状态：{state}"),
    state_idle: "空闲",
    state_running: "正在回复",
    state_compacting: "正在压缩",
    copy_none: "还没有可以复制的回复。",
    compact_done: |before, after| {
        format!(
            "上下文已压缩。{}{}",
            before.map_or_else(String::new, |before| format!("压缩前 {} token。", number(before))),
            after.map_or_else(String::new, |after| format!("压缩后约 {} token。", number(after)))
        )
    },
    export_jsonl_done: |file, entries| format!("会话已导出为 {file}：当前分支的 {} 个条目，Pi 原生会话格式。文件会在这个对话里送达。", number(entries)),
    export_no_output: "TaroBird 里的导出通过对话送达，而这里没有可以送达的输出位置。没有写入任何文件。",
    export_done: |file| format!("会话已导出为 {file}，文件会在这个对话里送达。"),
    export_done_workspace: |file| format!("会话已导出到工作区里的 {file}。"),
    export_redirected: "没有使用你指定的位置：TaroBird 里的导出统一放到对话自己的输出里。",
    import_usage: "发送 `/import <路径>`，路径是这台电脑上的 Pi 会话文件（.jsonl）。",
    import_not_found: |file| format!("找不到 {file}，或者无法读取。没有导入任何内容。"),
    import_not_session: |file| format!("{file} 不是 Pi 会话文件。没有导入任何内容。"),
    import_other_workspace: |file| format!("{file} 记录的是另一个工作目录。Pi 会在会话里记录的目录中运行工具，而那不是这个 Bot 的工作区，所以不在这里导入。"),
    import_already_present: |file| format!("{file} 已经在这个 Bot 的会话里了，用 /resume 从会话列表打开它。"),
    import_needs_card: "导入会把这个对话切换到另一个会话，需要一张确认卡片，而这个入口无法显示卡片。没有导入任何内容。",
    import_title: "导入会话",
    import_confirm: |file, name| {
        format!(
            "让这个对话改在 {file}{}里的会话中继续？当前会话仍然可以恢复。文件只在这台电脑上复制，不会上传任何内容。",
            if !name.is_empty() { format!("（“{name}”）") } else { String::new() }
        )
    },
    import_yes: "导入并切换",
    import_no: "保留当前会话",
    import_done: |file| format!("已导入 {file}，这个对话接下来在该会话里继续，原来的会话仍然可以恢复。"),
    import_cancelled: "导入被取消，没有任何改动。",
    trust_title: "项目文件",
    trust_no_files: "这个工作区里没有项目级 Pi 文件（.pi 目录或 .agents/skills），不需要做信任决定。",
    trust_notice: "这个工作区里有项目级 Pi 文件，可能包含设置、扩展、技能、提示模板和 MCP 服务。其中的扩展和 MCP 服务会在这台电脑上执行代码。你的选择只对这个 Bot 的这个工作区生效，Pi 自己的信任列表（终端使用的那份）不会改动。",
    trust_recorded_yes: "已记录的选择：信任。",
    trust_recorded_no: "已记录的选择：不加载。",
    trust_recorded_none: "还没有记录过选择。",
    trust_loaded: "当前运行的 Pi 进程已经加载了这些文件。",
    trust_not_loaded: "当前运行的 Pi 进程没有加载这些文件。",
    trust_yes: "信任并加载",
    trust_no: "不加载",
    trust_hint: "发送 `/trust yes` 信任并加载，或发送 `/trust no` 不加载。",
    trust_usage: "请使用 `/trust yes` 或 `/trust no`。没有任何改动。",
    trust_set_yes: |loaded| {
        format!(
            "已信任这个工作区的项目文件，只对这个 Bot 生效。{}Pi 自己的信任列表没有改动。",
            if loaded == Some(true) {
                "Pi 已经加载了它们。".to_owned()
            } else if loaded == Some(false) {
                "Pi 还没有加载它们。".to_owned()
            } else {
                String::new()
            }
        )
    },
    trust_set_no: "这个工作区的项目文件不会被加载，只对这个 Bot 生效。Pi 自己的信任列表没有改动。",
    trust_already_yes: "这个工作区的项目文件已经被信任并加载，没有任何改动。",
    trust_already_no: "这个工作区的项目文件本来就没有加载，没有任何改动。",
    scope_title: "模型范围",
    scope_current: |list| format!("这个 Bot 的模型范围：{list}。"),
    scope_none: "这个 Bot 没有设置模型范围。",
    scope_native: |list| {
        format!(
            "你的 Pi 全局列表（enabledModels）是 {list}。这个 Bot 没有自己的范围时由它生效；它会影响所有 Pi 会话，所以要在 Pi 终端里用 /scoped-models 修改。"
        )
    },
    scope_native_none: "你的 Pi 全局列表（enabledModels）没有设置。它会影响所有 Pi 会话，所以要在 Pi 终端里用 /scoped-models 修改。",
    scope_effect: "范围内的模型会排在 /model 列表的最前面。新会话在 Pi 默认模型属于范围时用默认模型，否则用范围里的第一个模型。已有的会话保持各自的模型。",
    scope_hint: "发送 `/scoped-models <provider>/<id>,<provider>/<id>` 设置这个 Bot 的范围，或发送 `/scoped-models clear` 清除。",
    scope_card_message: "选择这个 Bot 的模型范围，选中的模型会替换现有范围。",
    scope_provider_message: "选择一个 provider，从中挑选模型。",
    scope_provider_count: |count, selected| {
        format!("{} 个模型{}", number(count), if selected != 0.0 { format!(" · 已选 {} 个", number(selected)) } else { String::new() })
    },
    scope_models_message: "从这个 provider 里选择要加入的模型。",
    scope_save: |count| format!("保存已选的 {} 个模型", number(count)),
    scope_in_scope: "范围内",
    scope_nothing: "没有选中任何模型，范围保持不变。要清除范围请发送 `/scoped-models clear`。",
    scope_not_saved: "没有保存：这次选择一直没有用“保存”确认，此 Bot 的范围保持不变。可以重新发送 `/scoped-models`，或直接写出模型：`/scoped-models provider/id, provider/id`。",
    scope_set: |list| format!("这个 Bot 的模型范围已设为 {list}。"),
    scope_cleared: |native| {
        format!("这个 Bot 的模型范围已清除。{}", if native { "你的 Pi 全局列表重新生效。".to_owned() } else { "所有可用模型照常提供。".to_owned() })
    },
    scope_already_clear: "这个 Bot 没有模型范围可以清除，没有任何改动。",
    scope_unknown: |list| format!("没有可用模型匹配 {list}。"),
    scope_ambiguous: |list| format!("{list} 对应多个模型，请写成 provider/id。"),
    model_all: "全部模型",
    model_scope_message: "这个 Bot 模型范围内的模型排在前面。",
    reload_done: "已重新加载扩展、技能、提示模板和上下文文件。",
    clone_done: "已克隆出新会话，这个对话接下来在副本里继续。",
    clone_cancelled: "克隆被取消，没有任何改动。",
    new_done: "已开始新会话，这个对话接下来在新会话里继续。",
    new_cancelled: "新会话被取消，没有任何改动。",
    fork_none: "还没有可以分叉的消息。",
    fork_title: "分叉",
    fork_message: "选择要从哪条消息分叉，新会话停在这条消息之前。",
    fork_placeholder: "输入消息内容的一部分",
    fork_list_header: "可以分叉的消息，从新到旧：",
    fork_list_hint: "发送 `/fork <序号>` 从对应消息分叉。",
    fork_done: |text| {
        format!(
            "已分叉出新会话，这个对话接下来在新会话里继续。{}",
            if !text.is_empty() { format!("分叉点的那条消息如下，可以直接再发一次：\n\n{text}") } else { String::new() }
        )
    },
    fork_cancelled: "分叉被取消，没有任何改动。",
    tree_none: "这个会话还没有任何条目。",
    tree_none_filtered: |filter| format!("没有条目符合 Pi 的树过滤设置“{filter}”。可发送 `/tree <条目 ID>` 前往指定条目。"),
    tree_title: "会话树",
    tree_message: "选择要回到的位置。",
    tree_placeholder: "输入消息或标签的一部分",
    tree_list_header: "会话里的位置，从新到旧：",
    tree_list_hint: "发送 `/tree <序号>` 回到该位置；`/tree <序号> summarize [说明]` 同时为离开的分支生成摘要；`/tree label <序号> [文字]` 设置或清除标签。",
    tree_leaf: "当前位置",
    tree_on_branch: "当前分支",
    tree_other_branch: "其他分支",
    tree_kind: |kind| {
        match kind {
            "assistant" => "回复",
            "toolResult" => "工具结果",
            "bashExecution" => "命令",
            "compaction" => "压缩",
            "branch_summary" => "分支摘要",
            "custom_message" => "扩展消息",
            other => other,
        }
        .to_owned()
    },
    tree_already: "已经在这个位置。",
    tree_summary_title: "为分支生成摘要？",
    tree_summary_message: "可以把即将离开的分支总结成一段摘要，留在会话里。",
    tree_summary_no: "不生成摘要",
    tree_summary_yes: "生成摘要",
    tree_summary_custom: "按我的说明生成摘要",
    tree_summary_instructions: "摘要说明",
    tree_done: |text| format!("已回到所选位置。{}", if !text.is_empty() { format!("该位置的消息如下，可以直接再发一次：\n\n{text}") } else { String::new() }),
    tree_cancelled: "导航被取消，没有任何改动。",
    tree_label_set: |label| format!("标签已设为：{label}"),
    tree_label_cleared: "标签已清除。",
    settings_title: "Pi 设置",
    settings_message: "这些是 Pi 的全局设置：改动会作用于这台电脑上所有 Pi 会话，包括终端。其他设置请在 Pi 的 settings.json 或 Pi 终端的 /settings 里修改。",
    settings_value_title: |label| label.to_owned(),
    settings_confirm_title: "修改 Pi 全局设置",
    settings_confirm_message: |label, value| format!("把{label}改为{value}？这会作用于这台电脑上所有 Pi 会话，包括终端。"),
    settings_confirm_yes: "确认修改",
    settings_confirm_no: "保持现状",
    settings_done: |label, value| format!("{label}已改为{value}。这是 Pi 的全局设置，终端里同样生效。"),
    settings_list: |lines| {
        format!(
            "可以在这里修改的 Pi 全局设置：\n{lines}\n发送 `/settings <名称> <值> confirm` 修改，改动作用于所有 Pi 会话，包括终端。其他设置请在 Pi 的 settings.json 或 Pi 终端的 /settings 里修改。"
        )
    },
    settings_needs_confirm: |label, value, form| format!("这会把{label}改为{value}，并作用于这台电脑上所有 Pi 会话，包括终端。确认的话请发送 `{form}`。"),
    settings_unknown: |allowed| format!("可用的写法：{allowed}。没有任何改动。"),
    settings_line: |name, label, value| format!("- {name}（{label}）：{value}"),
    setting_steering: "运行中插话的投递方式",
    setting_follow_up: "后续消息的投递方式",
    setting_auto_compaction: "自动压缩",
    setting_auto_retry: "自动重试",
    value_all: "一次全部（all）",
    value_one: "逐条（one-at-a-time）",
    value_on: "开启",
    value_off: "关闭",
    value_unknown: "Pi 未报告",
    host_resume: "TaroBird 用自己的会话列表恢复 Pi 会话，这里没有任何改动。",
    host_quit: "Pi 进程由 TaroBird 负责启动和关闭，这里不需要退出。",
    terminal_login: |provider| format!("登录需要在终端里完成：运行 `pi auth login {provider}`。TaroBird 与终端共用登录状态。"),
    terminal_logout: "登出需要在终端里完成：运行 `pi auth logout <provider>`。TaroBird 与终端共用登录状态，所以这里也会一并登出。",
    terminal_share: "分享会把会话上传到外部服务，TaroBird 不会在对话里做这件事，没有上传任何内容。需要本地副本可以用 /export 导出 HTML。",
    terminal_bug: "问题反馈请在 Pi 终端里用 /bug 提交。TaroBird 没有上传任何内容。",
    terminal_hotkeys: "快捷键属于 Pi 的终端界面，在这里不适用。",
    terminal_changelog: "更新日志可以在 Pi 终端里用 /changelog 查看，也可以看 Pi 的发布说明。",
    terminal_only: |name| format!("/{name} 只在 Pi 的终端界面里有效，这里没有执行任何操作。"),
    bash_needs_approval: "当前模式下执行命令需要你批准，而这个入口无法发起询问。没有执行任何命令。",
    bash_denied: "未获批准，没有执行任何命令。",
    bash_exit: |code| format!("退出码 {}。", number_text(code)),
    bash_cancelled: "命令已取消。",
    bash_no_exit: "命令结束时没有退出码。",
    bash_excluded: "输出不会进入模型的上下文。",
    bash_no_output: "（没有输出）",
    bash_tail: "这里省略了更早的输出。",
    bash_truncated: |file| format!("Pi 截断了输出，完整日志在 {file}。"),
};

static JA: Copy = Copy {
    cancelled: "キャンセルしました。変更はありません。",
    unchanged: "変更はありません。",
    done: "完了しました。",
    no_arguments: |name| format!("/{name} は引数を取らないため、何も変更しませんでした。"),
    busy: |name| format!("セッションが実行中です。{name} はアイドル時に実行できます。現在の返信が終わってからもう一度送信してください。"),
    bridge_unavailable: |name| format!("このセッションでは TaroBird ブリッジが接続されていないため、{name} を実行できません。"),
    uncertain: |name| {
        format!(
            "このセッションで先ほど行ったモデルまたは思考レベルの変更結果が確認できておらず、後から反映される可能性があるため、{name} は実行しませんでした。Bot を再起動してから再度変更してください。"
        )
    },
    rejected_model: "このモデルはこのセッションでは利用できません。プロバイダーにログインしていない可能性があります。",
    rejected_thinking: |allowed| {
        format!("現在のモデルはこの思考レベルに対応していません。{}", if !allowed.is_empty() { format!("対応レベル：{allowed}。") } else { String::new() })
    },
    rejected_not_found: "このセッションでは該当する項目が見つかりませんでした。",
    rejected_invalid: |allowed| {
        format!("この値は受け付けられませんでした。{}", if !allowed.is_empty() { format!("有効な値：{allowed}。") } else { String::new() })
    },
    failed: |name, detail| format!("{name} に失敗しました。{}", if !detail.is_empty() { format!(" {detail}") } else { String::new() }),
    invalid_choice: "選択肢が一覧にありません。変更はありません。",
    too_many_rounds: "候補が多すぎるため選択できません。より具体的な値を指定してコマンドを送信してください。",
    narrow_hint: |shown, total| format!("全 {} 件中、先頭 {} 件を表示しています。名前の一部を入力すると絞り込めます。", number(total), number_text(shown)),
    narrow_none: |text| format!("「{}」に一致する項目はありません。", one_line(text, 60)),
    more: |count| format!("…他 {} 件", number(count)),
    current: "現在",
    mark: |text| format!("（{text}）"),
    quote: |text| format!("「{text}」"),
    list: |items| items.join("、"),
    sentences: |parts| join_present(parts, " "),
    no_models: "利用可能なモデルがありません。端末で `pi auth login <provider>` を実行してプロバイダーにログインしてください（TaroBird でも同じログイン情報が使われます）。",
    model_provider_title: "プロバイダー",
    model_provider_message: "プロバイダーを選択してからモデルを選んでください。",
    model_provider_count: |count| format!("{} 個のモデル", number(count)),
    model_title: "モデル",
    model_message: "この会話で使用するモデルを選択してください。",
    model_placeholder: "モデル ID または名前の一部を入力",
    model_candidates: |reference| format!("「{}」に複数のモデルが一致しました。", one_line(reference, 60)),
    model_no_match: |reference| format!("「{}」に一致する利用可能なモデルはありません。変更はありません。", one_line(reference, 60)),
    model_list_header: |count| format!("{} 個のモデルが利用可能です：", number(count)),
    model_list_hint: "切り替えるには `/model <provider>/<id>` を送信してください。",
    model_set: |name, reference, level, before| {
        format!(
            "モデルを {name} ({reference}) に設定しました。思考レベル：{level}{}。この変更は現在の会話にのみ適用され、Bot の既定設定とは別に管理されます。",
            if before.is_some_and(|text| !text.is_empty()) && before != Some(level) {
                format!("（変更前：{}）", before.unwrap_or_default())
            } else {
                String::new()
            }
        )
    },
    thinking_title: "思考レベル",
    thinking_message: "この会話の思考レベルを選択してください。",
    thinking_unsupported: "現在のモデルは思考機能に対応していないため、オフのまま維持されます。",
    thinking_unknown: |value, allowed| format!("不明な思考レベル「{}」です。利用可能：{allowed}。", one_line(value, 40)),
    thinking_set: |level| format!("思考レベル：{level}。この変更は現在の会話にのみ適用されます。"),
    thinking_list: |level, allowed| format!("思考レベル：{level}。利用可能：{allowed}。変更するには `/thinking <level>` を送信してください。"),
    name_show: |name| format!("セッション名：{name}"),
    name_usage: "このセッションには名前がありません。設定するには `/name <name>` を送信してください。",
    name_set: |name| format!("セッション名を設定しました：{name}"),
    session_title: |id, name| {
        if name.is_some_and(|text| !text.is_empty()) { format!("セッション {} ({id})", name.unwrap_or_default()) } else { format!("セッション {id}") }
    },
    session_model: |reference, level| format!("モデル：{reference} · 思考 {level}"),
    session_no_model: "モデル：利用不可",
    session_messages: |total, user, assistant, tools| {
        format!("メッセージ：{} 件（ユーザー {}・返信 {}・ツール呼び出し {}）", number(total), number(user), number(assistant), number(tools))
    },
    session_tokens: |input, output, read, write, total| {
        format!(
            "トークン：入力 {} · 出力 {} · キャッシュ読込 {} · キャッシュ書込 {} · 合計 {}",
            number(input),
            number(output),
            number(read),
            number(write),
            number(total)
        )
    },
    session_cost: |cost| format!("コスト：{cost}（標準単価換算）"),
    session_cost_by_model: |key, cost, tokens| format!("  {key}: {cost} ({tokens} tokens)"),
    session_cost_other: "ツール・要約呼び出し",
    session_context: |percent, window| format!("コンテキスト：{} トークン中 {percent}", number(window)),
    session_context_pending: |window| format!("コンテキスト：圧縮後の使用量は未計測（上限 {} トークン）", number(window)),
    session_state: |state| format!("状態：{state}"),
    state_idle: "アイドル",
    state_running: "返信中",
    state_compacting: "圧縮中",
    copy_none: "コピーできる返信がまだありません。",
    compact_done: |before, after| {
        format!(
            "コンテキストを圧縮しました。{}{}",
            before.map_or_else(String::new, |before| format!(" 圧縮前：{} トークン。", number(before))),
            after.map_or_else(String::new, |after| format!(" 圧縮後：約 {} トークン。", number(after)))
        )
    },
    export_jsonl_done: |file, entries| {
        format!(
            "セッションを {file} にエクスポートしました（現在のブランチ {} エントリ、Pi セッション形式）。ファイルはこの会話で送信されます。",
            number(entries)
        )
    },
    export_no_output: "TaroBird からのエクスポートは会話内で送信されますが、ここには出力先がありません。書き込みは行いませんでした。",
    export_done: |file| format!("セッションを {file} にエクスポートしました。ファイルはこの会話で送信されます。"),
    export_done_workspace: |file| format!("セッションをワークスペース内の {file} にエクスポートしました。"),
    export_redirected: "指定された保存先は使用されませんでした。TaroBird からのエクスポートは会話専用の出力先に保存されます。",
    import_usage: "このコンピュータ上の Pi セッションファイル（.jsonl）のパスを指定して `/import <path>` を送信してください。",
    import_not_found: |file| format!("{file} が見つからないか読み込めません。インポートしませんでした。"),
    import_not_session: |file| format!("{file} は Pi セッションファイルではありません。インポートしませんでした。"),
    import_other_workspace: |file| {
        format!(
            "{file} は別の作業ディレクトリで記録されています。Pi はセッション内に記録されたディレクトリでツールを実行するため、この Bot のワークスペースとは一致せずインポートされませんでした。"
        )
    },
    import_already_present: |file| format!("{file} はすでにこの Bot のセッションに含まれています。/resume からセッション一覧を開いてください。"),
    import_needs_card: "インポートするとこの会話が別のセッションに切り替わるため確認カードが必要ですが、この画面では表示できません。インポートしませんでした。",
    import_title: "セッションをインポート",
    import_confirm: |file, name| {
        format!(
            "{file}{} のセッションでこの会話を続行しますか？現在のセッションも後から再開できる状態で残ります。ファイルはこのコンピュータ内でコピーされ、外部へはアップロードされません。",
            if !name.is_empty() { format!("（「{name}」）") } else { String::new() }
        )
    },
    import_yes: "インポートして切り替え",
    import_no: "現在のセッションを保持",
    import_done: |file| format!("{file} をインポートしました。この会話は読み込んだセッションで続行します（以前のセッションも再開可能です）。"),
    import_cancelled: "インポートをキャンセルしました。変更はありません。",
    trust_title: "プロジェクトファイル",
    trust_no_files: "このワークスペースにはプロジェクト固有の Pi ファイル（.pi フォルダや .agents/skills）がないため、確認は不要です。",
    trust_notice: "このワークスペースには、設定・拡張機能・スキル・プロンプト・MCP サーバーなどを含むプロジェクト固有の Pi ファイルがあります。拡張機能や MCP サーバーはこのコンピュータ上でコードを実行します。ここでの回答はこの Bot のこのワークスペースにのみ適用され、端末で使われる Pi 本来の信頼リストは変更されません。",
    trust_recorded_yes: "記録済みの回答：信頼する。",
    trust_recorded_no: "記録済みの回答：読み込まない。",
    trust_recorded_none: "まだ回答は記録されていません。",
    trust_loaded: "実行中の Pi プロセスはすでに読み込んでいます。",
    trust_not_loaded: "実行中の Pi プロセスはまだ読み込んでいません。",
    trust_yes: "信頼して読み込む",
    trust_no: "読み込まない",
    trust_hint: "信頼して読み込む場合は `/trust yes`、読み込まない場合は `/trust no` を送信してください。",
    trust_usage: "`/trust yes` または `/trust no` を使用してください。変更はありません。",
    trust_set_yes: |loaded| {
        format!(
            "このワークスペースとこの Bot でプロジェクトファイルを信頼するよう設定しました。{} Pi 本来の信頼リストは変更されていません。",
            if loaded == Some(true) {
                " Pi が読み込みました。".to_owned()
            } else if loaded == Some(false) {
                " Pi はまだ読み込んでいません。".to_owned()
            } else {
                String::new()
            }
        )
    },
    trust_set_no: "このワークスペースとこの Bot ではプロジェクトファイルを読み込みません。Pi 本来の信頼リストは変更されていません。",
    trust_already_yes: "このワークスペースのプロジェクトファイルはすでに信頼され読み込まれています。変更はありません。",
    trust_already_no: "このワークスペースのプロジェクトファイルはすでに読み込まない設定になっています。変更はありません。",
    scope_title: "モデルスコープ",
    scope_current: |list| format!("この Bot のスコープ：{list}。"),
    scope_none: "この Bot にはモデルスコープが設定されていません。",
    scope_native: |list| {
        format!(
            "グローバルな Pi リスト（enabledModels）は {list} です。この Bot 独自のスコープが未設定のあいだはこちらが適用されます。すべての Pi セッションに影響するため、変更は Pi 端末の /scoped-models で行います。"
        )
    },
    scope_native_none: "グローバルな Pi リスト（enabledModels）は未設定です。すべての Pi セッションに影響するため、変更は Pi 端末の /scoped-models で行います。",
    scope_effect: "スコープ内のモデルは /model の先頭に表示されます。新しいセッションは、Pi の既定モデルがスコープ内ならそれを、そうでなければスコープの先頭モデルを使います。既存セッションのモデルは変わりません。",
    scope_hint: "この Bot のスコープを設定するには `/scoped-models <provider>/<id>,<provider>/<id>`、解除するには `/scoped-models clear` を送信してください。",
    scope_card_message: "この Bot のスコープに含めるモデルを選択してください。現在のスコープを置き換えます。",
    scope_provider_message: "モデルを選ぶプロバイダーを選択してください。",
    scope_provider_count: |count, selected| {
        format!("{} 個のモデル{}", number(count), if selected != 0.0 { format!(" · {} 個選択中", number(selected)) } else { String::new() })
    },
    scope_models_message: "このプロバイダーから追加するモデルを選択してください。",
    scope_save: |count| format!("選択した {} 個のモデルを保存", number(count)),
    scope_in_scope: "スコープ内",
    scope_nothing: "何も選択されなかったためスコープは変更されませんでした。解除するには `/scoped-models clear` を使用してください。",
    scope_not_saved: "保存されませんでした：「保存」で確定されなかったため、この Bot のスコープは変更されていません。もう一度 `/scoped-models` を送信するか、`/scoped-models provider/id, provider/id` の形式で直接指定してください。",
    scope_set: |list| format!("この Bot のスコープを {list} に設定しました。"),
    scope_cleared: |native| {
        format!(
            "この Bot のスコープを解除しました。{}",
            if native {
                "グローバルな Pi リストが再び適用されます。".to_owned()
            } else {
                "以前と同様にすべての利用可能モデルが表示されます。".to_owned()
            }
        )
    },
    scope_already_clear: "この Bot には解除すべきモデルスコープがありません。変更はありません。",
    scope_unknown: |list| format!("{list} に一致する利用可能なモデルがありません。"),
    scope_ambiguous: |list| format!("{list} に複数のモデルが一致しました。provider/id の形式で指定してください。"),
    model_all: "すべてのモデル",
    model_scope_message: "この Bot のスコープ内のモデルが先頭に表示されます。",
    reload_done: "拡張機能、スキル、プロンプトテンプレート、コンテキストファイルを再読み込みしました。",
    clone_done: "新しいセッションへ複製しました。この会話は複製先で続行します。",
    clone_cancelled: "複製をキャンセルしました。変更はありません。",
    new_done: "新しいセッションを開始しました。この会話は新しいセッションで続行します。",
    new_cancelled: "新しいセッションの開始をキャンセルしました。変更はありません。",
    fork_none: "フォーク元になるメッセージがまだありません。",
    fork_title: "フォーク",
    fork_message: "フォーク元にするメッセージを選択してください。新しいセッションはその直前までの状態で作成されます。",
    fork_placeholder: "メッセージの一部を入力",
    fork_list_header: "フォーク可能なメッセージ（新しい順）：",
    fork_list_hint: "フォークするには `/fork <番号>` を送信してください。",
    fork_done: |text| {
        format!(
            "新しいセッションへフォークしました。この会話はフォーク先で続行します。{}",
            if !text.is_empty() { format!(" 分岐点のメッセージ（再送信できます）：\n\n{text}") } else { String::new() }
        )
    },
    fork_cancelled: "フォークをキャンセルしました。変更はありません。",
    tree_none: "このセッションにはまだエントリがありません。",
    tree_none_filtered: |filter| {
        format!("Pi のツリーフィルタ「{filter}」に一致するエントリがありません。特定のエントリへ移動するには `/tree <entry id>` を送信してください。")
    },
    tree_title: "セッションツリー",
    tree_message: "戻るポイントを選択してください。",
    tree_placeholder: "メッセージまたはラベルの一部を入力",
    tree_list_header: "このセッション内のポイント（新しい順）：",
    tree_list_hint: "移動するには `/tree <番号>`、元のブランチを要約して移動するには `/tree <番号> summarize [指示]`、ラベルを設定・削除するには `/tree label <番号> [テキスト]` を送信してください。",
    tree_leaf: "現在地",
    tree_on_branch: "現在のブランチ",
    tree_other_branch: "別のブランチ",
    tree_kind: |kind| {
        match kind {
            "assistant" => "返信",
            "toolResult" => "ツール結果",
            "bashExecution" => "シェル",
            "compaction" => "圧縮",
            "branch_summary" => "ブランチ要約",
            "custom_message" => "拡張メッセージ",
            other => other,
        }
        .to_owned()
    },
    tree_already: "すでにこのポイントにいます。",
    tree_summary_title: "ブランチを要約しますか？",
    tree_summary_message: "離れるブランチの要約をセッションに残すことができます。",
    tree_summary_no: "要約しない",
    tree_summary_yes: "要約する",
    tree_summary_custom: "カスタム指示で要約する",
    tree_summary_instructions: "要約の指示",
    tree_done: |text| {
        format!(
            "選択したポイントへ移動しました。{}",
            if !text.is_empty() { format!(" そのポイントのメッセージ（再送信できます）：\n\n{text}") } else { String::new() }
        )
    },
    tree_cancelled: "移動をキャンセルしました。変更はありません。",
    tree_label_set: |label| format!("ラベルを設定しました：{label}"),
    tree_label_cleared: "ラベルを削除しました。",
    settings_title: "Pi 設定",
    settings_message: "これらはグローバルな Pi 設定であり、変更すると端末を含むこのコンピュータ上のすべての Pi セッションに適用されます。その他の設定は Pi の settings.json または Pi 端末の /settings で編集してください。",
    settings_value_title: |label| label.to_owned(),
    settings_confirm_title: "グローバル Pi 設定を変更",
    settings_confirm_message: |label, value| format!("端末を含むこのコンピュータ上のすべての Pi セッションで {label} を {value} に設定しますか？"),
    settings_confirm_yes: "変更する",
    settings_confirm_no: "現在の値を維持",
    settings_done: |label, value| format!("{label} を {value} に設定しました。グローバルな Pi 設定のため、端末にも適用されます。"),
    settings_list: |lines| {
        format!(
            "ここから変更できるグローバル Pi 設定：\n{lines}\n変更するには `/settings <name> <value> confirm` を送信してください（端末を含むすべての Pi セッションに適用されます）。その他の設定は Pi の settings.json または Pi 端末の /settings で編集してください。"
        )
    },
    settings_needs_confirm: |label, value, form| {
        format!("端末を含むこのコンピュータ上のすべての Pi セッションで {label} を {value} に設定します。適用するには `{form}` を送信してください。")
    },
    settings_unknown: |allowed| format!("次のいずれかを指定してください：{allowed}。変更はありません。"),
    settings_line: |name, label, value| format!("- {name} ({label}): {value}"),
    setting_steering: "ステアリングモード",
    setting_follow_up: "フォローアップモード",
    setting_auto_compaction: "自動コンテキスト圧縮",
    setting_auto_retry: "自動リトライ",
    value_all: "まとめて送信 (all)",
    value_one: "1件ずつ送信 (one-at-a-time)",
    value_on: "オン",
    value_off: "オフ",
    value_unknown: "Pi から未報告",
    host_resume: "TaroBird は自身のセッション一覧から Pi セッションを再開します。ここでは何も変更しませんでした。",
    host_quit: "TaroBird は Pi プロセス自体を管理しているため、ここで終了するものはありません。",
    terminal_login: |provider| {
        format!("ログインは端末で行う必要があります：端末で `pi auth login {provider}` を実行してください。TaroBird でも同じログイン情報が使用されます。")
    },
    terminal_logout: "ログアウトは端末で行います：端末で `pi auth logout <provider>` を実行してください。TaroBird でも同じログイン情報を使うため、こちらにも反映されます。",
    terminal_share: "共有機能はセッションを外部サービスへアップロードするため、TaroBird の会話からは実行されません。何もアップロードしませんでした。ローカルの HTML コピーが必要な場合は /export を使用してください。",
    terminal_bug: "バグ報告は Pi 端末から /bug で送信します。TaroBird からは何もアップロードしませんでした。",
    terminal_hotkeys: "キーボードショートカットは Pi の端末 UI 専用であり、ここでは適用されません。",
    terminal_changelog: "更新履歴は Pi 端末の /changelog および Pi のリリースノートで確認できます。",
    terminal_only: |name| format!("/{name} は Pi の端末 UI でのみ動作します。ここでは何も実行しませんでした。"),
    bash_needs_approval: "このモードではシェルコマンドの実行にあなたの承認が必要ですが、この画面では確認できません。コマンドは実行されませんでした。",
    bash_denied: "承認されなかったため、コマンドは実行されませんでした。",
    bash_exit: |code| format!("終了コード {}。", number_text(code)),
    bash_cancelled: "コマンドがキャンセルされました。",
    bash_no_exit: "終了コードなしで終了しました。",
    bash_excluded: "出力はモデルのコンテキストには含まれません。",
    bash_no_output: "（出力なし）",
    bash_tail: "これより前の出力は省略されています。",
    bash_truncated: |file| format!("Pi が出力を切り詰めました。完全なログは {file} にあります。"),
};

/// Every entry by the name it has in the original, for the recorded table.
#[cfg(test)]
pub(super) fn entry(copy: &Copy, name: &str, args: &[tb_js::Value]) -> Option<String> {
    let text = |index: usize| args[index].as_str().unwrap_or_default();
    let number = |index: usize| args[index].as_f64().unwrap_or(f64::NAN);
    let list = |index: usize| args[index].as_array().into_iter().flatten().filter_map(|item| item.as_str().map(str::to_owned)).collect::<Vec<_>>();
    Some(match name {
        "cancelled" => copy.cancelled.to_owned(),
        "unchanged" => copy.unchanged.to_owned(),
        "done" => copy.done.to_owned(),
        "noArguments" => (copy.no_arguments)(text(0)),
        "busy" => (copy.busy)(text(0)),
        "bridgeUnavailable" => (copy.bridge_unavailable)(text(0)),
        "uncertain" => (copy.uncertain)(text(0)),
        "rejectedModel" => copy.rejected_model.to_owned(),
        "rejectedThinking" => (copy.rejected_thinking)(text(0)),
        "rejectedNotFound" => copy.rejected_not_found.to_owned(),
        "rejectedInvalid" => (copy.rejected_invalid)(text(0)),
        "failed" => (copy.failed)(text(0), text(1)),
        "invalidChoice" => copy.invalid_choice.to_owned(),
        "tooManyRounds" => copy.too_many_rounds.to_owned(),
        "narrowHint" => (copy.narrow_hint)(number(0), number(1)),
        "narrowNone" => (copy.narrow_none)(text(0)),
        "more" => (copy.more)(number(0)),
        "current" => copy.current.to_owned(),
        "mark" => (copy.mark)(text(0)),
        "quote" => (copy.quote)(text(0)),
        "list" => (copy.list)(&list(0)),
        "sentences" => (copy.sentences)(&list(0)),
        "noModels" => copy.no_models.to_owned(),
        "modelProviderTitle" => copy.model_provider_title.to_owned(),
        "modelProviderMessage" => copy.model_provider_message.to_owned(),
        "modelProviderCount" => (copy.model_provider_count)(number(0)),
        "modelTitle" => copy.model_title.to_owned(),
        "modelMessage" => copy.model_message.to_owned(),
        "modelPlaceholder" => copy.model_placeholder.to_owned(),
        "modelCandidates" => (copy.model_candidates)(text(0)),
        "modelNoMatch" => (copy.model_no_match)(text(0)),
        "modelListHeader" => (copy.model_list_header)(number(0)),
        "modelListHint" => copy.model_list_hint.to_owned(),
        "modelSet" => (copy.model_set)(text(0), text(1), text(2), args[3].as_str()),
        "thinkingTitle" => copy.thinking_title.to_owned(),
        "thinkingMessage" => copy.thinking_message.to_owned(),
        "thinkingUnsupported" => copy.thinking_unsupported.to_owned(),
        "thinkingUnknown" => (copy.thinking_unknown)(text(0), text(1)),
        "thinkingSet" => (copy.thinking_set)(text(0)),
        "thinkingList" => (copy.thinking_list)(text(0), text(1)),
        "nameShow" => (copy.name_show)(text(0)),
        "nameUsage" => copy.name_usage.to_owned(),
        "nameSet" => (copy.name_set)(text(0)),
        "sessionTitle" => (copy.session_title)(text(0), args[1].as_str()),
        "sessionModel" => (copy.session_model)(text(0), text(1)),
        "sessionNoModel" => copy.session_no_model.to_owned(),
        "sessionMessages" => (copy.session_messages)(number(0), number(1), number(2), number(3)),
        "sessionTokens" => (copy.session_tokens)(number(0), number(1), number(2), number(3), number(4)),
        "sessionCost" => (copy.session_cost)(text(0)),
        "sessionCostByModel" => (copy.session_cost_by_model)(text(0), text(1), text(2)),
        "sessionCostOther" => copy.session_cost_other.to_owned(),
        "sessionContext" => (copy.session_context)(text(0), number(1)),
        "sessionContextPending" => (copy.session_context_pending)(number(0)),
        "sessionState" => (copy.session_state)(text(0)),
        "stateIdle" => copy.state_idle.to_owned(),
        "stateRunning" => copy.state_running.to_owned(),
        "stateCompacting" => copy.state_compacting.to_owned(),
        "copyNone" => copy.copy_none.to_owned(),
        "compactDone" => (copy.compact_done)(args[0].as_f64(), args[1].as_f64()),
        "exportJsonlDone" => (copy.export_jsonl_done)(text(0), number(1)),
        "exportNoOutput" => copy.export_no_output.to_owned(),
        "exportDone" => (copy.export_done)(text(0)),
        "exportDoneWorkspace" => (copy.export_done_workspace)(text(0)),
        "exportRedirected" => copy.export_redirected.to_owned(),
        "importUsage" => copy.import_usage.to_owned(),
        "importNotFound" => (copy.import_not_found)(text(0)),
        "importNotSession" => (copy.import_not_session)(text(0)),
        "importOtherWorkspace" => (copy.import_other_workspace)(text(0)),
        "importAlreadyPresent" => (copy.import_already_present)(text(0)),
        "importNeedsCard" => copy.import_needs_card.to_owned(),
        "importTitle" => copy.import_title.to_owned(),
        "importConfirm" => (copy.import_confirm)(text(0), text(1)),
        "importYes" => copy.import_yes.to_owned(),
        "importNo" => copy.import_no.to_owned(),
        "importDone" => (copy.import_done)(text(0)),
        "importCancelled" => copy.import_cancelled.to_owned(),
        "trustTitle" => copy.trust_title.to_owned(),
        "trustNoFiles" => copy.trust_no_files.to_owned(),
        "trustNotice" => copy.trust_notice.to_owned(),
        "trustRecordedYes" => copy.trust_recorded_yes.to_owned(),
        "trustRecordedNo" => copy.trust_recorded_no.to_owned(),
        "trustRecordedNone" => copy.trust_recorded_none.to_owned(),
        "trustLoaded" => copy.trust_loaded.to_owned(),
        "trustNotLoaded" => copy.trust_not_loaded.to_owned(),
        "trustYes" => copy.trust_yes.to_owned(),
        "trustNo" => copy.trust_no.to_owned(),
        "trustHint" => copy.trust_hint.to_owned(),
        "trustUsage" => copy.trust_usage.to_owned(),
        "trustSetYes" => (copy.trust_set_yes)(args[0].as_bool()),
        "trustSetNo" => copy.trust_set_no.to_owned(),
        "trustAlreadyYes" => copy.trust_already_yes.to_owned(),
        "trustAlreadyNo" => copy.trust_already_no.to_owned(),
        "scopeTitle" => copy.scope_title.to_owned(),
        "scopeCurrent" => (copy.scope_current)(text(0)),
        "scopeNone" => copy.scope_none.to_owned(),
        "scopeNative" => (copy.scope_native)(text(0)),
        "scopeNativeNone" => copy.scope_native_none.to_owned(),
        "scopeEffect" => copy.scope_effect.to_owned(),
        "scopeHint" => copy.scope_hint.to_owned(),
        "scopeCardMessage" => copy.scope_card_message.to_owned(),
        "scopeProviderMessage" => copy.scope_provider_message.to_owned(),
        "scopeProviderCount" => (copy.scope_provider_count)(number(0), number(1)),
        "scopeModelsMessage" => copy.scope_models_message.to_owned(),
        "scopeSave" => (copy.scope_save)(number(0)),
        "scopeInScope" => copy.scope_in_scope.to_owned(),
        "scopeNothing" => copy.scope_nothing.to_owned(),
        "scopeNotSaved" => copy.scope_not_saved.to_owned(),
        "scopeSet" => (copy.scope_set)(text(0)),
        "scopeCleared" => (copy.scope_cleared)(args[0] == true),
        "scopeAlreadyClear" => copy.scope_already_clear.to_owned(),
        "scopeUnknown" => (copy.scope_unknown)(text(0)),
        "scopeAmbiguous" => (copy.scope_ambiguous)(text(0)),
        "modelAll" => copy.model_all.to_owned(),
        "modelScopeMessage" => copy.model_scope_message.to_owned(),
        "reloadDone" => copy.reload_done.to_owned(),
        "cloneDone" => copy.clone_done.to_owned(),
        "cloneCancelled" => copy.clone_cancelled.to_owned(),
        "newDone" => copy.new_done.to_owned(),
        "newCancelled" => copy.new_cancelled.to_owned(),
        "forkNone" => copy.fork_none.to_owned(),
        "forkTitle" => copy.fork_title.to_owned(),
        "forkMessage" => copy.fork_message.to_owned(),
        "forkPlaceholder" => copy.fork_placeholder.to_owned(),
        "forkListHeader" => copy.fork_list_header.to_owned(),
        "forkListHint" => copy.fork_list_hint.to_owned(),
        "forkDone" => (copy.fork_done)(text(0)),
        "forkCancelled" => copy.fork_cancelled.to_owned(),
        "treeNone" => copy.tree_none.to_owned(),
        "treeNoneFiltered" => (copy.tree_none_filtered)(text(0)),
        "treeTitle" => copy.tree_title.to_owned(),
        "treeMessage" => copy.tree_message.to_owned(),
        "treePlaceholder" => copy.tree_placeholder.to_owned(),
        "treeListHeader" => copy.tree_list_header.to_owned(),
        "treeListHint" => copy.tree_list_hint.to_owned(),
        "treeLeaf" => copy.tree_leaf.to_owned(),
        "treeOnBranch" => copy.tree_on_branch.to_owned(),
        "treeOtherBranch" => copy.tree_other_branch.to_owned(),
        "treeKind" => (copy.tree_kind)(text(0)),
        "treeAlready" => copy.tree_already.to_owned(),
        "treeSummaryTitle" => copy.tree_summary_title.to_owned(),
        "treeSummaryMessage" => copy.tree_summary_message.to_owned(),
        "treeSummaryNo" => copy.tree_summary_no.to_owned(),
        "treeSummaryYes" => copy.tree_summary_yes.to_owned(),
        "treeSummaryCustom" => copy.tree_summary_custom.to_owned(),
        "treeSummaryInstructions" => copy.tree_summary_instructions.to_owned(),
        "treeDone" => (copy.tree_done)(text(0)),
        "treeCancelled" => copy.tree_cancelled.to_owned(),
        "treeLabelSet" => (copy.tree_label_set)(text(0)),
        "treeLabelCleared" => copy.tree_label_cleared.to_owned(),
        "settingsTitle" => copy.settings_title.to_owned(),
        "settingsMessage" => copy.settings_message.to_owned(),
        "settingsValueTitle" => (copy.settings_value_title)(text(0)),
        "settingsConfirmTitle" => copy.settings_confirm_title.to_owned(),
        "settingsConfirmMessage" => (copy.settings_confirm_message)(text(0), text(1)),
        "settingsConfirmYes" => copy.settings_confirm_yes.to_owned(),
        "settingsConfirmNo" => copy.settings_confirm_no.to_owned(),
        "settingsDone" => (copy.settings_done)(text(0), text(1)),
        "settingsList" => (copy.settings_list)(text(0)),
        "settingsNeedsConfirm" => (copy.settings_needs_confirm)(text(0), text(1), text(2)),
        "settingsUnknown" => (copy.settings_unknown)(text(0)),
        "settingsLine" => (copy.settings_line)(text(0), text(1), text(2)),
        "settingSteering" => copy.setting_steering.to_owned(),
        "settingFollowUp" => copy.setting_follow_up.to_owned(),
        "settingAutoCompaction" => copy.setting_auto_compaction.to_owned(),
        "settingAutoRetry" => copy.setting_auto_retry.to_owned(),
        "valueAll" => copy.value_all.to_owned(),
        "valueOne" => copy.value_one.to_owned(),
        "valueOn" => copy.value_on.to_owned(),
        "valueOff" => copy.value_off.to_owned(),
        "valueUnknown" => copy.value_unknown.to_owned(),
        "hostResume" => copy.host_resume.to_owned(),
        "hostQuit" => copy.host_quit.to_owned(),
        "terminalLogin" => (copy.terminal_login)(text(0)),
        "terminalLogout" => copy.terminal_logout.to_owned(),
        "terminalShare" => copy.terminal_share.to_owned(),
        "terminalBug" => copy.terminal_bug.to_owned(),
        "terminalHotkeys" => copy.terminal_hotkeys.to_owned(),
        "terminalChangelog" => copy.terminal_changelog.to_owned(),
        "terminalOnly" => (copy.terminal_only)(text(0)),
        "bashNeedsApproval" => copy.bash_needs_approval.to_owned(),
        "bashDenied" => copy.bash_denied.to_owned(),
        "bashExit" => (copy.bash_exit)(number(0)),
        "bashCancelled" => copy.bash_cancelled.to_owned(),
        "bashNoExit" => copy.bash_no_exit.to_owned(),
        "bashExcluded" => copy.bash_excluded.to_owned(),
        "bashNoOutput" => copy.bash_no_output.to_owned(),
        "bashTail" => copy.bash_tail.to_owned(),
        "bashTruncated" => (copy.bash_truncated)(text(0)),
        _ => return None,
    })
}

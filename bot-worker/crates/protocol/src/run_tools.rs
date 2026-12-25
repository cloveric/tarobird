//! `src/client-protocol/run-tools.ts`
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Value, names, re};

names! {
    ToolAction {
        Read = "read", Edit = "edit", Search = "search", Execute = "execute", Plan = "plan",
        Delegate = "delegate", Other = "other",
    }
}

/// Native tool names differ across CLI engines. Keep display semantics shared
/// with the summary producer; never infer an action from arbitrary shell text.
pub fn run_tool_action(name: &str, input: Option<&Value>) -> ToolAction {
    // Native delegation tools only: an unrelated MCP tool named Task is not a child.
    if matches!(name, "Agent" | "Task" | "CodexAgent" | "subagent" | "wait_agent" | "send_message" | "interrupt_agent" | "list_agents") {
        return ToolAction::Delegate;
    }
    let last = re!("__|[.:/]").split(name).last().copied().unwrap_or("");
    match last.replace(['_', '-'], "").to_lowercase().as_str() {
        "strreplaceeditor" if input.and_then(|input| input.str_prop("command")) == Some("view") => ToolAction::Read,
        "strreplaceeditor" => ToolAction::Edit,
        "todowrite" | "settodolist" | "updateplan" => ToolAction::Plan,
        "read" | "readfile" | "viewfile" | "viewfileoutline" | "viewcodeitem" | "listdir" => ToolAction::Read,
        "write"
        | "writefile"
        | "writetofile"
        | "edit"
        | "editfile"
        | "strreplacefile"
        | "replacefilecontent"
        | "multireplacefilecontent"
        | "applypatch"
        | "filechange" => ToolAction::Edit,
        "grep" | "glob" | "findbyname" => ToolAction::Search,
        key if ["search", "webfetch", "webextract", "browse"].iter().any(|word| key.contains(word)) => ToolAction::Search,
        "bash" | "shell" | "execcommand" | "shellcommand" | "commandexecution" | "terminal" | "runcommand" | "commandstatus" | "sendcommandinput" => {
            ToolAction::Execute
        }
        _ => ToolAction::Other,
    }
}

/// The parts of a tool input worth showing, as `(label, text)` in display order.
pub fn run_tool_labels(input: &Value, name: Option<&str>) -> Vec<(&'static str, String)> {
    let first = |keys: &[&str]| keys.iter().filter_map(|key| input.str_prop(key)).find(|text| !trim(text).is_empty()).map(str::to_owned);
    let editor = name.and_then(|name| name.rsplit(['.', ':', '/']).next()) == Some("str_replace_editor");
    let command = input.str_prop("command").filter(|command| editor && matches!(*command, "view" | "create" | "str_replace" | "insert" | "undo_edit"));
    [
        ("action", if name == Some("CodexAgent") { first(&["action"]) } else { None }),
        ("command", command.map(str::to_owned)),
        ("file_path", first(&["file_path", "path", "file", "filename", "filePath", "TargetFile", "AbsolutePath", "DirectoryPath", "SearchPath"])),
        ("query", first(&["query", "q", "Query", "SearchTerm", "pattern", "Pattern"])),
        ("description", first(&["description", "Description"])),
    ]
    .into_iter()
    .filter_map(|(label, text)| Some((label, text?)))
    .collect()
}

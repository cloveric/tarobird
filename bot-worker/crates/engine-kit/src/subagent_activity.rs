//! Validated against the installed CLI's public ThreadItem protocol. Project
//! known fields only; never read another thread or turn a lifecycle receipt
//! into prose.
use tb_engine_api::EngineStreamEvent;
use tb_js::json::ValueExt;
use tb_js::{Value, z};

tb_js::schema! {
    fn activity_schema() = z::object([
        ("type", z::literal("subAgentActivity")), ("id", z::string().min(1).max(512)),
        ("kind", z::choice(["started", "interacted", "interrupted", "completed"])),
        ("agentThreadId", z::string().min(1).max(512)), ("agentPath", z::string().min(1).max(512)),
        ("model", z::string().max(512).nullish()), ("reasoningEffort", z::string().max(512).nullish()),
    ]);
}

pub fn codex_subagent_activity(item: &Value) -> Option<EngineStreamEvent> {
    let value = activity_schema().ok(item)?;
    let text = |key: &str| value.str_prop(key).unwrap_or_default().to_owned();
    let present = |key: &str| value.str_prop(key).filter(|text| !text.is_empty()).map(str::to_owned);
    Some(EngineStreamEvent::SubagentActivity {
        id: text("id"),
        kind: text("kind"),
        terminal: None,
        agent_id: text("agentThreadId"),
        label: text("agentPath"),
        model: present("model"),
        effort: present("reasoningEffort"),
        session_id: None,
    })
}

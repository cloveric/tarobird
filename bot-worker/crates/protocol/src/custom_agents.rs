//! `src/client-protocol/custom-agents.ts`
use tb_js::{json, re, schema, z};

use crate::as_text;

schema! {
    pub fn custom_agent_id_schema() = z::string().trim().min(1).max(48).regex(r"^[a-z0-9][a-z0-9_-]{0,47}$", "");
    pub fn custom_agent_path_schema() = z::string()
        .trim()
        .min(1)
        .max(4096)
        .refine_with(&[], "custom_agent_path_invalid", |value| !re!(r"[\x00-\x1f\x7f]").test(as_text(value)));
    pub fn custom_agent_arg_schema() = z::string().max(1024).refine_with(&[], "custom_agent_arg_invalid", |value| !re!(r"[\x00\r\n]").test(as_text(value)));
    pub fn custom_agent_model_option_schema() = z::object([("id", z::string().min(1).max(256)), ("label", z::string().max(256).optional())]).strict();
    pub fn custom_agent_capabilities_schema() = z::object([
        ("protocolVersion", z::number().int().min(1)),
        ("agentName", z::string().max(128).optional()),
        ("agentTitle", z::string().max(128).optional()),
        ("agentVersion", z::string().max(64).optional()),
        ("loadSession", z::boolean()),
        ("listSessions", z::boolean()),
        ("toolApprovals", z::boolean()),
        ("modelSelection", z::boolean()),
        ("models", z::array(custom_agent_model_option_schema()).max(128)),
        ("imagePrompt", z::boolean()),
        ("audioPrompt", z::boolean()),
        ("embeddedContext", z::boolean()),
    ])
    .strict();
    pub fn custom_agent_probe_input_schema() = z::object([
        ("executable", custom_agent_path_schema()),
        ("args", z::array(custom_agent_arg_schema()).max(32).default(json!([]))),
        ("cwd", z::string().trim().max(4096).optional()),
    ])
    .strict();
    pub fn custom_agent_probe_failure_code_schema() = z::choice([
        "executable_not_found",
        "executable_not_executable",
        "cwd_not_found",
        "spawn_failed",
        "handshake_timeout",
        "protocol_incompatible",
        "process_exited",
    ]);
    pub fn custom_agent_probe_result_schema() = z::tagged(
        "ok",
        [
            z::object([
                ("ok", z::literal(true)),
                ("resolvedExecutable", z::string()),
                ("capabilities", custom_agent_capabilities_schema()),
                ("elapsedMs", z::number().int().nonnegative()),
            ])
            .strict(),
            z::object([
                ("ok", z::literal(false)),
                ("code", custom_agent_probe_failure_code_schema()),
                ("message", z::string().max(1000)),
                ("stderrTail", z::string().max(1000).optional()),
            ])
            .strict(),
        ],
    );
}

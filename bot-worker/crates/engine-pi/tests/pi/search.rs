//! `pi-search-mcp.test.ts`
use tb_engine_kit::Env;
use tb_engine_pi::pi_search_mcp::{collect_pi_search_mcp_entries, pi_managed_search_server};
use tb_js::{Value, json};
use tb_media::native_search_mcp::{MANAGED_SEARCH_MCP_NAME, NativeSearchMcpPlan, SearchMcpEntry};

use crate::common::*;

struct Layout {
    root: TempDir,
    env: Env,
    workspace: String,
}

fn layout(global: Option<&str>, project: Option<&str>) -> Layout {
    let root = TempDir::new("pi-search-mcp");
    let (agent, workspace) = (root.dir("agent"), root.dir("ws"));
    if let Some(global) = global {
        write(&format!("{agent}/mcp.json"), global);
    }
    if let Some(project) = project {
        write(&format!("{workspace}/.pi/mcp.json"), project);
    }
    let mut env = Env::new();
    env.set("PI_CODING_AGENT_DIR", &agent);
    Layout { root, env, workspace }
}

impl Layout {
    async fn entries(&self) -> tb_js::Res<Vec<SearchMcpEntry>> {
        collect_pi_search_mcp_entries(&self.env, &self.workspace, &self.root.0).await
    }

    async fn server(&self, name: &str) -> Option<Value> {
        let mut process_env = Env::new();
        process_env.set("BRAVE_API_KEY", "!starts$with-bang");
        let plan = NativeSearchMcpPlan {
            name: name.into(),
            command: "/synthetic/node".into(),
            args: vec!["/synthetic/search-mcp.js".into()],
            env_keys: ["BRAVE_API_KEY", "TAVILY_API_KEY", "ABSENT_KEY"].map(str::to_owned).to_vec(),
            process_env,
        };
        let server = pi_managed_search_server(Some(plan), &self.env, &self.workspace, &self.root.0).await?;
        Some(json!({ "name": server.name, "toolPrefix": server.tool_prefix, "config": server.config }))
    }
}

fn entry(name: &str, server: Value, disabled: bool) -> SearchMcpEntry {
    SearchMcpEntry { name: name.into(), server: server.as_object().unwrap().clone(), disabled }
}

#[test]
fn reads_the_owners_global_and_project_registrations_with_their_disabled_state() {
    run(async {
        let global = r#"{"mcpServers":{"jira":{"url":"https://mcp.example.test/jira"},"parked":{"command":"npx","args":["x"],"enabled":false}}}"#;
        let l = layout(Some(global), Some(r#"{"mcpServers":{"local":{"command":"node","args":["server.js"]}}}"#));
        let expected = [
            entry("jira", json!({ "url": "https://mcp.example.test/jira" }), false),
            entry("parked", json!({ "command": "npx", "args": ["x"], "enabled": false }), true),
            entry("local", json!({ "command": "node", "args": ["server.js"] }), false),
        ];
        assert_eq!(l.entries().await.unwrap(), expected);
    });
}

#[test]
fn reads_a_relative_agent_directory_from_the_workspace_where_pi_runs() {
    run(async {
        let mut l = layout(None, None);
        write(&format!("{}/.native-agent/mcp.json", l.workspace), r#"{"mcpServers":{"relative":{"command":"node"}}}"#);
        l.env.set("PI_CODING_AGENT_DIR", ".native-agent");
        assert_eq!(l.entries().await.unwrap(), [entry("relative", json!({ "command": "node" }), false)]);
    });
}

#[test]
fn treats_missing_files_and_files_without_servers_as_empty_and_fails_on_one_it_cannot_read() {
    run(async {
        assert_eq!(layout(None, None).entries().await.unwrap(), []);
        assert_eq!(layout(Some("{}"), Some(r#"{"mcpServers":[]}"#)).entries().await.unwrap(), []);
        assert!(layout(Some("{ not json"), None).entries().await.is_err());
    });
}

#[test]
fn describes_a_per_process_stdio_server_whose_credentials_are_literal_values_for_the_server_only() {
    run(async {
        let mut l = layout(Some(r#"{"mcpServers":{"jira":{"url":"https://mcp.example.test/jira"}}}"#), None);
        assert!(pi_managed_search_server(None, &l.env, &l.workspace, &l.root.0).await.is_none());
        l.env.set("TAVILY_API_KEY", "from-$env");
        let mut server = l.server(MANAGED_SEARCH_MCP_NAME).await.unwrap();
        assert!(server["config"].as_object_mut().unwrap().remove("description").unwrap().is_string());
        let config = json!({
            "command": "/synthetic/node", "args": ["/synthetic/search-mcp.js"], "exposure": "direct",
            // Pi reads `$NAME` and a leading `!` in env values as templates; both are escaped. A key with no value is left out.
            "env": { "BRAVE_API_KEY": "$!starts$$with-bang", "TAVILY_API_KEY": "from-$$env" },
        });
        let prefix = format!("mcp__{MANAGED_SEARCH_MCP_NAME}__");
        assert_eq!(server, json!({ "name": MANAGED_SEARCH_MCP_NAME, "toolPrefix": prefix, "config": config }));
        assert_eq!(l.server("tarobot-search").await.unwrap()["toolPrefix"], "mcp__tarobot_search__");
    });
}

#[test]
fn steps_aside_for_a_search_server_of_the_owners_and_for_a_configuration_it_cannot_read() {
    run(async {
        let managed = format!(r#"{{"mcpServers":{{"{MANAGED_SEARCH_MCP_NAME}":{{"command":"node","args":["mine.js"]}}}}}}"#);
        let global = [
            r#"{"mcpServers":{"brave-search":{"command":"npx","args":["-y","server-brave-search"]}}}"#,
            r#"{"mcpServers":{"tavily":{"command":"npx","args":["tavily-mcp"],"enabled":false}}}"#,
            &managed,
            "{ not json",
        ];
        for text in global {
            assert_eq!(layout(Some(text), None).server(MANAGED_SEARCH_MCP_NAME).await, None, "{text}");
        }
        let project = r#"{"mcpServers":{"web-search":{"command":"npx","args":["something"]}}}"#;
        assert_eq!(layout(None, Some(project)).server(MANAGED_SEARCH_MCP_NAME).await, None);
    });
}

//! How to start the program's own search server. The server itself
//! (`deepseek-harness-plugin/src/search-mcp-server.ts`) stays a Node program.
use std::path::Path;

use tb_js::{JsError, Res, path};

use tb_engine_kit::env::var;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMcpServerInvocation {
    pub command: String,
    pub args: Vec<String>,
}

/// The original looks next to its own file. The Host tells this worker where
/// the program (`dist/src/index.js`) and its Node are.
pub fn resolve_search_mcp_server_invocation() -> Res<SearchMcpServerInvocation> {
    let entrypoint = var("TAROBOT_CLI_ENTRYPOINT").unwrap_or_default();
    let node = var("TAROBOT_NODE_EXECUTABLE").filter(|node| !node.is_empty()).unwrap_or_else(|| "node".to_owned());
    invocation(&entrypoint, node)
}

fn invocation(entrypoint: &str, node: String) -> Res<SearchMcpServerInvocation> {
    let directory = path::join(&[&path::dirname(entrypoint), "../deepseek-harness-plugin/src"]);
    let file = |name: &str| path::join(&[&directory, name]);
    let exists = |path: &str| Path::new(path).exists();
    let (built, bundled, source) = (file("search-mcp-server.js"), file("../dist/search-mcp.js"), file("search-mcp-server.ts"));
    for script in [&built, &bundled] {
        if !entrypoint.is_empty() && exists(script) {
            return Ok(SearchMcpServerInvocation { command: node, args: vec![script.clone()] });
        }
    }
    let tsx = path::resolve(&["node_modules/.bin/tsx"]);
    if !entrypoint.is_empty() && exists(&source) && exists(&tsx) {
        return Ok(SearchMcpServerInvocation { command: tsx, args: vec![source] });
    }
    Err(JsError::new(format!("Search MCP server entrypoint not found: {built} or {bundled}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Temp;

    #[test]
    fn finds_the_built_server_then_the_bundle() {
        let root = Temp::new();
        let entry = root.write("dist/src/index.js", "");
        assert!(invocation(&entry, "node".into()).unwrap_err().message().starts_with("Search MCP server entrypoint not found: "));
        let bundled = root.write("dist/deepseek-harness-plugin/dist/search-mcp.js", "");
        assert_eq!(invocation(&entry, "/opt/node".into()).unwrap(), SearchMcpServerInvocation { command: "/opt/node".into(), args: vec![bundled] });
        let built = root.write("dist/deepseek-harness-plugin/src/search-mcp-server.js", "");
        assert_eq!(invocation(&entry, "node".into()).unwrap().args, [built]);
        invocation("", "node".into()).unwrap_err();
    }
}

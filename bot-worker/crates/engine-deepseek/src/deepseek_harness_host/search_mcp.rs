//! The search tools of the Harness: our own MCP client entry, unless an
//! installed plugin already brings one.
use tb_config::deepseek_config_source::DeepSeekConfigSource;
use tb_js::json::{self, ValueExt};
use tb_js::string::{len16, trim};
use tb_js::{Value, path, re};

use super::diagnostic::diagnostic_text;
use crate::disk::{Done, Fault, lstat, read};

#[derive(Clone, Debug)]
pub struct DeepSeekHarnessSearchMcp {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepSeekHarnessSearchMcpOwner {
    Bridge,
    Plugin,
}

impl DeepSeekHarnessSearchMcpOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bridge => "bridge",
            Self::Plugin => "plugin",
        }
    }
}

use DeepSeekHarnessSearchMcpOwner::{Bridge, Plugin};

const SEARCH_PLUGIN_NAMES: [&str; 2] = ["deepseek-harness-web-search-plugin", "tarocub-deepseek-harness-plugin"];
const SEARCH_MCP_PROTOCOL: f64 = 1.0;

pub(super) fn render_search_mcp_patch(search_mcp: &DeepSeekHarnessSearchMcp) -> String {
    let command = json::stringify(&Value::from(search_mcp.command.as_str()));
    let args = json::stringify(&Value::from(search_mcp.args.clone()));
    let cwd = json::stringify(&Value::from(path::resolve(&[&search_mcp.cwd])));
    format!(
        "# TaroCub exposes its source-traceable search server as native Harness tools.
- insert:
    - id: mcp-cctb-search-bridge
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: cctb_search
        transport: stdio
        command: {command}
        args: {args}
        cwd: {cwd}
        env:
          TAROBOT_SEARCH_CREDENTIAL_FALLBACK: !!js process.env.TAROBOT_SEARCH_CREDENTIAL_FALLBACK || ''
          BRAVE_API_KEY: !!js process.env.BRAVE_API_KEY || ''
          BRAVE_SEARCH_API_KEY: !!js process.env.BRAVE_SEARCH_API_KEY || ''
          TAVILY_API_KEY: !!js process.env.TAVILY_API_KEY || ''
          CODEX_HOME: !!js process.env.CODEX_HOME || ''
          HOME: !!js process.env.HOME || ''
          USERPROFILE: !!js process.env.USERPROFILE || ''
        failOnStartupError: false
"
    )
}

pub(super) fn detect_search_mcp_owner(shared_home: &str, source: DeepSeekConfigSource, messages: &mut Vec<String>) -> DeepSeekHarnessSearchMcpOwner {
    for package_name in SEARCH_PLUGIN_NAMES {
        let package_root = path::join(&[shared_home, "profiles", source.as_str(), "node_modules", package_name]);
        match detect_installed_search_mcp_plugin(&package_root) {
            Ok(Some(owner)) => return owner,
            Ok(None) => {}
            Err(problem) => {
                messages.push(format!("DeepSeek Harness Search MCP plugin {problem}"));
                return Bridge;
            }
        }
    }
    Bridge
}

/// `None` when the plugin is absent; an error is the reason for a fallback.
fn detect_installed_search_mcp_plugin(package_root: &str) -> Result<Option<DeepSeekHarnessSearchMcpOwner>, String> {
    let manifest = match read(&path::join(&[package_root, "package.json"])) {
        Err(error) if error.is(&["ENOENT"]) => return Ok(None),
        contents => contents.and_then(|contents| json::parse(&String::from_utf8_lossy(&contents)).map_err(Fault::from)),
    };
    let manifest = manifest.map_err(|error| format!("manifest is unreadable; using bridge fallback: {}", diagnostic_text(&error.message)))?;
    let Some(claims) = manifest.prop("tarocub").filter(|claims| claims.bool_prop("searchMcp") == Some(true)) else {
        return Ok(Some(Bridge));
    };

    let protocol = claims.prop("searchMcpProtocol");
    if protocol.and_then(Value::as_f64) != Some(SEARCH_MCP_PROTOCOL) {
        return Err(format!("protocol {} is unsupported; using bridge fallback.", json::to_text(protocol)));
    }
    let Some(entrypoint) = claims.str_prop("searchMcpEntrypoint").filter(|entrypoint| !trim(entrypoint).is_empty()) else {
        return Err("entrypoint is missing; using bridge fallback.".into());
    };
    let Some(resolved_entrypoint) = inside(package_root, entrypoint) else {
        return Err("entrypoint escapes its package; using bridge fallback.".into());
    };
    regular_file(&resolved_entrypoint, "entrypoint")
        .map_err(|error| format!("entrypoint is missing; using bridge fallback: {}", diagnostic_text(&error.message)))?;

    let bundle = manifest.prop("dsh").and_then(|dsh| dsh.prop("bundle"));
    let Some(reference) = bundle.and_then(|bundle| bundle.str_prop("patch")).filter(|patch| !trim(patch).is_empty()) else {
        return Err("patch is missing from dsh.bundle; using bridge fallback.".into());
    };
    let Some(resolved_patch) = inside(package_root, reference) else {
        return Err("patch escapes its package; using bridge fallback.".into());
    };
    let patch = regular_file(&resolved_patch, "patch")
        .and_then(|()| read(&resolved_patch))
        .map_err(|error| format!("patch is missing; using bridge fallback: {}", diagnostic_text(&error.message)))?;
    if !search_mcp_patch_registers_entrypoint(&String::from_utf8_lossy(&patch), entrypoint) {
        return Err("patch does not register the declared MCP client; using bridge fallback.".into());
    }
    Ok(Some(Plugin))
}

fn inside(package_root: &str, reference: &str) -> Option<String> {
    let resolved = path::resolve(&[package_root, reference]);
    resolved.starts_with(&format!("{package_root}{}", path::SEP)).then_some(resolved)
}

fn regular_file(path: &str, what: &str) -> Done {
    if lstat(path)?.is_file { Ok(()) } else { Err(Fault::new(format!("{what} is not a file"))) }
}

fn search_mcp_patch_registers_entrypoint(patch: &str, entrypoint: &str) -> bool {
    let normalized_patch = patch.replace('\\', "/");
    let normalized_entrypoint = entrypoint.replace('\\', "/");
    let normalized_entrypoint = normalized_entrypoint.strip_prefix("./").unwrap_or(&normalized_entrypoint);
    let lines: Vec<&str> = normalized_patch.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    let Some(start) = lines.iter().position(|line| re!(r#"^\s*-\s+id:\s*["']?mcp-cctb-search["']?\s*$"#).test(line)) else { return false };
    let indent = |line: &str| len16(line) - len16(tb_js::string::trim_start(line));
    let component_indent = indent(lines[start]);
    let end = (start + 1..lines.len()).find(|index| re!(r"^\s*-\s+\S").test(lines[*index]) && indent(lines[*index]) <= component_indent).unwrap_or(lines.len());
    let component = lines[start..end].join("\n");
    re!(r#"^\s+name:\s*["']?@deepseek-ai/dsh-mcp-client["']?\s*$"#, "m").test(&component)
        && re!(r"^\s+config:\s*$", "m").test(&component)
        && re!(r#"^\s+serverName:\s*["']?cctb_search["']?\s*$"#, "m").test(&component)
        && component.contains(normalized_entrypoint)
}

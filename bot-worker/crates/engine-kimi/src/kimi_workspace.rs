//! Bot instructions in the project files Kimi reads at session start.
use tb_js::fs::{self, Flag};
use tb_js::string::{trim, trim_end};
use tb_js::{Res, bail, path, re};

const LEGACY_MANAGED_START: &str = "<!-- TaroCub Kimi instructions: start -->";
const LEGACY_MANAGED_END: &str = "<!-- TaroCub Kimi instructions: end -->";
const SYSTEM_MANAGED_START: &str = "<!-- TaroCub Kimi system instructions: start -->";
const SYSTEM_MANAGED_END: &str = "<!-- TaroCub Kimi system instructions: end -->";
const GENERATED_AGENT_BASE: &str =
    "---\nname: agent\ndescription: TaroCub bridge main-agent wrapper\noverride: true\n---\n\n${base_prompt}\n\n${plugin_sections}";

async fn read_optional_file(file: &str) -> Res<String> {
    Ok(fs::optional(fs::read_text(file).await)?.unwrap_or_default())
}

/// The content without the blocks TaroCub wrote, and whether there were any.
fn without_managed_blocks(content: &str, start_marker: &str, end_marker: &str) -> Res<(String, bool)> {
    let mut next = content.to_owned();
    let mut found = false;
    while let Some(start) = next.find(start_marker) {
        let after = start + start_marker.len();
        let Some(end) = next[after..].find(end_marker) else {
            bail!("Kimi workspace file contains an incomplete TaroCub managed block: {start_marker}");
        };
        next.replace_range(start..after + end + end_marker.len(), "");
        found = true;
    }
    Ok((trim_end(&next).to_owned(), found))
}

fn unquote_yaml_scalar(value: &str) -> String {
    let uncommented = re!(r"\s+#.*$").replace(trim(value), "");
    let trimmed = trim(&uncommented);
    let quoted = |mark: char| trimmed.starts_with(mark) && trimmed.ends_with(mark);
    if trimmed.len() >= 2 && (quoted('"') || quoted('\'')) {
        return trimmed[1..trimmed.len() - 1].to_owned();
    }
    trimmed.to_owned()
}

fn validate_project_main_agent(content: &str) -> Res {
    let header = re!(r"^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)").exec(content);
    let Some(frontmatter) = header.as_ref().and_then(|header| header.get(1)).filter(|text| !text.is_empty()) else {
        bail!("Existing .kimi-code/agents/agent.md has no valid frontmatter; TaroCub cannot guarantee its system instructions are active");
    };
    let name = re!(r"^name\s*:\s*(.+)$", "mi").exec(frontmatter).and_then(|found| found.get(1).map(unquote_yaml_scalar));
    if name.is_none_or(|name| name.to_lowercase() != "agent") {
        bail!("Existing .kimi-code/agents/agent.md does not define the default 'agent' profile; TaroCub cannot safely install system instructions");
    }
    if !re!(r"^override\s*:\s*true(?:\s+#.*)?$", "mi").test(frontmatter) {
        bail!("Existing .kimi-code/agents/agent.md must set override: true before TaroCub can safely install system instructions");
    }
    if !content.contains("${base_prompt}") {
        bail!("Existing .kimi-code/agents/agent.md must include ${{base_prompt}} so Kimi's built-in runtime and Skill instructions remain active");
    }
    if !content.contains("${plugin_sections}") {
        bail!("Existing .kimi-code/agents/agent.md must include ${{plugin_sections}} so Kimi plugin instructions remain active");
    }
    Ok(())
}

async fn replace_file_atomically(file: &str, content: Option<&str>) -> Res {
    let Some(content) = content else {
        fs::optional(fs::unlink(file).await)?;
        return Ok(());
    };
    fs::mkdir_all(path::dirname(file), None).await?;
    let temp = format!("{file}.tmp-{}-{}", std::process::id(), tb_js::hash::uuid());
    let written = async {
        fs::write(&temp, content, Some(0o600), Flag::Replace).await?;
        fs::rename(&temp, file).await
    }
    .await;
    if written.is_err() {
        let _ = fs::unlink(&temp).await;
    }
    written
}

/// Install per-instance/channel guidance through Kimi's project main-agent
/// override. `${base_prompt}` retains Kimi's built-in runtime, workspace, and
/// Skill context, while `${plugin_sections}` retains enabled plugin guidance.
pub async fn sync_kimi_workspace_instructions(workspace: &str, instructions: Option<&str>) -> Res<String> {
    let config_dir = path::join(&[workspace, ".kimi-code"]);
    let agents_path = path::join(&[&config_dir, "AGENTS.md"]);
    let main_agent_path = path::join(&[&config_dir, "agents", "agent.md"]);

    // Migrate the earlier reference-data implementation without touching any
    // project-owned AGENTS content around its managed block.
    let existing_agents = read_optional_file(&agents_path).await?;
    let (cleaned_agents, found) = without_managed_blocks(&existing_agents, LEGACY_MANAGED_START, LEGACY_MANAGED_END)?;
    let normalized_agents = if cleaned_agents.is_empty() { String::new() } else { cleaned_agents + "\n" };
    if found && normalized_agents != existing_agents {
        replace_file_atomically(&agents_path, Some(normalized_agents.as_str()).filter(|text| !text.is_empty())).await?;
    }

    let existing_main_agent = read_optional_file(&main_agent_path).await?;
    let (mut base, _) = without_managed_blocks(&existing_main_agent, SYSTEM_MANAGED_START, SYSTEM_MANAGED_END)?;
    let trimmed = trim(instructions.unwrap_or_default());
    if trimmed.contains(SYSTEM_MANAGED_START) || trimmed.contains(SYSTEM_MANAGED_END) {
        bail!("Kimi instructions contain a reserved TaroCub managed-block marker");
    }
    let normalized_main_agent = if !trimmed.is_empty() {
        if base.is_empty() {
            base = GENERATED_AGENT_BASE.to_owned();
        } else {
            validate_project_main_agent(&base)?;
        }
        Some(format!("{base}\n\n{SYSTEM_MANAGED_START}\n{trimmed}\n{SYSTEM_MANAGED_END}\n"))
    } else if base == GENERATED_AGENT_BASE || base.is_empty() {
        None
    } else {
        Some(base + "\n")
    };

    if normalized_main_agent.as_deref().unwrap_or_default() != existing_main_agent {
        replace_file_atomically(&main_agent_path, normalized_main_agent.as_deref()).await?;
    }

    // Both files contribute to Kimi's startup context. Returning both makes the
    // adapter restart a resident worker when either project-owned surface changes.
    let agents = if normalized_agents.is_empty() { &existing_agents } else { &normalized_agents };
    Ok(format!("[.kimi-code/agents/agent.md]\n{}\n[.kimi-code/AGENTS.md]\n{agents}", normalized_main_agent.as_deref().unwrap_or_default()))
}

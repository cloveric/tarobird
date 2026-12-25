//! `src/codex/claude-instructions-file.ts`
use tb_js::fs::{self, Flag};
use tb_js::string::trim;
use tb_js::{Res, path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeFileName {
    Instructions,
    AppMcp,
}

impl ClaudeFileName {
    fn as_str(self) -> &'static str {
        match self {
            Self::Instructions => "instructions.md",
            Self::AppMcp => "app-mcp.json",
        }
    }
}

/// A private temporary file handed to the CLI by path.
#[derive(Clone, Debug)]
pub struct ClaudeInstructionsFile {
    pub path: String,
    dir: String,
}

impl ClaudeInstructionsFile {
    pub async fn cleanup(&self) -> Res {
        fs::rm_all(&self.dir).await
    }
}

pub async fn create_claude_instructions_file(instructions: Option<&str>, name: ClaudeFileName) -> Res<Option<ClaudeInstructionsFile>> {
    let trimmed = trim(instructions.unwrap_or_default());
    if trimmed.is_empty() {
        return Ok(None);
    }
    let dir = fs::mkdtemp(path::join(&[&path::tmp(), "cctb-claude-instructions-"])).await?;
    let file = path::join(&[&dir, name.as_str()]);
    if let Err(error) = fs::write(&file, trimmed, Some(0o600), Flag::Replace).await {
        fs::rm_all(&dir).await?;
        return Err(error);
    }
    Ok(Some(ClaudeInstructionsFile { path: file, dir }))
}

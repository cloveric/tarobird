//! `buildCommandInvocation`: how an engine is started when the configured
//! command is quoted or a script. In the original every adapter has a copy.
use tb_js::re;
use tb_js::string::trim;

use crate::env::{self, Platform};

pub fn normalize_executable_command(command: &str) -> &str {
    let trimmed = trim(command);
    trimmed.strip_prefix('"').and_then(|inner| inner.strip_suffix('"')).unwrap_or(trimmed)
}

/// The program and its arguments. On Windows the spawn itself knows scripts.
pub fn build_command_invocation<A: AsRef<str>>(command: &str, args: &[A], platform: Platform) -> (String, Vec<String>) {
    let command = normalize_executable_command(command);
    let with = |first: &[&str]| first.iter().copied().chain(args.iter().map(AsRef::as_ref)).map(str::to_owned).collect();
    if platform.is_windows() {
        return (command.to_owned(), with(&[]));
    }
    if re!(r"\.(cmd|bat)$", "i").test(command) {
        return (env::var("ComSpec").unwrap_or_else(|| "cmd.exe".to_owned()), with(&["/d", "/s", "/c", command]));
    }
    if re!(r"\.ps1$", "i").test(command) {
        return ("pwsh".to_owned(), with(&["-NoProfile", "-File", command]));
    }
    (command.to_owned(), with(&[]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_get_their_shell_and_quotes_go() {
        let invocation = |command, platform| build_command_invocation(command, &["--version"], platform);
        let shown = |(command, args): (String, Vec<String>)| format!("{command} {}", args.join(" "));
        let mac = Platform::from_name("darwin");
        assert_eq!(shown(invocation(" \"/opt/my agent\" ", mac)), "/opt/my agent --version");
        assert_eq!(shown(invocation("agent.PS1", mac)), "pwsh -NoProfile -File agent.PS1 --version");
        assert!(shown(invocation("agent.cmd", mac)).ends_with(" /d /s /c agent.cmd --version"));
        assert_eq!(shown(invocation("\"agent.cmd\"", Platform::from_name("win32"))), "agent.cmd --version");
        assert_eq!(normalize_executable_command("\""), "\"");
    }
}

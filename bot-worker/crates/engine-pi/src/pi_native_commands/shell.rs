//! !command
use tb_js::string::{len16, tail16, trim_end};
use tb_js::{Res, re};

use super::{Reply, Run, one_line};
use crate::pi_native_types::PiUserBash;

const BASH_REPLY_TAIL_CHARS: usize = 4_000;

pub(super) async fn bash_command(run: &Run, command: &str, exclude_from_context: bool) -> Res<Reply> {
    let t = run.t;
    if !run.context.bypass_approvals {
        let Some(approve) = &run.context.approve_bash else { return Ok(Reply::new(t.bash_needs_approval)) };
        run.live()?;
        let approved = approve(command.to_owned()).await?;
        run.live()?;
        if !approved {
            return Ok(Reply::new(t.bash_denied));
        }
    }
    let input = PiUserBash { command: command.to_owned(), exclude_from_context, on_output: None, abort_signal: run.context.abort_signal.clone() };
    let result = run.call(run.controls().run_user_bash(run.session_id(), input)).await?;
    let output = trim_end(&result.output);
    let cut = len16(output) > BASH_REPLY_TAIL_CHARS;
    let tail = if cut { tail16(output, BASH_REPLY_TAIL_CHARS) } else { output };
    // The fence must be longer than any backtick run in the output.
    let longest = re!(r"`+", "g").find_iter(tail).map(|ticks| ticks.end() - ticks.start()).max().unwrap_or(0).max(2);
    let fence = "`".repeat(longest + 1);
    let status = match result.exit_code {
        _ if result.cancelled => t.bash_cancelled.to_owned(),
        Some(code) => (t.bash_exit)(code),
        None => t.bash_no_exit.to_owned(),
    };
    let mut parts = vec![
        format!("`{}`", one_line(command, 200).replace('`', "'")),
        status,
        format!("{fence}\n{}\n{fence}", if tail.is_empty() { t.bash_no_output } else { tail }),
    ];
    if cut {
        parts.push(t.bash_tail.to_owned());
    }
    if let Some(log) = result.full_output_path.filter(|path| result.truncated && !path.is_empty()) {
        parts.push((t.bash_truncated)(&log));
    }
    if exclude_from_context {
        parts.push(t.bash_excluded.to_owned());
    }
    Ok(Reply::new(parts.join("\n")))
}

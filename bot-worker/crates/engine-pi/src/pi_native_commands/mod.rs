//! Pi's terminal built-ins, typed as conversation text.
//!
//! These are not session commands: sent through RPC `prompt` they would reach
//! the model as prose. This layer serves each one through the native controls,
//! or declines it with a plain explanation. It never forwards a built-in.
//!
//! Precedence mirrors Pi 1.5.2. The terminal matches built-ins on the trimmed
//! text before anything reaches `session.prompt`
//! (interactive-mode.ts:3324-3469), and extension commands are only looked up
//! inside `prompt` (agent-session.ts:2171-2178). So a built-in beats a session
//! command of the same name; Pi reports that as a conflict
//! (interactive-mode.ts:738-751). The one path to such a session command is a
//! built-in that takes no argument followed by text (`/tree x`): Pi's exact
//! match misses, and the extension command or template runs. That case is
//! returned unhandled here too. With no such session command Pi would send
//! the text to the model; this layer answers instead.
mod copy;
mod files;
mod model;
mod select;
mod session;
mod settings;
mod shell;
mod tree;
pub use session::{is_pi_compaction_noop, pi_compaction_noop_text};

use std::future::Future;
use std::rc::Rc;

use tb_js::promise::LocalFuture;
use tb_js::string::{group_digits, head16, len16, trim};
use tb_js::{AbortSignal, JsError, Map, Promise, Res, Value, number, re};
use tb_locale::Locale;

use crate::pi_native_types::{PI_NATIVE_BRIDGE_UNAVAILABLE, PI_NATIVE_BUSY, PI_NATIVE_REJECTED, PI_NATIVE_UNCERTAIN, PiNativeControls};
use crate::pi_rpc_protocol::{self, parse_pi_slash_command, pi_builtin_route, sanitize_pi_error_text};
use copy::{Copy, copy};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PiCommandChoice {
    pub label: String,
    pub description: Option<String>,
    pub value: String,
}

impl PiCommandChoice {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self { label: label.into(), description: None, value: value.into() }
    }

    fn described(self, description: Option<String>) -> Self {
        Self { description, ..self }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PiCommandText {
    pub placeholder: Option<String>,
    pub prefill: Option<String>,
    pub multiline: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PiCommandQuestion {
    /// Short header.
    pub title: String,
    pub message: Option<String>,
    /// May be empty when free text is allowed.
    pub options: Vec<PiCommandChoice>,
    /// Present when free text is accepted.
    pub text: Option<PiCommandText>,
    /// Several options may be chosen; the answer is then `Values`.
    pub multiple: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiCommandAnswer {
    Cancelled,
    Value(String),
    Values(Vec<String>),
    Text(String),
}

pub type PiCommandAsk = Rc<dyn Fn(PiCommandQuestion) -> LocalFuture<'static, Res<PiCommandAnswer>>>;
pub type PiApproveBash = Rc<dyn Fn(String) -> LocalFuture<'static, Res<bool>>>;
pub type PiReadNativeSettings = Rc<dyn Fn() -> LocalFuture<'static, Res<Map<String, Value>>>>;

#[derive(Clone)]
pub struct PiNativeCommandContext {
    pub session_id: String,
    pub controls: Rc<dyn PiNativeControls>,
    pub locale: Locale,
    /// The approval mode is `bypass`: a `!command` runs without a question.
    pub bypass_approvals: bool,
    /// Absent when the surface cannot show a card; choices are then printed with the argument form to send.
    pub ask: Option<PiCommandAsk>,
    /// Asks the owner before a `!command` runs in normal mode. Absent means it cannot be asked, so the command is refused.
    pub approve_bash: Option<PiApproveBash>,
    /// Per-request output directory; exports written here are delivered by the Host.
    pub output_dir: Option<String>,
    /// Pi's effective (global and project) settings as the running session reads them; never credentials.
    /// Absent or failing, Pi's defaults apply.
    pub read_native_settings: Option<PiReadNativeSettings>,
    pub abort_signal: Option<AbortSignal>,
}

impl PiNativeCommandContext {
    pub fn new(session_id: impl Into<String>, controls: Rc<dyn PiNativeControls>, locale: Locale) -> Self {
        Self {
            session_id: session_id.into(),
            controls,
            locale,
            bypass_approvals: false,
            ask: None,
            approve_bash: None,
            output_dir: None,
            read_native_settings: None,
            abort_signal: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiNativeCommandResult {
    /// Not a terminal built-in and not `!`: the caller forwards the text to Pi unchanged.
    NotHandled,
    /// Host-authored reply, never empty. `session_id` is set when the session
    /// was replaced, `file` when the reply brings one.
    Handled { text: String, session_id: Option<String>, file: Option<String> },
}

/// Options one card can hold. Longer lists show this many and accept text to narrow.
pub const PI_COMMAND_CARD_LIMIT: usize = 30;
const NARROW_ROUNDS: usize = 6;

/// Built-ins Pi itself parses with an argument (interactive-mode.ts:3336-3442).
const PI_ARGUMENT_BUILTINS: [&str; 8] = ["model", "thinking", "export", "import", "bug", "name", "login", "compact"];

/// Pi's editor matches these built-ins on the exact text only, so `/<name> <args>` is not the built-in there:
/// it goes to a session command of the same name when one exists (see `run_pi_native_command`).
pub fn pi_builtin_yields_to_session_command(name: &str, args: &str) -> bool {
    !args.is_empty() && !PI_ARGUMENT_BUILTINS.contains(&name)
}

/// Selector built-ins that get a text form here, for surfaces without cards.
const HOST_ARGUMENT_FORMS: [&str; 5] = ["fork", "tree", "settings", "trust", "scoped-models"];

#[derive(Default)]
struct Reply {
    text: String,
    session_id: Option<String>,
    file: Option<String>,
}

impl Reply {
    fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }

    fn replaced(text: impl Into<String>, session_id: String) -> Self {
        Self { text: text.into(), session_id: Some(session_id), file: None }
    }
}

const CANCELLED: &str = "Cancelled";

fn number(value: f64) -> String {
    if value.is_finite() { group_digits(number::round(value)) } else { "0".to_owned() }
}

fn one_line(value: &str, limit: usize) -> String {
    let flat = pi_rpc_protocol::one_line(value);
    if len16(&flat) > limit { format!("{}…", head16(&flat, limit - 1)) } else { flat }
}

struct Run {
    context: PiNativeCommandContext,
    t: &'static Copy,
}

impl Run {
    fn live(&self) -> Res {
        if self.context.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted) {
            return Err(JsError::class(&[CANCELLED], ""));
        }
        Ok(())
    }

    /// Await a control call, treating an abort that arrived meanwhile as cancellation.
    async fn call<T>(&self, work: impl Future<Output = Res<T>>) -> Res<T> {
        self.live()?;
        let value = work.await?;
        self.live()?;
        Ok(value)
    }

    fn controls(&self) -> &dyn PiNativeControls {
        &*self.context.controls
    }

    fn session_id(&self) -> &str {
        &self.context.session_id
    }

    /// Starts a control call at once. It runs on when another one of the same group fails first.
    fn start<T: 'static>(&self, work: impl FnOnce(Rc<dyn PiNativeControls>, String) -> LocalFuture<'static, Res<T>>) -> Promise<Rc<T>> {
        let work = work(self.context.controls.clone(), self.context.session_id.clone());
        Promise::start(async move { work.await.map(Rc::new) })
    }

    fn sentences(&self, parts: &[&str]) -> String {
        (self.t.sentences)(&parts.iter().map(|part| (*part).to_owned()).collect::<Vec<_>>())
    }
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

fn declined(run: &Run, name: &str, args: &str) -> Option<String> {
    let t = run.t;
    Some(match name {
        "resume" => t.host_resume.to_owned(),
        "quit" => t.host_quit.to_owned(),
        "login" => (t.terminal_login)(if re!(r"^[A-Za-z0-9][A-Za-z0-9._/-]{0,63}$").test(args) { args } else { "<provider>" }),
        "logout" => t.terminal_logout.to_owned(),
        "share" => t.terminal_share.to_owned(),
        "bug" => t.terminal_bug.to_owned(),
        "hotkeys" => t.terminal_hotkeys.to_owned(),
        "changelog" => t.terminal_changelog.to_owned(),
        "debug" | "arminsayshi" | "dementedelves" => (t.terminal_only)(name),
        _ => return None,
    })
}

async fn action(run: &Run, name: &str, args: &str) -> Res<Reply> {
    match name {
        "model" => model::model_command(run, args).await,
        "thinking" => session::thinking_command(run, args).await,
        "name" => session::name_command(run, args).await,
        "session" => session::session_command(run).await,
        "copy" => session::copy_command(run).await,
        "compact" => session::compact_command(run, args).await,
        "export" => files::export_command(run, args).await,
        "import" => files::import_command(run, args).await,
        "trust" => session::trust_command(run, args).await,
        "scoped-models" => model::scoped_models_command(run, args).await,
        "reload" => session::reload_command(run).await,
        "clone" => session::clone_command(run).await,
        "new" => session::new_command(run).await,
        "fork" => session::fork_command(run, args).await,
        "tree" => tree::tree_command(run, args).await,
        "settings" => settings::settings_command(run, args).await,
        _ => Ok(Reply::new((run.t.terminal_only)(name))),
    }
}

fn failure(run: &Run, label: &str, error: &JsError) -> String {
    let t = run.t;
    if error.is(CANCELLED) {
        return t.cancelled.to_owned();
    }
    if error.is(PI_NATIVE_BUSY) {
        return (t.busy)(label);
    }
    if error.is(PI_NATIVE_BRIDGE_UNAVAILABLE) {
        return (t.bridge_unavailable)(label);
    }
    if error.is(PI_NATIVE_UNCERTAIN) {
        return (t.uncertain)(label);
    }
    if error.is(PI_NATIVE_REJECTED) {
        let allowed = error.get("allowed");
        let allowed = allowed.iter().filter_map(Value::as_array).flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        return match error.get_str("reason").as_deref() {
            Some("model-unavailable") => t.rejected_model.to_owned(),
            Some("thinking-unsupported") => (t.rejected_thinking)(&allowed),
            Some("not-found") => t.rejected_not_found.to_owned(),
            _ => (t.rejected_invalid)(&allowed),
        };
    }
    if run.context.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted) {
        return t.cancelled.to_owned();
    }
    // Native text can carry stack frames and local paths: frames are dropped here, the sanitizer reduces paths and bounds the rest.
    let message = error.message();
    let lines: Vec<&str> = message.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).filter(|line| !re!(r"^\s*at\s+\S").test(line)).collect();
    (t.failed)(label, &sanitize_pi_error_text(&lines.join("\n"), 200))
}

async fn settle(run: &Run, label: &str, work: impl Future<Output = Res<Reply>>) -> PiNativeCommandResult {
    let reply = async {
        run.live()?;
        work.await
    };
    match reply.await {
        Ok(reply) => PiNativeCommandResult::Handled {
            text: if trim(&reply.text).is_empty() { run.t.done.to_owned() } else { reply.text },
            session_id: reply.session_id.filter(|id| !id.is_empty()),
            file: reply.file.filter(|file| !file.is_empty()),
        },
        Err(error) => PiNativeCommandResult::Handled { text: failure(run, label, &error), session_id: None, file: None },
    }
}

async fn has_session_command(run: &Run, name: &str) -> bool {
    run.controls().list_commands(run.session_id()).await.is_ok_and(|commands| commands.iter().any(|command| command.name == name))
}

/// Serve one conversation message when it is a Pi terminal built-in or a `!`
/// shell line. Everything else (extension commands, prompt templates,
/// `/skill:name`, `/mcp …`, unknown `/x`, ordinary text) is left to Pi.
pub async fn run_pi_native_command(text: &str, context: PiNativeCommandContext) -> PiNativeCommandResult {
    let input = trim(text);
    if input.is_empty() {
        return PiNativeCommandResult::NotHandled;
    }
    let run = Run { t: copy(context.locale), context };

    if let Some(line) = input.strip_prefix('!') {
        // `!` adds the output to the model's context, `!!` keeps it out; an empty command is ordinary text (interactive-mode.ts:3471-3487).
        let kept_out = line.strip_prefix('!');
        let command = trim(kept_out.unwrap_or(line));
        if command.is_empty() {
            return PiNativeCommandResult::NotHandled;
        }
        let excluded = kept_out.is_some();
        return settle(&run, if excluded { "!!" } else { "!" }, shell::bash_command(&run, command, excluded)).await;
    }

    let Some((name, args)) = parse_pi_slash_command(input).filter(|(name, _)| pi_builtin_route(name).is_some()) else {
        return PiNativeCommandResult::NotHandled;
    };
    let handled = |text: String| PiNativeCommandResult::Handled { text, session_id: None, file: None };

    if pi_builtin_yields_to_session_command(name, args) {
        // Pi matches these built-ins on the exact text only, so this goes to a session command of the same name when one exists.
        if has_session_command(&run, name).await {
            return PiNativeCommandResult::NotHandled;
        }
        if !HOST_ARGUMENT_FORMS.contains(&name) && declined(&run, name, args).is_none() {
            return handled((run.t.no_arguments)(name));
        }
    }

    if let Some(refusal) = declined(&run, name, args) {
        return handled(refusal);
    }
    settle(&run, &format!("/{name}"), action(&run, name, args)).await
}

#[cfg(test)]
mod tests {
    use tb_js::json::ValueExt;

    use super::*;

    #[test]
    fn says_exactly_what_the_original_says() {
        let recorded = tb_js::json::parse(include_str!("../../../../vectors/pi-native-copy.json")).unwrap();
        let mut entries = 0;
        for (locale, table) in [("en", Locale::En), ("zh", Locale::Zh), ("ja", Locale::Ja)] {
            for case in recorded.arr_prop(locale).unwrap() {
                let (name, args) = (case.str_prop("name").unwrap(), case.arr_prop("args").cloned().unwrap_or_default());
                // JavaScript leaves half an emoji (written as U+FFFD) where a cut meets one; here the half is dropped.
                let text = case.str_prop("text").map(|text| text.replace("\u{fffd}…", "…"));
                assert_eq!(copy::entry(copy(table), name, &args), text, "{locale} {name} {args:?}");
                entries += 1;
            }
        }
        assert!(entries > 3 * 188);
    }
}

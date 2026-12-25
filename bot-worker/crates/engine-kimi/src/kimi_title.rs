//! A conversation title is one non-interactive prompt (`kimi --prompt`) with an
//! agent that has no tools, in a Kimi home made for it and deleted afterwards.
//! Kimi always stores a session; here that session goes away with the home.
//!
//! The home holds links to the owner's `config.toml`, sign-in folders and
//! device files, so Kimi finds the same models and sign-in. Nothing in them is
//! read or copied here, and Kimi's refresh lock (`oauth/`) stays the owner's
//! own. There is no `mcp.json`, plugin, skill or AGENTS.md in it.
//!
//! Run against Kimi 2.11.0 with a loopback model and an owner home with an MCP
//! server, a skill and AGENTS.md files: the request had no tools and none of
//! their text, no MCP server started and the owner's home was unchanged.
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use tb_engine_api::AdapterUsage;
use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_kit::engine_session_restart::observe_engine_process_exit;
use tb_engine_kit::{ChildProcess, Env, SpawnFn, SpawnOptions, Utf8Decoder};
use tb_js::json::{ValueExt, parse};
use tb_js::string::len16;
use tb_js::time::{now_ms, sleep};
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, abort, fs, path, re};

use crate::kimi_acp_adapter::KillProcessTree;

/// The whole agent: no tools.
const AGENT_FILE: &str = "---\nname: conversation-title\ndescription: Writes a conversation title\ntools: []\n---\nYou write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.\n";
/// Linked by name, even when absent, so Kimi can never keep a sign-in or lock of its own here.
const LINKED_FOLDERS: [&str; 2] = ["credentials", "oauth"];
const LINKED_FILES: [&str; 3] = ["config.toml", "device_id", "region"];
const PREFIX: &str = "tarobot-kimi-title-";
/// The first version this was verified on. An older one might read `tools: []` as every tool.
const MINIMUM_VERSION: [f64; 3] = [2.0, 11.0, 0.0];
const VERSION_TIMEOUT_MS: u64 = 5_000;
const EXIT_WAIT_MS: u64 = 2_000;
const STALE_MS: f64 = 60.0 * 60_000.0;
const MAX_OUTPUT_CHARS: usize = 256 * 1024;

pub const KIMI_TITLE_ERROR: &str = "KimiTitleError";

fn failed() -> JsError {
    JsError::class(&[KIMI_TITLE_ERROR], "failed")
}

/// This Kimi or its setup can never write a title this way, so asking again will not help.
fn unsupported() -> JsError {
    JsError::class(&[KIMI_TITLE_ERROR], "unsupported")
}

/// How the Bot's Kimi is started.
#[derive(Clone)]
pub struct KimiTitleLaunch {
    /// The program and its arguments for these arguments of Kimi.
    pub invocation: Rc<dyn Fn(&[&str]) -> (String, Vec<String>)>,
    pub env: Env,
    pub spawn_fn: SpawnFn,
    pub kill_process_tree_fn: KillProcessTree,
}

impl KimiTitleLaunch {
    fn spawn(&self, args: &[&str], cwd: Option<&str>, env: Env) -> Res<ChildProcess> {
        let (command, args) = (self.invocation)(args);
        let options = SpawnOptions { cwd: cwd.map(str::to_owned), env: Some(env), windows_hide: true, ..SpawnOptions::default() };
        (self.spawn_fn)(&command, &args, options)
    }
}

pub struct KimiTitleOptions {
    pub launch: KimiTitleLaunch,
    /// The home the Bot's own Kimi uses.
    pub home: String,
    /// A model alias from the owner's configuration. Absent: Kimi's default.
    pub model: Option<String>,
    pub signal: Option<AbortSignal>,
    pub temporary_root: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KimiTitleAnswer {
    pub text: String,
    pub usage: Option<AdapterUsage>,
}

pub fn kimi_title_version_supported(output: &str) -> bool {
    let Some(found) = re!(r"(?:^|\s)v?(\d+)\.(\d+)\.(\d+)(-)?").exec(output) else { return false };
    for (index, minimum) in MINIMUM_VERSION.into_iter().enumerate() {
        let part: f64 = found.at(index + 1).parse().unwrap_or(0.0);
        if part != minimum {
            return part > minimum;
        }
    }
    found.get(4).is_none()
}

#[derive(Default)]
struct Output {
    text: String,
    length: usize,
    decoder: Utf8Decoder,
}

impl Output {
    /// Whether it is still within the limit.
    fn push(&mut self, chunk: &[u8]) -> bool {
        if self.length <= MAX_OUTPUT_CHARS {
            let text = self.decoder.write(chunk);
            self.length += len16(&text);
            self.text.push_str(&text);
        }
        self.length <= MAX_OUTPUT_CHARS
    }
}

/// Writes `input` and waits for the end of the process: its code and output.
/// Fails, and leaves the process as it is, when `signal` comes first.
async fn run(child: &ChildProcess, input: &str, signal: &AbortSignal) -> Res<(Option<i64>, String)> {
    let (ended, output) = (Deferred::new(), Rc::new(RefCell::new(Output::default())));
    let failure = ended.clone();
    child.on_error(move |_| {
        failure.reject(failed());
    });
    let closed = ended.clone();
    child.on_close(move |exit| {
        closed.resolve(exit.code);
    });
    child.stderr().on_data(|_| ());
    let (received, full) = (output.clone(), ended.clone());
    child.stdout().on_data(move |chunk| {
        if !received.borrow_mut().push(chunk) {
            full.reject(failed());
        }
    });
    child.stdin().on_error(|_| ());
    drop(child.stdin().end_with(input.to_owned()));
    let code = signal.race(ended.promise()).await.map_err(|_| failed())?;
    Ok((code, std::mem::take(&mut output.borrow_mut().text)))
}

/// Whether this Kimi was verified. `lifetime` ends the question with the Bot.
pub async fn probe_kimi_title_version(launch: &KimiTitleLaunch, lifetime: AbortSignal) -> bool {
    let Ok(child) = launch.spawn(&["--version"], None, launch.env.clone()) else { return false };
    let limit = AbortSignal::any([AbortSignal::timeout(VERSION_TIMEOUT_MS), lifetime]);
    match run(&child, "", &limit).await {
        Ok((code, output)) => code == Some(0) && kimi_title_version_supported(&output),
        Err(_) => {
            let _ = (launch.kill_process_tree_fn)(child.pid()).await;
            false
        }
    }
}

/// Every line that is a JSON object.
fn records(text: &str) -> impl Iterator<Item = Value> {
    text.split('\n').filter_map(|line| parse(line).ok().filter(Value::is_object))
}

#[derive(Default)]
struct SessionRecord {
    offered_tools: bool,
    usage: Option<AdapterUsage>,
}

/// Kimi's own record of the one session in this home: what it was offered and what it used.
async fn read_record(home: &str) -> SessionRecord {
    let mut found = SessionRecord::default();
    let mut folders = vec![std::path::PathBuf::from(path::join(&[home, "sessions"]))];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).await.unwrap_or_default() {
            if entry.is_dir {
                folders.push(entry.path);
            } else if entry.name == "wire.jsonl" {
                records(&fs::read_text(&entry.path).await.unwrap_or_default()).for_each(|record| found.add(&record));
            }
        }
    }
    found
}

impl SessionRecord {
    fn add(&mut self, record: &Value) {
        match record.str_prop("type") {
            Some("llm.tools_snapshot") => self.offered_tools |= !record.arr_prop("tools").is_some_and(Vec::is_empty),
            Some("usage.record") => {
                let used = record.prop("usage");
                let count = |key: &str| used.and_then(|used| used.f64_prop(key)).filter(|count| count.is_finite()).unwrap_or(0.0) as u64;
                let total = self.usage.take().unwrap_or_default();
                self.usage = Some(AdapterUsage {
                    input_tokens: total.input_tokens + count("inputOther"),
                    output_tokens: total.output_tokens + count("output"),
                    cached_tokens: Some(total.cached_tokens.unwrap_or(0) + count("inputCacheRead") + count("inputCacheCreation")),
                    ..AdapterUsage::default()
                });
            }
            _ => {}
        }
    }
}

/// A worker that was killed could not delete its home. Only this user's old folders with this name are touched.
async fn sweep_stale(root: &str) {
    for name in fs::names(root).await.unwrap_or_default() {
        if !name.starts_with(PREFIX) {
            continue;
        }
        let target = path::join(&[root, &name]);
        let Ok(info) = fs::lstat(&target).await else { continue };
        let is_own = fs::uid().is_none_or(|uid| uid == info.uid);
        if info.is_dir && now_ms() as f64 - info.mtime_ms >= STALE_MS && is_own {
            let _ = fs::rm_all(&target).await;
        }
    }
}

/// `is_folder` matters on Windows only.
async fn link(target: &str, link: &str, is_folder: bool) -> Res {
    #[cfg(unix)]
    let linked = tokio::fs::symlink(target, link).await;
    #[cfg(windows)]
    let linked = if is_folder { tokio::fs::symlink_dir(target, link).await } else { tokio::fs::symlink_file(target, link).await };
    let _ = is_folder;
    linked.map_err(|error| fs::io_error(&error, "symlink", Some(link.as_ref())))
}

struct Inner {
    launch: KimiTitleLaunch,
    model: Option<String>,
    /// Holds the other folders and the agent file.
    root: String,
    home: String,
    cwd: String,
    skills: String,
    agent: String,
    child: RefCell<Option<ChildProcess>>,
    asked: Cell<bool>,
    disposal: OnceCell<Promise<()>>,
}

#[derive(Clone)]
pub struct KimiTitleHome(Rc<Inner>);

/// Prepares the home. No process is started and no excerpt is written until
/// `ask`. Once begun it runs to its end: a caller that stops waiting aborts
/// `signal`.
pub fn open_kimi_title(options: KimiTitleOptions) -> Promise<KimiTitleHome> {
    Promise::start(open(options))
}

async fn open(options: KimiTitleOptions) -> Res<KimiTitleHome> {
    let signal = options.signal;
    abort::check(signal.as_ref())?;
    let temporary_root = options.temporary_root.unwrap_or_else(path::tmp);
    sweep_stale(&temporary_root).await;
    // Made for this user only.
    let root = fs::mkdtemp(path::join(&[&temporary_root, PREFIX])).await?;
    let inside = |name: &str| path::join(&[&root, name]);
    let title = KimiTitleHome(Rc::new(Inner {
        launch: options.launch,
        model: options.model.filter(|model| !model.is_empty()),
        home: inside("home"),
        cwd: inside("cwd"),
        skills: inside("skills"),
        agent: inside("agent.md"),
        root,
        child: RefCell::default(),
        asked: Cell::new(false),
        disposal: OnceCell::new(),
    }));
    let prepared = match title.0.prepare(&options.home).await {
        Ok(()) => abort::check(signal.as_ref()),
        failed => failed,
    };
    let Err(error) = prepared else { return Ok(title) };
    let _ = title.dispose().await;
    if signal.is_some_and(|signal| signal.is_aborted()) {
        return Err(error);
    }
    // Windows without the right to create file links. The files are not copied instead.
    Err(if error.has_code("EPERM") { unsupported() } else { failed() })
}

impl Inner {
    async fn prepare(&self, owner: &str) -> Res {
        for folder in [&self.home, &self.cwd, &self.skills] {
            fs::mkdir(folder, Some(0o700)).await?;
        }
        fs::write(&self.agent, AGENT_FILE, Some(0o600), fs::Flag::Replace).await?;
        for name in LINKED_FOLDERS {
            link(&path::join(&[owner, name]), &path::join(&[&self.home, name]), true).await?;
        }
        for name in LINKED_FILES {
            let source = path::join(&[owner, name]);
            if fs::stat(&source).await.is_ok_and(|info| info.is_file) {
                link(&source, &path::join(&[&self.home, name]), false).await?;
            }
        }
        Ok(())
    }

    /// Starts the one prompt of this home. Its text goes over stdin, never on a command line other users can list.
    fn start(&self) -> Res<ChildProcess> {
        let model = self.model.as_ref().map(|model| format!("--model={model}"));
        let mut args = vec!["--agent-file", &self.agent, "--skills-dir", &self.skills, "--output-format", "stream-json"];
        args.extend(model.as_deref());
        args.extend(["--prompt", "--stdin"]);
        let mut env = self.launch.env.clone();
        env.set("KIMI_CODE_HOME", self.home.as_str());
        // One request: no retry, no second step, and nothing that outlives it.
        for (name, value) in [
            ("KIMI_LOOP_MAX_ATTEMPTS_PER_STEP", "1"),
            ("KIMI_LOOP_MAX_STEPS_PER_TURN", "1"),
            ("KIMI_DISABLE_CRON", "1"),
            ("KIMI_CODE_NO_AUTO_UPDATE", "1"),
            ("KIMI_CODE_MODEL_CATALOG_REFRESH_ON_START", "0"),
        ] {
            env.set(name, value);
        }
        let child = self.launch.spawn(&args, Some(&self.cwd), env)?;
        *self.child.borrow_mut() = Some(child.clone());
        Ok(child)
    }

    async fn end(&self) -> Res {
        let child = self.child.borrow().clone();
        if let Some(child) = child.filter(|child| !child.has_exited()) {
            let exited = observe_engine_process_exit(&child);
            let _ = (self.launch.kill_process_tree_fn)(child.pid()).await;
            tokio::select! {
                _ = exited => {}
                () = sleep(EXIT_WAIT_MS) => {}
            }
        }
        fs::rm_all_retry(&self.root, 5, 100).await
    }
}

/// The text of the one plain answer of a process that ended well.
fn answer_of(code: Option<i64>, output: &str) -> Option<String> {
    let mut messages = records(output).filter(|message| message.str_prop("role") != Some("meta"));
    let (reply, more) = (messages.next()?, messages.next().is_some());
    let calls_tool = reply.arr_prop("tool_calls").is_some_and(|calls| !calls.is_empty());
    let is_answer = code == Some(0) && !more && !calls_tool && reply.str_prop("role") == Some("assistant");
    reply.str_prop("content").filter(|_| is_answer).map(str::to_owned)
}

impl KimiTitleHome {
    /// One question, one answer. A second call is refused. Runs to its end even
    /// when nobody waits; aborting `signal` ends the process.
    pub fn ask(&self, text: &str, signal: AbortSignal) -> Promise<KimiTitleAnswer> {
        let (title, text) = (self.clone(), text.to_owned());
        Promise::start(async move { title.answer(text, signal).await })
    }

    /// Ends the process and deletes the home. Idempotent.
    pub fn dispose(&self) -> Promise<()> {
        if let Some(disposal) = self.0.disposal.get() {
            return disposal.clone();
        }
        let title = self.clone();
        let disposal = Promise::start(async move { title.0.end().await });
        self.0.disposal.get_or_init(|| disposal).clone()
    }

    async fn answer(self, text: String, signal: AbortSignal) -> Res<KimiTitleAnswer> {
        let title = &*self.0;
        if title.asked.get() || title.disposal.get().is_some() {
            return Err(failed());
        }
        title.asked.set(true);
        signal.throw_if_aborted()?;
        let mut usage = None;
        let asking = async {
            let child = title.start()?;
            let (code, output) = run(&child, &text, &signal).await?;
            let record = read_record(&title.home).await;
            usage = record.usage;
            if record.offered_tools {
                return Err(unsupported());
            }
            answer_of(code, &output).ok_or_else(failed)
        };
        match asking.await {
            Ok(text) => Ok(KimiTitleAnswer { text, usage }),
            Err(error) => {
                if usage.is_none() {
                    usage = read_record(&title.home).await.usage;
                }
                // What could not be deleted is reported by whoever disposes of this.
                let _ = self.dispose().await;
                let refused = || if error.is(KIMI_TITLE_ERROR) { error } else { failed() };
                Err(with_failed_turn_usage(signal.throw_if_aborted().err().unwrap_or_else(refused), usage.as_ref()))
            }
        }
    }
}

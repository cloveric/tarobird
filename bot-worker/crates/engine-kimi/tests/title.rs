//! `tests/kimi-title.test.ts`.
#![cfg(unix)]
mod common;

use std::cell::{Cell, RefCell};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use common::{TempDir, pass, run, until};
use tb_engine_api::errors::failed_turn_usage;
use tb_engine_api::{AdapterResponse, AdapterUsage, EngineAdapter, Method, OpenTitleInput, SideMessage};
use tb_engine_kimi::kimi_acp_adapter::{KillProcessTree, KimiAcpAdapter, KimiAcpAdapterOptions};
use tb_engine_kimi::kimi_title::*;
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::{Env, SpawnFn};
use tb_js::json::stringify;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, json, spawn};

const TITLE: &str = r#"{"title":"Backup drive"}"#;
const PREFIX: &str = "tarobot-kimi-title-";
const CONFIG: &str = "default_model = \"main\"\n[models.main]\nprovider = \"p\"\nmodel = \"m\"\n";

fn meta() -> Value {
    json!({ "role": "meta", "type": "system.version", "version": "2.11.0" })
}

fn assistant(content: Value) -> Value {
    json!({ "role": "assistant", "content": content })
}

fn usage() -> AdapterUsage {
    AdapterUsage { input_tokens: 100, output_tokens: 9, cached_tokens: Some(8), ..AdapterUsage::default() }
}

fn never() -> AbortSignal {
    AbortController::new().signal()
}

/// The owner's Kimi home and a temporary folder of the test's own.
struct Folders {
    root: TempDir,
    owner: PathBuf,
    temporary: PathBuf,
}

fn folders() -> Folders {
    let root = TempDir::new();
    let (owner, temporary) = (root.0.join("owner"), root.0.join("tmp"));
    for folder in [&temporary, &owner.join("credentials"), &owner.join("skills")] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(owner.join("config.toml"), CONFIG).unwrap();
    for name in ["device_id", "mcp.json", "AGENTS.md"] {
        std::fs::write(owner.join(name), "owner").unwrap();
    }
    Folders { root, owner, temporary }
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

impl Folders {
    fn left(&self) -> Vec<String> {
        names(&self.temporary)
    }

    /// The homes in the system's temporary folder that link to this owner.
    fn homes_of_the_bot(&self) -> Vec<PathBuf> {
        let folders = std::fs::read_dir(tb_js::path::tmp()).unwrap().filter_map(|entry| Some(entry.ok()?.path()));
        folders.filter(|folder| std::fs::read_link(folder.join("home/credentials")).is_ok_and(|to| to == self.owner.join("credentials"))).collect()
    }
}

struct Call {
    args: Vec<String>,
    env: Env,
    cwd: String,
    stdin: String,
    home: PathBuf,
    files: Vec<String>,
    agent: String,
}

/// What a scripted Kimi does.
struct Fake {
    version: &'static str,
    output: Vec<Value>,
    wire: Vec<Value>,
    code: i64,
    hang: bool,
    /// `--version` never answers either.
    silent: bool,
}

impl Default for Fake {
    fn default() -> Self {
        let used = json!({ "type": "usage.record", "usage": { "inputOther": 100, "output": 9, "inputCacheRead": 7, "inputCacheCreation": 1 } });
        Self {
            version: "2.11.0",
            output: vec![meta(), assistant(json!(TITLE))],
            wire: vec![json!({ "type": "llm.tools_snapshot", "tools": [] }), used],
            code: 0,
            hang: false,
            silent: false,
        }
    }
}

struct Child {
    fake: FakeChild,
    pid: u32,
    ended: Cell<bool>,
}

impl Child {
    fn end(&self, code: Option<i64>) {
        if !self.ended.replace(true) {
            self.fake.exit(code, None);
        }
    }
}

struct Kimi {
    calls: Rc<RefCell<Vec<Call>>>,
    children: Rc<RefCell<Vec<Rc<Child>>>>,
    spawn_fn: SpawnFn,
    kill: KillProcessTree,
}

fn kimi(fake: Fake) -> Kimi {
    let fake = Rc::new(fake);
    let calls: Rc<RefCell<Vec<Call>>> = Rc::default();
    let children: Rc<RefCell<Vec<Rc<Child>>>> = Rc::default();
    let (recorded, started) = (calls.clone(), children.clone());
    let spawn_fn: SpawnFn = Rc::new(move |_, args, options| {
        // Above the numbers a system gives out, so nothing done to it reaches a real process.
        let pid = 1_000_070_000 + started.borrow().len() as u32;
        let child = Rc::new(Child { fake: FakeChild::new(pid), pid, ended: Cell::new(false) });
        started.borrow_mut().push(child.clone());
        let process = child.fake.child.clone();
        if args.iter().any(|arg| arg == "--version") {
            let fake = fake.clone();
            spawn(async move {
                if !fake.silent {
                    drop(child.fake.stdout().write(format!("{}\n", fake.version)));
                    child.end(Some(0));
                }
            });
            return Ok(process);
        }
        let stdin = Rc::new(RefCell::new(Vec::new()));
        let text = stdin.clone();
        child.fake.stdin().on_data(move |chunk| text.borrow_mut().extend_from_slice(chunk));
        let (args, env, cwd) = (args.to_vec(), options.env.unwrap_or_default(), options.cwd.unwrap_or_default());
        let (calls, fake, running) = (recorded.clone(), fake.clone(), child.clone());
        child.fake.stdin().on_end(move || {
            let home = PathBuf::from(env.get("KIMI_CODE_HOME").unwrap());
            let agent = &args[args.iter().position(|arg| arg == "--agent-file").unwrap() + 1];
            calls.borrow_mut().push(Call {
                args: args.clone(),
                env: env.clone(),
                cwd: cwd.clone(),
                stdin: String::from_utf8(stdin.borrow().clone()).unwrap(),
                files: names(&home),
                agent: std::fs::read_to_string(agent).unwrap(),
                home: home.clone(),
            });
            let session = home.join("sessions/wd/session_a/agents/main");
            std::fs::create_dir_all(&session).unwrap();
            let wire: String = fake.wire.iter().map(|line| stringify(line) + "\n").collect();
            std::fs::write(session.join("wire.jsonl"), wire + "not json").unwrap();
            if fake.hang {
                return;
            }
            for line in &fake.output {
                drop(running.fake.stdout().write(stringify(line) + "\n"));
            }
            running.end(Some(fake.code));
        });
        Ok(process)
    });
    let killed = children.clone();
    let kill: KillProcessTree = Rc::new(move |pid| {
        let child = killed.borrow().iter().find(|child| Some(child.pid) == pid).cloned();
        if let Some(child) = child {
            child.end(None);
        }
        Promise::resolved(())
    });
    Kimi { calls, children, spawn_fn, kill }
}

fn env() -> Env {
    let mut env = Env::new();
    env.set("PATH", "/synthetic/bin");
    env
}

impl Kimi {
    fn open_with(&self, folders: &Folders, model: Option<&str>, signal: Option<AbortSignal>) -> Promise<KimiTitleHome> {
        open_kimi_title(KimiTitleOptions {
            launch: KimiTitleLaunch {
                invocation: Rc::new(|args| ("kimi".to_owned(), args.iter().map(|arg| (*arg).to_owned()).collect())),
                env: env(),
                spawn_fn: self.spawn_fn.clone(),
                kill_process_tree_fn: self.kill.clone(),
            },
            home: folders.owner.to_str().unwrap().to_owned(),
            model: model.map(str::to_owned),
            signal,
            temporary_root: Some(folders.temporary.to_str().unwrap().to_owned()),
        })
    }

    async fn open(&self, folders: &Folders) -> KimiTitleHome {
        self.open_with(folders, None, None).await.unwrap()
    }

    fn all_ended(&self) -> bool {
        self.children.borrow().iter().all(|child| child.ended.get())
    }
}

#[track_caller]
fn refused<T>(result: Res<T>) -> JsError {
    result.err().expect("a refusal")
}

#[track_caller]
fn title_error(error: &JsError, message: &str) {
    assert!(error.is(KIMI_TITLE_ERROR), "{error:?}");
    assert_eq!(error.message(), message);
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn asks_an_agent_without_tools_once_in_a_home_of_its_own_that_is_deleted_afterwards() {
    run(async {
        let (at, f) = (folders(), kimi(Fake::default()));
        let title = f.open_with(&at, Some("main"), None).await.unwrap();
        // Nothing runs until the question is there.
        assert!(f.children.borrow().is_empty());
        let root = at.temporary.join(&at.left()[0]);
        for folder in [root.clone(), root.join("home"), root.join("cwd"), root.join("skills")] {
            assert_eq!(mode(&folder), 0o700);
        }
        assert_eq!(mode(&root.join("agent.md")), 0o600);
        let answer = title.ask("the excerpts", never()).await.unwrap();
        assert_eq!(answer, KimiTitleAnswer { text: TITLE.into(), usage: Some(usage()) });
        title_error(&refused(title.ask("another", never()).await), "failed");
        {
            let calls = f.calls.borrow();
            let [call] = calls.as_slice() else { panic!("{} calls", calls.len()) };
            assert_eq!(call.stdin, "the excerpts");
            // The whole command line. The text is not on it: other users can list it.
            let inside = |name: &str| root.join(name).to_str().unwrap().to_owned();
            let (agent, skills) = (inside("agent.md"), inside("skills"));
            let expected = ["--agent-file", &agent, "--skills-dir", &skills, "--output-format", "stream-json", "--model=main", "--prompt", "--stdin"];
            assert_eq!(call.args, expected);
            assert!(call.agent.lines().any(|line| line == "tools: []"));
            assert!(call.agent.starts_with("---\nname: conversation-title\n") && call.agent.contains("You have no tools."));
            assert_eq!(call.files, ["config.toml", "credentials", "device_id", "oauth"]);
            assert_eq!((call.cwd.as_str(), call.home.as_path()), (inside("cwd").as_str(), root.join("home").as_path()));
            assert!(names(&root.join("cwd")).is_empty() && names(&root.join("skills")).is_empty());
            let mut environment: Vec<_> = call.env.iter().collect();
            environment.sort_unstable();
            let home = inside("home");
            let expected = [
                ("KIMI_CODE_HOME", home.as_str()),
                ("KIMI_CODE_MODEL_CATALOG_REFRESH_ON_START", "0"),
                ("KIMI_CODE_NO_AUTO_UPDATE", "1"),
                ("KIMI_DISABLE_CRON", "1"),
                ("KIMI_LOOP_MAX_ATTEMPTS_PER_STEP", "1"),
                ("KIMI_LOOP_MAX_STEPS_PER_TURN", "1"),
                ("PATH", "/synthetic/bin"),
            ];
            assert_eq!(environment, expected);
        }
        title.dispose().await.unwrap();
        title.dispose().await.unwrap();
        assert!(at.left().is_empty());
        assert_eq!(names(&at.owner), ["AGENTS.md", "config.toml", "credentials", "device_id", "mcp.json", "skills"]);
    });
}

#[test]
fn links_the_owner_s_sign_in_and_never_copies_it() {
    run(async {
        let (at, f) = (folders(), kimi(Fake::default()));
        // Nothing opens the sign-in: it could not be read here at all.
        std::fs::write(at.owner.join("credentials/token"), "synthetic").unwrap();
        std::fs::set_permissions(at.owner.join("credentials/token"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let title = f.open(&at).await;
        let home = at.temporary.join(&at.left()[0]).join("home");
        assert_eq!(names(&home), ["config.toml", "credentials", "device_id", "oauth"]);
        for name in names(&home) {
            assert!(std::fs::symlink_metadata(home.join(&name)).unwrap().is_symlink(), "{name}");
            assert_eq!(std::fs::read_link(home.join(&name)).unwrap(), at.owner.join(&name));
        }
        // `oauth` is Kimi's refresh lock. Linked while absent, so Kimi cannot make a second lock here.
        assert!(!at.owner.join("oauth").exists());
        let before = std::fs::metadata(at.owner.join("config.toml")).unwrap();
        title.dispose().await.unwrap();
        // Deleting the home removes the links, not what they point to.
        let after = std::fs::metadata(at.owner.join("config.toml")).unwrap();
        assert_eq!((before.ino(), before.mtime(), before.len()), (after.ino(), after.mtime(), after.len()));
        assert!(at.owner.join("credentials/token").exists());
        assert!(at.left().is_empty());
        // Disposed of before it was asked: nothing runs any more.
        title_error(&refused(title.ask("late", never()).await), "failed");
        assert!(f.children.borrow().is_empty());
    });
}

#[test]
fn refuses_anything_but_one_plain_answer_and_keeps_what_it_cost() {
    run(async {
        let good = || assistant(json!(TITLE));
        let mut calls_tool = good();
        calls_tool["tool_calls"] = json!([{ "id": "1" }]);
        let cases = [
            Fake { output: vec![meta()], ..Fake::default() },
            Fake { output: vec![good(), good()], ..Fake::default() },
            Fake { code: 1, ..Fake::default() },
            Fake { output: vec![json!({ "role": "tool", "content": "x" })], ..Fake::default() },
            Fake { output: vec![good(), json!({ "role": "tool", "content": "x" })], ..Fake::default() },
            Fake { output: vec![calls_tool], ..Fake::default() },
            Fake { output: vec![assistant(json!([{ "type": "text" }]))], ..Fake::default() },
            // More than any title.
            Fake { output: vec![assistant(json!("x".repeat(256 * 1024 + 1)))], ..Fake::default() },
        ];
        for (index, fake) in cases.into_iter().enumerate() {
            let (at, f) = (folders(), kimi(fake));
            let error = refused(f.open(&at).await.ask("x", never()).await);
            title_error(&error, "failed");
            assert_eq!(failed_turn_usage(&error), Some(usage()), "case {index}");
            assert!(at.left().is_empty(), "case {index}");
            assert!(f.all_ended(), "case {index}");
        }
        // Kimi's own record says a tool was on offer, or does not say which were: the answer is not used.
        for snapshot in [json!({ "type": "llm.tools_snapshot", "tools": [{ "name": "Bash" }] }), json!({ "type": "llm.tools_snapshot" })] {
            let (at, f) = (folders(), kimi(Fake { wire: vec![snapshot, Fake::default().wire.remove(1)], ..Fake::default() }));
            let error = refused(f.open(&at).await.ask("x", never()).await);
            title_error(&error, "unsupported");
            assert_eq!(failed_turn_usage(&error), Some(usage()));
            assert!(at.left().is_empty());
        }
    });
}

#[test]
fn adds_up_every_model_call_kimi_recorded() {
    run(async {
        let mut wire = Fake::default().wire;
        wire.push(json!({ "type": "usage.record", "usage": { "inputOther": 5, "output": "many" } }));
        let (at, f) = (folders(), kimi(Fake { wire, ..Fake::default() }));
        let title = f.open(&at).await;
        let answer = title.ask("x", never()).await.unwrap();
        assert_eq!(answer.usage, Some(AdapterUsage { input_tokens: 105, ..usage() }));
        title.dispose().await.unwrap();
    });
}

#[test]
fn a_kimi_that_cannot_be_started_leaves_no_home() {
    run(async {
        let (at, mut f) = (folders(), kimi(Fake::default()));
        f.spawn_fn = Rc::new(|_, _, _| Err(JsError::new("spawn kimi ENOENT")));
        title_error(&refused(f.open(&at).await.ask("x", never()).await), "failed");
        assert!(at.left().is_empty());
    });
}

#[test]
fn stops_with_the_caller_s_signal_and_leaves_neither_a_process_nor_a_home() {
    run(async {
        let (at, f) = (folders(), kimi(Fake { hang: true, ..Fake::default() }));
        let title = f.open(&at).await;
        let stop = AbortController::new();
        let asking = title.ask("x", stop.signal());
        until(|| f.calls.borrow().len() == 1).await;
        stop.abort_with(JsError::new("stopped"));
        let error = refused(asking.await);
        assert_eq!(error.message(), "stopped");
        assert_eq!(failed_turn_usage(&error), Some(usage()));
        assert!(f.all_ended());
        assert!(at.left().is_empty());
        let gone = AbortController::new();
        gone.abort_with(JsError::new("gone"));
        assert_eq!(refused(f.open_with(&at, None, Some(gone.signal())).await).message(), "gone");
        // Withdrawn while the home is made.
        let late = AbortController::new();
        let opening = f.open_with(&at, None, Some(late.signal()));
        late.abort_with(JsError::new("late"));
        assert_eq!(refused(opening.await).message(), "late");
        assert!(at.left().is_empty());
    });
}

#[test]
fn removes_a_home_that_a_killed_worker_left_and_nothing_else() {
    run(async {
        let at = folders();
        let (old, new) = (format!("{PREFIX}old"), format!("{PREFIX}new"));
        for name in [&old, &new, "another-folder"] {
            std::fs::create_dir(at.temporary.join(name)).unwrap();
        }
        // A link with this name is not a home, however old.
        std::os::unix::fs::symlink(&at.owner, at.temporary.join(format!("{PREFIX}link"))).unwrap();
        let hours_ago = SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        for name in [&old, "another-folder"] {
            std::fs::File::open(at.temporary.join(name)).unwrap().set_modified(hours_ago).unwrap();
        }
        kimi(Fake::default()).open(&at).await.dispose().await.unwrap();
        assert_eq!(at.left(), ["another-folder".to_owned(), format!("{PREFIX}link"), new]);
        assert!(at.owner.join("config.toml").exists());
    });
}

#[test]
fn accepts_only_versions_it_was_verified_on_or_later() {
    for version in ["2.11.0", "kimi 2.11.3", "2.12.0", "v3.0.0", "2.12.0-rc.1"] {
        assert!(kimi_title_version_supported(version), "{version}");
    }
    for version in ["2.10.9", "1.99.0", "2.11.0-rc.1", "", "unknown"] {
        assert!(!kimi_title_version_supported(version), "{version}");
    }
}

fn bot(at: &Folders, f: &Kimi) -> Rc<KimiAcpAdapter> {
    let options = KimiAcpAdapterOptions {
        workspace_path: Some(at.root.text()),
        engine_home_path: Some(at.owner.to_str().unwrap().to_owned()),
        child_env: Some(env()),
        spawn: Some(f.spawn_fn.clone()),
        kill_process_tree: Some(f.kill.clone()),
        mcp_servers: Some(vec![]),
        ..KimiAcpAdapterOptions::default()
    };
    Rc::new(KimiAcpAdapter::new("kimi", options))
}

fn send(adapter: &Rc<KimiAcpAdapter>) -> Promise<AdapterResponse> {
    let adapter = adapter.clone();
    Promise::start(async move {
        let input = OpenTitleInput { source_session_id: "session_main".into(), ..OpenTitleInput::default() };
        let title = adapter.open_title_session(input).await?;
        assert!(title.native_id().starts_with("kimi-title-"));
        let question = SideMessage {
            text: "the excerpts".into(),
            attachments: vec![],
            app_platform_tools: None,
            turn_instructions: Some("private instructions".into()),
            on_engine_event: Rc::new(|_| Promise::resolved(())),
            abort_signal: never(),
        };
        let answer = title.send(question).await;
        title.dispose().await?;
        answer
    })
}

#[test]
fn serves_the_bot_with_only_the_text_and_checks_the_version_once() {
    run(async {
        let (at, f) = (folders(), kimi(Fake::default()));
        let adapter = bot(&at, &f);
        assert!(adapter.title_capability() && adapter.supports(Method::OpenTitleSession));
        assert!(f.children.borrow().is_empty());
        for _ in 0..2 {
            let answer = send(&adapter).await.unwrap();
            assert_eq!((answer.text.as_str(), answer.usage), (TITLE, Some(usage())));
        }
        for call in f.calls.borrow().iter() {
            assert_eq!(call.stdin, "the excerpts");
            assert!(!call.home.exists());
        }
        assert_eq!((f.calls.borrow().len(), f.children.borrow().len()), (2, 3));
        adapter.destroy().await.unwrap();
        assert_eq!(refused(send(&adapter).await).message(), "expired");
        assert!(at.homes_of_the_bot().is_empty());
        assert_eq!(f.children.borrow().len(), 3);
    });
}

#[test]
fn does_not_run_the_owner_s_hooks_an_unverified_kimi_or_an_unreadable_configuration() {
    run(async {
        let at = folders();
        let old = kimi(Fake { version: "2.10.0", ..Fake::default() });
        let outdated = bot(&at, &old);
        assert_eq!(refused(send(&outdated).await).message(), "unsupported");
        assert!(old.calls.borrow().is_empty());
        // Asked again: Kimi may have been updated meanwhile.
        assert_eq!(refused(send(&outdated).await).message(), "unsupported");
        assert_eq!(old.children.borrow().len(), 2);

        let f = kimi(Fake::default());
        let hooked = bot(&at, &f);
        std::fs::write(at.owner.join("config.toml"), "[[hooks]]\nevent = \"UserPromptSubmit\"\ncommand = \"notify\"\n").unwrap();
        assert_eq!(refused(send(&hooked).await).message(), "unsupported");
        std::fs::write(at.owner.join("config.toml"), "not = = toml").unwrap();
        assert_eq!(refused(send(&hooked).await).message(), "failed");
        std::fs::remove_file(at.owner.join("config.toml")).unwrap();
        assert_eq!(refused(send(&hooked).await).message(), "failed");
        assert!(f.children.borrow().is_empty());
        assert!(at.homes_of_the_bot().is_empty());
        outdated.destroy().await.unwrap();
        hooked.destroy().await.unwrap();
    });
}

#[test]
fn ends_a_title_that_is_running_when_the_bot_stops() {
    run(async {
        let (at, f) = (folders(), kimi(Fake { hang: true, ..Fake::default() }));
        let adapter = bot(&at, &f);
        let sending = send(&adapter);
        until(|| f.calls.borrow().len() == 1).await;
        assert_eq!(at.homes_of_the_bot().len(), 1);
        adapter.destroy().await.unwrap();
        // Gone when `destroy` is done, not some time later.
        assert!(f.all_ended());
        assert!(at.homes_of_the_bot().is_empty());
        assert_eq!(refused(sending.await).message(), "Adapter destroyed");
    });
}

#[test]
fn ends_a_version_check_and_a_home_nobody_disposed_of_with_the_bot() {
    run(async {
        let (at, f) = (folders(), kimi(Fake { silent: true, ..Fake::default() }));
        let adapter = bot(&at, &f);
        let sending = send(&adapter);
        until(|| f.children.borrow().len() == 1).await;
        adapter.destroy().await.unwrap();
        assert!(f.all_ended());
        assert_eq!(refused(sending.await).message(), "expired");

        let f = kimi(Fake::default());
        let adapter = bot(&at, &f);
        adapter.open_title_session(OpenTitleInput::default()).await.unwrap();
        assert_eq!(at.homes_of_the_bot().len(), 1);
        pass(5).await;
        adapter.destroy().await.unwrap();
        assert!(at.homes_of_the_bot().is_empty());
    });
}

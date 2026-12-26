//! A TypeScript worker and a Rust worker take turns on one state directory and
//! exclude each other. The other side is a real process with the original
//! modules, `interop_peer.ts`, run by `npx tsx` from the repository's own
//! `node_modules`.
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tb_engine_api::{AdapterResponse, EngineAdapter, HistoryBoundary, HistoryChange, HistoryResult, HistoryState, HistoryStateInput, Method, UserMessageInput};
use tb_js::{JsError, Map, Res, Value, json};
use tb_state::access_store::{AccessPolicy, AccessStore};
use tb_state::audit_log::{append_audit_event, parse_audit_events, resolve_audit_log_path};
use tb_state::conversation_history::{
    ConversationHistoryApply, ConversationHistoryController, ConversationHistoryFinalize, ConversationHistoryScope, HistoryAction, HistoryDestination,
    HistoryNativeResult, HistorySessionManager,
};
use tb_state::cron_store::{CronJobInput, CronJobUpdate, CronRunResult, CronStore};
use tb_state::cron_store_schema::RunOnceTrigger;
use tb_state::delivery_obligation_store as delivery;
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::file_workflow_store::{ArchiveTarget, FileWorkflowOutcome, FileWorkflowStore};
use tb_state::instance_lock::{acquire_instance_lock, resolve_instance_lock_path};
use tb_state::process_epoch::read_process_epoch;
use tb_state::restart_loop_guard::{RestartLoopCheck, RestartLoopOptions, clear_restart_loop_state, is_restart_loop_tripped, record_unclean_boot_and_check};
use tb_state::service_lifecycle_log::{ServiceLifecycleEvent, ServiceLifecycleEventType, append_service_lifecycle_event_sync};
use tb_state::session_store::{SessionHistoryBinding, SessionHistoryFinalization, SessionStore};
use tb_state::timeline_log::{append_timeline_event, parse_timeline_events, resolve_timeline_log_path};
use tb_state::turn_lock::{BridgeTurnLockOptions, bridge_conversation_lock_id, resolve_bridge_turn_lock_path, session_lock_namespace, with_bridge_turn_lock};
use tb_state::usage_store::{TurnUsage, UsageStore};

struct Temp(String);

impl Temp {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("tb-interop-{name}-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(tb_js::path::plain(std::fs::canonicalize(path).unwrap()).to_string_lossy().into_owned())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn join(dir: &str, name: &str) -> String {
    tb_js::path::join(&[dir, name])
}

fn local<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async { tokio::time::timeout(Duration::from_secs(120), work).await.expect("the two sides are stuck") })
}

type Answer = Result<Value, String>;
type Waiting = Rc<RefCell<HashMap<u64, tokio::sync::oneshot::Sender<Answer>>>>;

/// The TypeScript process.
struct Peer {
    child: Child,
    input: RefCell<Option<ChildStdin>>,
    waiting: Waiting,
    next: Cell<u64>,
}

impl Peer {
    fn start() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap();
        let mut child = Command::new(if cfg!(windows) { "npx.cmd" } else { "npx" })
            .args(["--no-install", "tsx"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/interop_peer.ts"))
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("needs Node and the repository's node_modules (npm ci)");
        let output = child.stdout.take().unwrap();
        let (send, mut lines) = tokio::sync::mpsc::unbounded_channel::<Value>();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let _ = send.send(serde_json::from_str(&line).unwrap_or_else(|_| panic!("not an answer: {line}")));
            }
        });
        let waiting = Waiting::default();
        let answers = waiting.clone();
        tokio::task::spawn_local(async move {
            while let Some(mut line) = lines.recv().await {
                let answer = match line.get("error").and_then(Value::as_str) {
                    Some(error) => Err(error.to_owned()),
                    None => Ok(line["value"].take()),
                };
                if let Some(waiter) = answers.borrow_mut().remove(&line["id"].as_u64().unwrap()) {
                    let _ = waiter.send(answer);
                }
            }
            // The process has ended: nobody waits any longer.
            answers.borrow_mut().clear();
        });
        Self { input: RefCell::new(child.stdin.take()), child, waiting, next: Cell::new(0) }
    }

    /// Sent at once; the returned future only waits for the answer.
    fn ask(&self, dir: &str, step: &str, input: &Value) -> impl Future<Output = Answer> + use<> {
        let id = self.next.replace(self.next.get() + 1);
        let (send, answer) = tokio::sync::oneshot::channel();
        self.waiting.borrow_mut().insert(id, send);
        // Node's readline also ends a line at U+2028.
        let line = json!({ "id": id, "step": step, "dir": dir, "input": input }).to_string().replace('\u{2028}', "\\u2028");
        writeln!(self.input.borrow_mut().as_mut().unwrap(), "{line}").unwrap();
        async move { answer.await.unwrap_or_else(|_| Err("the TypeScript process has ended".to_owned())) }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        // It ends when its input does.
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

fn text_of(file: impl AsRef<Path>) -> String {
    std::fs::read_to_string(file).unwrap_or_default()
}

/// One visit to what the lock protects. Fails if anybody else is inside.
async fn visit(dir: String) -> Res<()> {
    let (inside, count) = (join(&dir, "inside"), join(&dir, "count"));
    std::fs::OpenOptions::new().write(true).create_new(true).open(&inside).map_err(|error| JsError::new(format!("overlap: {error}")))?;
    let seen = text_of(&count).parse().unwrap_or(0);
    tb_js::time::sleep(tb_js::hash::random_bytes(1)[0] as u64 % 3).await;
    std::fs::write(&count, (seen + 1).to_string()).unwrap();
    std::fs::OpenOptions::new().append(true).create(true).open(join(&dir, "order")).unwrap().write_all(b"rust\n").unwrap();
    std::fs::remove_file(&inside).unwrap();
    Ok(())
}

async fn contend(dir: String, kind: &'static str, rounds: usize) -> Res<()> {
    for round in 0..rounds {
        let inside = dir.clone();
        match kind {
            "mutex" => with_file_mutex(&join(&dir, "target.json"), move || visit(inside), FileMutexOptions::default()).await?,
            "turn" => with_bridge_turn_lock(&format!("interop:{dir}"), move || visit(inside), BridgeTurnLockOptions::default()).await?,
            _ => loop {
                let lock = match acquire_instance_lock(&dir).await {
                    Ok(lock) => lock,
                    Err(error) if error.message().starts_with("Instance lock already held by pid ") => {
                        tb_js::time::sleep(1 + u64::from(tb_js::hash::random_bytes(1)[0]) % 4).await;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                visit(inside.clone()).await?;
                if round % 2 == 1 {
                    lock.release_sync()
                } else {
                    lock.release().await?
                }
                break;
            },
        }
        tb_js::time::sleep(u64::from(tb_js::hash::random_bytes(1)[0]) % 2).await;
    }
    Ok(())
}

fn both_contend(kind: &'static str, rounds: usize) {
    const TASKS: usize = 3;
    local(async {
        let dir = Temp::new(kind);
        let peer = Peer::start();
        peer.ask(&dir.0, "pid", &Value::Null).await.unwrap();
        let theirs: Vec<_> = (0..TASKS).map(|_| peer.ask(&dir.0, "contend", &json!({ "kind": kind, "rounds": rounds }))).collect();
        let ours: Vec<_> = (0..TASKS).map(|_| tokio::task::spawn_local(contend(dir.0.clone(), kind, rounds))).collect();
        // The first failure ends the test: its lock may still be held.
        let ours = futures_util::future::try_join_all(ours.into_iter().map(async |task| task.await.unwrap().map_err(|error| error.message().to_owned())));
        futures_util::future::try_join(ours, futures_util::future::try_join_all(theirs)).await.unwrap();
        assert_eq!(text_of(join(&dir.0, "count")), (2 * TASKS * rounds).to_string(), "an update was lost");
        let order = text_of(join(&dir.0, "order"));
        let order: Vec<&str> = order.lines().collect();
        let turns = order.windows(2).filter(|pair| pair[0] != pair[1]).count();
        assert!(turns >= 6, "both sides must have competed, but there were only {turns} changes");
        assert!(!Path::new(&join(&dir.0, "inside")).exists() && !Path::new(&join(&dir.0, "instance.lock.json")).exists());
        let target = match kind {
            "mutex" => join(&dir.0, "target.json"),
            "turn" => resolve_bridge_turn_lock_path(&format!("interop:{}", dir.0)),
            _ => join(&dir.0, "instance.lock.json.acquire"),
        };
        assert!(!Path::new(&format!("{target}.mutex.lock")).exists(), "nothing of the lock may stay behind");
    });
}

#[test]
fn file_mutex_excludes_the_other_side() {
    both_contend("mutex", 40);
}

#[test]
fn turn_lock_excludes_the_other_side() {
    both_contend("turn", 25);
}

#[test]
fn instance_lock_excludes_the_other_side() {
    both_contend("instance", 20);
}

const HOLDER: &str = "TB_STATE_INTEROP_HOLDER";

/// What an owner leaves unfinished: a delivery and a job that runs once.
fn unfinished() -> [(&'static str, Value); 3] {
    [
        ("delivery.record", json!({ "channel": "telegram", "chatId": "1", "content": "owed" })),
        ("cron.add", json!({ "chatId": 1, "userId": 1, "cronExpr": "0 0 1 1 *", "prompt": "once", "runOnce": true })),
        ("cron.claim", json!(0)),
    ]
}

/// Not a test by itself: [`a_killed_owner_is_replaced_by_the_other_side`] runs
/// it in a process of its own, takes both locks there and kills it.
#[test]
fn holder_process() {
    let Ok(dir) = std::env::var(HOLDER) else { return };
    local(async {
        let lock = acquire_instance_lock(&dir).await.unwrap();
        for (name, input) in unfinished() {
            step(&dir, name, &input).await.unwrap();
        }
        let ready = join(&dir, "ready");
        let held = with_file_mutex(
            &join(&dir, "target.json"),
            move || async move {
                std::fs::write(ready, "").unwrap();
                std::future::pending::<Res<()>>().await
            },
            FileMutexOptions::default(),
        );
        held.await.unwrap();
        drop(lock);
    });
}

struct Holder(Child);
impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn hold(dir: &str) -> Holder {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "holder_process"]).env(HOLDER, dir).stdout(Stdio::null());
    let holder = Holder(child.spawn().unwrap());
    while !Path::new(&join(dir, "ready")).exists() {
        tb_js::time::sleep(10).await;
    }
    holder
}

/// The same as step `try` of the other side.
async fn attempt(dir: &str) -> Value {
    let lock = match acquire_instance_lock(dir).await {
        Ok(lock) => {
            lock.release().await.unwrap();
            json!({ "recoveredStale": lock.recovered_stale })
        }
        Err(error) => error.message().into(),
    };
    let options = FileMutexOptions { wait_timeout_ms: Some(400.0), ..FileMutexOptions::default() };
    let mutex = with_file_mutex(&join(dir, "target.json"), || async { Ok("entered".to_owned()) }, options).await;
    let mutex = mutex.unwrap_or_else(|error| tb_js::re!(r"waited \d+ms").replace(&format!("{}: {}", error.name(), error.message()), "waited"));
    json!({ "lock": lock, "mutex": mutex })
}

#[test]
fn a_killed_owner_is_replaced_by_the_other_side() {
    local(async {
        let recovered = json!({ "lock": { "recoveredStale": true }, "mutex": "entered" });
        let seen = |dir: &Temp| serde_json::from_str::<Value>(&text_of(resolve_instance_lock_path(&dir.0))).unwrap();
        let peer = Peer::start();

        // A living Rust owner, seen by both sides, then killed.
        let ours = Temp::new("rust-owner");
        let holder = hold(&ours.0).await;
        let refused = peer.ask(&ours.0, "try", &Value::Null).await.unwrap();
        assert_eq!(refused["lock"], format!("Instance lock already held by pid {}", holder.0.id()));
        assert!(refused["mutex"].as_str().unwrap().starts_with("FileMutexTimeoutError: file_mutex_wait_timeout: waited; pid="), "{refused}");
        assert_eq!(attempt(&ours.0).await, refused);
        let our_record = seen(&ours);
        let (sweep, recover) = (Value::Null, Value::Null);
        assert_eq!(peer.ask(&ours.0, "delivery.sweep", &sweep).await.unwrap(), json!([]), "a living owner keeps its rows");
        assert_eq!(peer.ask(&ours.0, "cron.recover", &recover).await.unwrap(), json!([]));
        drop(holder);
        let started = Instant::now();
        assert_eq!(peer.ask(&ours.0, "try", &Value::Null).await.unwrap(), recovered);
        assert!(started.elapsed() < Duration::from_secs(5));
        let claimed = peer.ask(&ours.0, "delivery.sweep", &sweep).await.unwrap();
        assert_eq!(
            (&claimed[0]["content"], &claimed[0]["attempts"], &claimed[0]["needsMarker"], claimed.as_array().unwrap().len()),
            (&json!("owed"), &json!(1), &json!(false), 1)
        );
        assert_eq!(step(&ours.0, "delivery.sweep", &sweep).await.unwrap(), json!([]));
        let marked = peer.ask(&ours.0, "cron.recover", &recover).await.unwrap();
        assert_eq!(marked[0]["runOnceExecution"]["status"], "unknown", "{marked}");

        // The same the other way round.
        let theirs = Temp::new("typescript-owner");
        let owner = Peer::start();
        let held = owner.ask(&theirs.0, "hold", &Value::Null).await.unwrap();
        assert_eq!(seen(&theirs), held["record"]);
        let refused = attempt(&theirs.0).await;
        assert_eq!(refused["lock"], format!("Instance lock already held by pid {}", held["pid"]));
        assert_eq!(peer.ask(&theirs.0, "try", &Value::Null).await.unwrap(), refused);
        for (name, input) in unfinished() {
            owner.ask(&theirs.0, name, &input).await.unwrap();
        }
        assert_eq!(step(&theirs.0, "delivery.sweep", &sweep).await.unwrap(), json!([]));
        assert_eq!(step(&theirs.0, "cron.recover", &recover).await.unwrap(), json!([]));
        assert!(owner.ask(&theirs.0, "die", &Value::Null).await.is_err());
        let started = Instant::now();
        assert_eq!(attempt(&theirs.0).await, recovered);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(neutral(&canonical(&step(&theirs.0, "delivery.sweep", &sweep).await.unwrap()), ""), neutral(&canonical(&claimed), ""));
        assert_eq!(peer.ask(&theirs.0, "delivery.sweep", &sweep).await.unwrap(), json!([]));
        let ours = step(&theirs.0, "cron.recover", &recover).await.unwrap();
        assert_eq!(neutral(&canonical(&ours), ""), neutral(&canonical(&marked), ""));

        let shape = |record: &Value| record.as_object().unwrap().iter().map(|(key, value)| (key.clone(), value.is_string())).collect::<Vec<_>>();
        assert_eq!(shape(&our_record), shape(&held["record"]));
        assert_eq!(our_record["bootId"], held["record"]["bootId"]);
    });
}

#[test]
fn processes_have_the_same_identity_on_both_sides() {
    local(async {
        let peer = Peer::start();
        let other = peer.ask("", "pid", &Value::Null).await.unwrap().as_i64().unwrap();
        let parent = i64::from(peer.child.id());
        for pid in [other, parent, i64::from(std::process::id()), 1, 999_999_999] {
            let epoch = read_process_epoch(pid).await;
            let ours = tb_js::obj! { "bootId" ?: epoch.boot_id, "processBirth" ?: epoch.process_birth, "machineId" ?: epoch.machine_id };
            assert_eq!(peer.ask("", "epoch", &pid.into()).await.unwrap(), ours, "pid {pid}");
        }
        let dir = Temp::new("names");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir.0, join(&dir.0, "link")).unwrap();
        for (session, scope) in [
            ("session.json", json!({ "chatId": 7 })),
            ("link/session.json", json!({ "chatId": -100, "messageThreadId": 5 })),
            ("missing/deep/../session.json", json!({ "chatId": 7, "conversationKey": "lark:gw_1:\"é\"" })),
        ] {
            let namespace = session_lock_namespace(&join(&dir.0, session)).await.unwrap();
            let id = |namespace| {
                bridge_conversation_lock_id(scope["chatId"].as_i64().unwrap(), scope["messageThreadId"].as_i64(), scope["conversationKey"].as_str(), namespace)
            };
            let ours = json!([namespace, id(Some(&namespace)), id(None), resolve_bridge_turn_lock_path(&id(Some(&namespace)))]);
            assert_eq!(peer.ask(&dir.0, "turn.names", &json!({ "session": session, "scope": scope })).await.unwrap(), ours);
        }
    });
}

struct Native;

#[async_trait(?Send)]
impl EngineAdapter for Native {
    fn supports(&self, method: Method) -> bool {
        matches!(method, Method::GetHistoryState | Method::ForkHistory | Method::RewindHistory)
    }
    async fn create_session(&self, _: i64) -> Res<String> {
        unreachable!()
    }
    async fn send_user_message(&self, _: &str, _: UserMessageInput) -> Res<AdapterResponse> {
        unreachable!()
    }
    async fn get_history_state(&self, _: &str, _: HistoryStateInput) -> Res<HistoryState> {
        Ok(HistoryState { fork: Some((true, true)), rewind: Some(true), head: Some("head-1".into()), blocked: None })
    }
    async fn fork_history(&self, _: &str, _: HistoryChange) -> Res<HistoryResult> {
        Ok(HistoryResult::Applied {
            session_id: "native-fork".into(),
            head: Some("fork-head".into()),
            boundary: HistoryBoundary::Whole,
            excluded_input_ids: None,
        })
    }
}

struct Sessions(SessionStore);

#[async_trait(?Send)]
impl HistorySessionManager for Sessions {
    async fn get_lock_namespace(&self) -> Res<Option<String>> {
        session_lock_namespace(self.0.file_path()).await.map(Some)
    }
    async fn get_history_binding(&self, scope: &ConversationHistoryScope) -> Res<Option<SessionHistoryBinding>> {
        self.0.inspect_history(&scope.conversation_key).await
    }
    async fn reserve_history(&self, scope: &ConversationHistoryScope, revision: &str, operation_id: &str) -> Res<SessionHistoryBinding> {
        self.0.reserve_history(&scope.conversation_key, revision, operation_id).await
    }
    async fn release_history(&self, scope: &ConversationHistoryScope, operation_id: &str) -> Res {
        self.0.release_history(&scope.conversation_key, operation_id).await
    }
    async fn finalize_history(&self, scope: &ConversationHistoryScope, input: SessionHistoryFinalization) -> Res<String> {
        self.0.finalize_history(&scope.conversation_key, input).await
    }
}

fn typed<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

fn value(value: impl serde::Serialize) -> Res<Value> {
    Ok(serde_json::to_value(value).unwrap())
}

fn boots(check: &RestartLoopCheck) -> Value {
    json!({ "tripped": check.tripped, "recentBoots": check.recent_boots })
}

/// The Rust half of every step in `interop_peer.ts`.
async fn step(dir: &str, name: &str, input: &Value) -> Res<Value> {
    let text = |key: &str| input[key].as_str().map(str::to_owned);
    let number = |key: &str| input[key].as_i64();
    let whole = || input.as_i64().unwrap();
    let sessions = SessionStore::new(&join(dir, "session.json"));
    let access = AccessStore::new(&join(dir, "access.json"));
    let cron = CronStore::new(dir, Some("Asia/Tokyo"));
    let workflows = FileWorkflowStore::new(dir);
    let job = async |at: &Value| cron.list().await.map(|jobs| jobs[at.as_u64().unwrap() as usize].clone());
    let history = || ConversationHistoryController::new(Rc::new(Sessions(sessions.clone())), Rc::new(Native));
    let scope = || ConversationHistoryScope {
        chat_id: input["scope"]["chatId"].as_i64().unwrap(),
        conversation_key: input["scope"]["conversationKey"].as_str().unwrap().into(),
        ..Default::default()
    };
    match name {
        "session.upsert" => value(sessions.upsert(typed(input)).await?),
        "session.remove" => value(sessions.remove_by_conversation_key(input.as_str().unwrap()).await?),
        "session.clear" => value(sessions.clear_all().await?),
        "history.begin" => {
            let revision = history().get(&scope(), false).await?.revision;
            let operation = ConversationHistoryApply {
                scope: scope(),
                operation_id: text("operationId").unwrap(),
                expected_revision: revision.clone().unwrap_or_default(),
                action: HistoryAction::of(&input["action"]).unwrap(),
                native_anchor: None,
            };
            let result = history().apply(&operation).await;
            std::fs::write(join(dir, "operation"), json!({ "revision": revision, "result": result }).to_string()).unwrap();
            value(result)
        }
        "history.finish" => {
            let operation: Value = serde_json::from_str(&text_of(join(dir, "operation"))).unwrap();
            let end = ConversationHistoryFinalize {
                scope: scope(),
                operation_id: text("operationId").unwrap(),
                expected_revision: operation["revision"].as_str().unwrap().into(),
                action: HistoryAction::of(&input["action"]).unwrap(),
                result: typed::<HistoryNativeResult>(&operation["result"]),
                destination: Some(HistoryDestination {
                    chat_id: input["destination"]["chatId"].as_i64().unwrap(),
                    conversation_key: input["destination"]["conversationKey"].as_str().unwrap().into(),
                }),
            };
            history().finalize(&end).await?;
            // A repeated answer after a lost reply must be recognised as the same one.
            history().finalize(&end).await?;
            Ok(Value::Null)
        }
        "usage.record" => {
            let (store, turn, now) = (UsageStore::new(dir), &input["turn"], number("now").unwrap());
            let count = |key: &str| turn[key].as_f64();
            match turn {
                Value::Null => store.record_unmetered_at(now).await?,
                _ => {
                    store
                        .record_at(
                            TurnUsage {
                                input_tokens: count("inputTokens").unwrap(),
                                output_tokens: count("outputTokens").unwrap(),
                                cached_tokens: count("cachedTokens"),
                                cost_usd: count("costUsd"),
                                estimated_cost_usd: count("estimatedCostUsd"),
                                estimate_rates_date: turn["estimateRatesDate"].as_str().map(|_| "2026-12-24"),
                                unpriced: turn["unpriced"] == true,
                            },
                            now,
                        )
                        .await?
                }
            }
            Ok(Value::Null)
        }
        "access.policy" => value(access.set_policy(AccessPolicy::from_name(input.as_str().unwrap()).unwrap()).await?),
        "access.multi" => value(access.set_multi_chat(input.as_bool().unwrap()).await?),
        "access.allow" => {
            access.allow_chat(number("chat").unwrap()).await?;
            value(access.allow_user(number("user").unwrap()).await?)
        }
        "access.revoke" => value(access.revoke_chat(whole()).await?),
        "access.issue" => value(access.issue_pairing_code(number("user").unwrap(), number("chat").unwrap(), number("now").unwrap()).await?),
        "access.redeem" => {
            let code = access.load().await?.pending_pairs.last().unwrap().code.clone();
            value(access.redeem_pairing_code(&code, whole()).await?)
        }
        "cron.add" => {
            let input = CronJobInput {
                chat_id: number("chatId").unwrap(),
                user_id: number("userId").unwrap(),
                message_thread_id: number("messageThreadId"),
                conversation_key: text("conversationKey"),
                channel: input.get("channel").map(typed),
                cron_expr: text("cronExpr").unwrap(),
                timezone: text("timezone"),
                prompt: text("prompt").unwrap(),
                description: text("description"),
                run_once: input["runOnce"].as_bool(),
                target_at: text("targetAt"),
                session_mode: input.get("sessionMode").map(typed),
                locale: text("locale"),
                max_failures: number("maxFailures"),
                ..Default::default()
            };
            value(cron.add(input).await?)
        }
        "cron.toggle" => value(cron.toggle_enabled(&job(input).await?.id).await?),
        "cron.update" => {
            let patch = &input["patch"];
            let patch =
                CronJobUpdate { prompt: patch["prompt"].as_str().map(str::to_owned), description: patch.get("description").map(typed), ..Default::default() };
            value(cron.update(&job(&input["at"]).await?.id, patch, None).await?)
        }
        "cron.ran" => {
            let result = &input["result"];
            let result = CronRunResult {
                success: result["success"].as_bool().unwrap(),
                error: result["error"].as_str().map(str::to_owned),
                ran_at: result["ranAt"].as_str().unwrap().into(),
                ..Default::default()
            };
            value(cron.record_run(&job(&input["at"]).await?.id, result, None).await?)
        }
        "cron.claim" => {
            let job = job(input).await?;
            value(cron.claim_run_once(&job.id, &job.updated_at, RunOnceTrigger::Scheduled, None).await?)
        }
        "cron.recover" => value(cron.recover_run_once_executions().await?),
        "cron.remove" => value(cron.remove(&job(input).await?.id, None).await?),
        "delivery.record" => {
            let channel = if input["channel"] == "lark" { delivery::DeliveryChannel::Lark } else { delivery::DeliveryChannel::Telegram };
            let record = delivery::DeliveryObligationInput {
                channel,
                chat_id: text("chatId").unwrap(),
                conversation_key: text("conversationKey"),
                reply_to: text("replyTo"),
                reply_in_thread: input["replyInThread"].as_bool(),
                content: number("size").map_or_else(|| text("content").unwrap(), |size| "长".repeat(size as usize)),
                allow_large_content: input["allowLargeContent"] == true,
            };
            value(delivery::record_delivery_obligation(dir, record).await)
        }
        "delivery.mark" => {
            let rows = delivery::read_delivery_obligations(dir).await;
            let (id, error) = (rows[number("at").unwrap() as usize].id(), text("error"));
            match input["state"].as_str().unwrap() {
                "attempting" => delivery::mark_delivery_attempting(dir, id).await,
                "delivered" => delivery::mark_delivery_delivered(dir, id).await,
                "failed" => delivery::mark_delivery_failed(dir, id, error.as_deref()).await,
                _ => delivery::mark_delivery_abandoned(dir, id, error.as_deref()).await,
            }
            Ok(Value::Null)
        }
        "delivery.sweep" => {
            let claimed = delivery::sweep_recoverable_deliveries(dir, delivery::SweepOptions::default()).await;
            let rows = delivery::read_delivery_obligations(dir).await;
            assert!(claimed.iter().all(|claim| rows.iter().any(|row| row.id() == claim.row.id() && row.owner_pid() == f64::from(std::process::id()))));
            let row = |claim: &delivery::RecoverableDelivery| {
                let row = &claim.row;
                json!({
                    "id": row.id(), "channel": row.channel(), "chatId": row.chat_id(), "content": row.content(), "state": row.state(), "attempts": row.attempts(),
                    "createdAt": row.created_at(), "updatedAt": row.updated_at(), "ownerPid": row.owner_pid(), "needsMarker": claim.needs_marker,
                })
            };
            Ok(claimed.iter().map(row).collect())
        }
        "workflow.append" => value(workflows.append(typed(input)).await?),
        "workflow.settle" => {
            let outcome = match input["outcome"].as_str().unwrap() {
                "delivered" => FileWorkflowOutcome::Delivered,
                "failed" => FileWorkflowOutcome::Failed,
                _ => FileWorkflowOutcome::NotStarted,
            };
            value(workflows.settle_processing(input["id"].as_str().unwrap(), outcome).await?)
        }
        "workflow.continue" => {
            value(workflows.begin_archive_continuation(ArchiveTarget { chat_id: whole(), upload_id: None, summary_message_id: None }).await?)
        }
        "workflow.fail" => value(workflows.fail_interrupted_processing("Workflow failed after service restart.").await?),
        "timeline.append" => value(append_timeline_event(dir, typed(input)).await?),
        "audit.append" => value(append_audit_event(dir, typed(input)).await?),
        "lifecycle.append" => {
            let mut event = ServiceLifecycleEvent::new(ServiceLifecycleEventType::ServiceFatal, text("instanceName").unwrap());
            event.success = Some(input["outcome"] == "success");
            event.detail = text("detail");
            event.metadata = input["metadata"].as_object().cloned();
            append_service_lifecycle_event_sync(dir, &event);
            Ok(Value::Null)
        }
        "boots.record" => Ok(boots(&record_unclean_boot_and_check(dir, RestartLoopOptions { now: Some(whole()), ..Default::default() }).await)),
        "boots.clear" => {
            clear_restart_loop_state(dir).await;
            Ok(Value::Null)
        }
        "read" => {
            let deliveries = delivery::read_delivery_obligations(dir).await;
            let mut bodies = Vec::new();
            for row in &deliveries {
                bodies.push(delivery::read_delivery_obligation_content(dir, row).await?);
            }
            let rows: Value = serde_json::from_str(
                &Some(text_of(delivery::resolve_delivery_obligations_path(dir))).filter(|text| !text.is_empty()).unwrap_or_else(|| "null".into()),
            )
            .unwrap();
            let rows = rows.as_array().or_else(|| rows.as_object().and_then(|rows| rows.values().find_map(Value::as_array))).cloned().unwrap_or_default();
            assert_eq!(deliveries.iter().map(|row| row.id()).collect::<Vec<_>>(), rows.iter().map(|row| row["id"].as_str().unwrap()).collect::<Vec<_>>());
            Ok(json!({
                "sessions": sessions.load().await?, "usage": UsageStore::new(dir).load().await?, "access": access.load().await?, "cron": cron.list().await?,
                "workflows": workflows.load().await?, "deliveries": rows, "bodies": bodies,
                "timeline": parse_timeline_events(&text_of(resolve_timeline_log_path(dir))), "audit": parse_audit_events(&text_of(resolve_audit_log_path(dir))),
                "boots": boots(&is_restart_loop_tripped(dir, RestartLoopOptions { now: Some(1_700_000_000_500), ..Default::default() }).await),
            }))
        }
        name => panic!("unknown step {name}"),
    }
}

/// JSON text with sorted keys and numbers as JavaScript writes them.
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                Value::Object(map.iter().map(|(key, value)| (key.clone(), sorted(value))).collect::<BTreeMap<_, _>>().into_iter().collect::<Map<_, _>>())
            }
            Value::Array(list) => Value::Array(list.iter().map(sorted).collect()),
            value => value.clone(),
        }
    }
    tb_js::json::stringify(&sorted(value))
}

/// Replaces what must differ between two runs: the clock, random ids, pids.
fn neutral(text: &str, dir: &str) -> String {
    let mut text = if dir.is_empty() { text.to_owned() } else { text.replace(dir, "<dir>") };
    for (pattern, with) in [
        (r#"20(?:2[6-9]|[3-9]\d)-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z"#, "<now>"),
        (r#"\b(?:179\d|18\d\d)\d{9}\b"#, "<now ms>"),
        (r#"("(?:ownerPid|pid|ppid)": ?)\d+"#, "$1<pid>"),
        (r#"("processBirth": ?)"[^"]+""#, "$1<birth>"),
        (r#"("code": ?)"[^"]+""#, "$1<code>"),
        (r#"("id": ?)"[0-9a-f]{8}""#, "$1<cron id>"),
    ] {
        text = tb_js::Regex::new(pattern, "").replace_all(&text, with);
    }
    // The same id twice stays the same id.
    let mut ids: Vec<String> = Vec::new();
    for found in tb_js::re!("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}").find_iter(&text) {
        if !ids.iter().any(|id| id == found.at(0)) {
            ids.push(found.at(0).to_owned());
        }
    }
    for (at, id) in ids.iter().enumerate() {
        text = text.replace(id, &format!("<uuid {at}>"));
    }
    text
}

/// Every file with its mode and text.
fn tree(dir: &str) -> Vec<(String, String)> {
    fn walk(at: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            files.push(path.clone());
            if path.is_dir() {
                walk(&path, files);
            }
        }
    }
    let mut files = Vec::new();
    walk(Path::new(dir), &mut files);
    files.sort();
    files.retain(|file| file.file_name().is_some_and(|name| name != "operation"));
    let mode = |file: &Path| {
        #[cfg(unix)]
        return std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(file).unwrap().permissions()) & 0o777;
        #[cfg(not(unix))]
        return if file.is_dir() { 1 } else { 0 };
    };
    files
        .iter()
        .map(|file| {
            (
                format!("{} {:o}", file.strip_prefix(dir).unwrap().display(), mode(file)),
                if file.is_dir() { String::new() } else { neutral(&text_of(file), dir) },
            )
        })
        .collect()
}

fn script() -> Vec<(&'static str, Value)> {
    let at = |ms: i64| 1_700_000_000_000 + ms;
    let old = "2024-05-06T07:08:09.123Z";
    let fork = json!({ "kind": "fork", "scope": "whole" });
    let source = json!({ "chatId": 7, "conversationKey": "lark:gw_7" });
    let upload = |id: &str, kind: &str, status: &str| {
        json!({
            "uploadId": id, "chatId": 7, "userId": 8, "kind": kind, "status": status, "sourceFiles": ["/tmp/a b.zip"], "derivedFiles": [], "summary": "Résumé\n\"q\" \u{2028}",
            "extractedPath": "/tmp/x", "createdAt": old, "updatedAt": old,
        })
    };
    vec![
        ("session.upsert", json!({ "telegramChatId": 1, "codexSessionId": "native-1", "status": "idle", "updatedAt": old })),
        (
            "session.upsert",
            json!({ "telegramChatId": -100_123, "telegramThreadId": 5, "codexSessionId": "native-5", "status": "running", "updatedAt": old, "resume": null }),
        ),
        (
            "session.upsert",
            json!({ "telegramChatId": 7, "conversationKey": "lark:gw_7", "codexSessionId": "native-7", "status": "idle", "updatedAt": old, "resume": { "sessionId": "native-7", "dirName": "work é", "workspacePath": "/tmp/work é" } }),
        ),
        ("history.begin", json!({ "scope": source, "operationId": "op-1", "action": fork })),
        // Refused by both sides until the operation is settled.
        ("session.upsert", json!({ "telegramChatId": 7, "conversationKey": "lark:gw_7", "codexSessionId": "other", "status": "idle", "updatedAt": old })),
        ("session.clear", Value::Null),
        (
            "history.finish",
            json!({ "scope": source, "operationId": "op-1", "action": fork, "destination": { "conversationId": "c-8", "chatId": 8, "conversationKey": "lark:gw_8" } }),
        ),
        ("session.upsert", json!({ "telegramChatId": 1, "codexSessionId": "native-1b", "status": "idle", "updatedAt": old })),
        ("session.remove", json!("chat:-100123:topic:5")),
        ("usage.record", json!({ "turn": { "inputTokens": 1200, "outputTokens": 34, "cachedTokens": 1000, "costUsd": 0.1 }, "now": at(0) })),
        ("usage.record", json!({ "turn": { "inputTokens": 3, "outputTokens": 4, "costUsd": 0.2 }, "now": at(1) })),
        ("usage.record", json!({ "turn": { "inputTokens": 7, "outputTokens": 1, "estimatedCostUsd": 0.1, "estimateRatesDate": "2026-12-24" }, "now": at(1) })),
        (
            "usage.record",
            json!({ "turn": { "inputTokens": 8, "outputTokens": 1, "estimatedCostUsd": 0.2, "estimateRatesDate": "2026-12-24", "unpriced": true }, "now": at(1) }),
        ),
        ("usage.record", json!({ "turn": null, "now": at(2) })),
        ("usage.record", json!({ "turn": { "inputTokens": 5, "outputTokens": 6 }, "now": at(86_400_000 * 40) })),
        ("access.issue", json!({ "user": 5, "chat": 5, "now": at(0) })),
        ("access.redeem", json!(at(1000))),
        ("access.multi", json!(true)),
        ("access.allow", json!({ "chat": -100_123, "user": 9 })),
        ("access.policy", json!("allowlist")),
        ("access.issue", json!({ "user": 6, "chat": 6, "now": at(2000) })),
        ("access.revoke", json!(-100_123)),
        (
            "cron.add",
            json!({ "chatId": 7, "userId": 8, "cronExpr": "0 9 * * *", "prompt": "早上好 \"x\"", "description": "d", "channel": "lark", "conversationKey": "lark:gw_7", "locale": "zh", "sessionMode": "reuse", "maxFailures": 2 }),
        ),
        ("cron.add", json!({ "chatId": 1, "userId": 1, "messageThreadId": 4, "cronExpr": "*/5 * * * *", "prompt": "p", "timezone": "europe/paris" })),
        ("cron.add", json!({ "chatId": 1, "userId": 1, "cronExpr": "0 0 1 1 *", "prompt": "once", "runOnce": true, "targetAt": "2030-01-01T00:00:00.000Z" })),
        ("cron.add", json!({ "chatId": 1, "userId": 1, "cronExpr": "0 0 1 1 *", "prompt": "" })),
        ("cron.update", json!({ "at": 0, "patch": { "prompt": "new", "description": null } })),
        ("cron.ran", json!({ "at": 0, "result": { "success": false, "error": "first", "ranAt": old } })),
        ("cron.ran", json!({ "at": 0, "result": { "success": false, "error": "second", "ranAt": old } })),
        ("cron.ran", json!({ "at": 1, "result": { "success": true, "ranAt": old } })),
        ("cron.toggle", json!(0)),
        ("cron.claim", json!(2)),
        ("cron.recover", Value::Null),
        ("cron.toggle", json!(1)),
        ("cron.remove", json!(1)),
        ("delivery.record", json!({ "channel": "telegram", "chatId": "1", "content": "你好\n" })),
        (
            "delivery.record",
            json!({ "channel": "lark", "chatId": "gw_7", "conversationKey": "lark:gw_7", "replyTo": "m1", "replyInThread": false, "size": 70_000, "allowLargeContent": true }),
        ),
        ("delivery.record", json!({ "channel": "lark", "chatId": "oc_7", "size": 70_000 })),
        ("delivery.mark", json!({ "at": 0, "state": "attempting" })),
        ("delivery.mark", json!({ "at": 1, "state": "failed", "error": "e".repeat(600) })),
        ("delivery.mark", json!({ "at": 0, "state": "delivered" })),
        ("workflow.append", upload("u1", "archive", "awaiting_continue")),
        ("workflow.append", upload("u2", "document", "processing")),
        ("workflow.continue", json!(7)),
        ("workflow.settle", json!({ "id": "u1", "outcome": "delivered" })),
        ("workflow.fail", Value::Null),
        (
            "timeline.append",
            json!({ "type": "turn.completed", "channel": "lark", "chatId": 7, "outcome": "error", "detail": "token=abc failed", "metadata": { "api_key": "k", "n": 1.5 } }),
        ),
        ("timeline.append", json!({ "type": "input.received", "timestamp": old })),
        ("audit.append", json!({ "type": "update.handle", "chatId": 7, "userId": 8, "outcome": "success", "metadata": { "z": [{}], "a": null } })),
        ("audit.append", json!({ "type": "" })),
        (
            "lifecycle.append",
            json!({ "type": "service.fatal", "instanceName": "bot", "outcome": "error", "detail": "Authorization: Bearer abc", "metadata": { "password": "p" } }),
        ),
        ("boots.record", json!(at(0))),
        ("boots.record", json!(at(100))),
        ("boots.record", json!(at(200))),
        ("boots.clear", Value::Null),
        ("boots.record", json!(at(300))),
    ]
}

#[test]
fn both_sides_leave_and_read_the_same_files() {
    local(async {
        let peer = Peer::start();
        let script = script();
        let mut runs = Vec::new();
        for (who, rust) in [("TypeScript alone", [false, false]), ("Rust alone", [true, true]), ("Rust second", [false, true]), ("Rust first", [true, false])] {
            let dir = Temp::new("files");
            let mut answers = Vec::new();
            for (at, (name, input)) in script.iter().enumerate() {
                let answer = if rust[at % 2] {
                    step(&dir.0, name, input).await.map_err(|error| format!("{}: {}", error.name(), error.message()))
                } else {
                    peer.ask(&dir.0, name, input).await
                };
                answers.push(match answer {
                    Ok(value) => format!("{name}: {}", neutral(&canonical(&value), &dir.0)),
                    Err(error) => format!("{name}: ! {}", neutral(&error, &dir.0)),
                });
                let theirs = peer.ask(&dir.0, "read", &Value::Null).await.unwrap();
                let ours = step(&dir.0, "read", &Value::Null).await.unwrap();
                for (key, ours) in ours.as_object().unwrap() {
                    assert_eq!(canonical(ours), canonical(&theirs[key]), "{who}: {key} after step {at}, {name}");
                }
            }
            runs.push((who, answers, tree(&dir.0)));
        }
        let (_, answers, files) = &runs[0];
        assert!(files.len() >= 11, "{files:#?}");
        assert_eq!(
            answers.iter().filter(|answer| answer.contains(": ! ")).map(|answer| answer.split_whitespace().next().unwrap()).collect::<Vec<_>>(),
            ["session.upsert:", "session.clear:", "cron.add:"]
        );
        for (who, other_answers, other_files) in &runs[1..] {
            for (ours, theirs) in other_answers.iter().zip(answers) {
                assert_eq!(ours, theirs, "{who}");
            }
            assert_eq!(other_files.iter().map(|file| &file.0).collect::<Vec<_>>(), files.iter().map(|file| &file.0).collect::<Vec<_>>(), "{who}");
            for (ours, theirs) in other_files.iter().zip(files) {
                assert_eq!(ours.1, theirs.1, "{who}: {}", ours.0);
            }
        }
    });
}

#[test]
fn usage_survives_missing_primary_between_workers() {
    local(async {
        let peer = Peer::start();
        for rust_first in [true, false] {
            let dir = Temp::new("usage");
            let main = Path::new(&dir.0).join("usage.json");
            let backup = Path::new(&dir.0).join("usage.last-good.json");
            for (rust, cost, date) in [(rust_first, 12.0, "2026-11-30T23:59:59Z"), (!rust_first, 0.25, "2026-12-01T00:00:01Z")] {
                let input =
                    json!({ "turn": { "inputTokens": 5, "outputTokens": 1, "cachedTokens": 2, "costUsd": cost }, "now": tb_js::time::parse(date).unwrap() });
                if rust {
                    step(&dir.0, "usage.record", &input).await.unwrap();
                } else {
                    peer.ask(&dir.0, "usage.record", &input).await.unwrap();
                }
                assert_eq!(std::fs::read(&main).unwrap(), std::fs::read(&backup).unwrap());
                std::fs::remove_file(&main).unwrap();
                // The compatibility peer only reads intact ledgers. Rust owns
                // recovery, including when the other writer left the snapshot.
                if rust && rust_first {
                    let loaded = UsageStore::new(&dir.0).load().await.unwrap();
                    assert_eq!(loaded.totals.total_cost_usd, 12.0);
                    assert_eq!(std::fs::read(&main).unwrap(), std::fs::read(&backup).unwrap());
                }
            }
            let ours = serde_json::to_value(UsageStore::new(&dir.0).load().await.unwrap()).unwrap();
            assert_eq!(std::fs::read(&main).unwrap(), std::fs::read(&backup).unwrap());
            let theirs = peer.ask(&dir.0, "read", &Value::Null).await.unwrap();
            assert_eq!(canonical(&ours), canonical(&theirs["usage"]));
            assert_eq!((ours["totalCostUsd"].as_f64(), ours["requestCount"].as_f64(), ours["totalCachedTokens"].as_f64()), (Some(12.25), Some(2.0), Some(4.0)));
            assert_eq!(ours["monthly"]["2026-11"]["totalCostUsd"].as_f64(), Some(12.0));
            assert_eq!(ours["daily"]["2026-12-01"]["totalCostUsd"].as_f64(), Some(0.25));
        }
    });
}

//! `tests/antigravity-side.test.ts`: the test plays the native connection and
//! `agy conversations clean`.
#[path = "common/mod.rs"]
mod common;

use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use common::{run, settle};
use tb_engine_antigravity::antigravity_side::*;
use tb_engine_api::{AdapterResponse, AdapterUsage, SideMessage, SideSession};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, json};

const SOURCE: &str = "0ec59b46-0b2d-4694-ac87-77ed851033bc";
const CHILD: &str = "83d48953-7506-4b3c-a362-1356f63771a6";
const OLD: &str = "13c4530a-b9a7-447e-8911-8cd4728e1960";
const WORKSPACE: &str = "/work";

struct Scenario {
    fork: String,
    resume: String,
    preview: String,
    busy: bool,
    other_folder: bool,
    after_fork: RefCell<Option<Box<dyn FnOnce()>>>,
    calls: RefCell<Vec<(String, String)>>,
    cleaned: RefCell<Vec<Vec<String>>>,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            fork: CHILD.to_owned(),
            resume: CHILD.to_owned(),
            preview: format!("Matched 1 conversation(s) to delete (128 KB on disk):\n  {CHILD} 128 KB test\n"),
            busy: false,
            other_folder: false,
            after_fork: RefCell::default(),
            calls: RefCell::default(),
            cleaned: RefCell::default(),
        }
    }
}

struct Host(Rc<Scenario>);

struct Native {
    scenario: Rc<Scenario>,
    signal: AbortSignal,
    update: Option<SideUpdate>,
}

impl Native {
    fn emit(&self, session_id: &str, text: &str) {
        if let Some(update) = &self.update {
            update(&json!({ "sessionId": session_id, "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } } }));
        }
    }
}

#[async_trait(?Send)]
impl SideNative for Native {
    async fn call(&self, method: &'static str, params: Value, unlimited: bool) -> Res<Value> {
        assert_eq!(unlimited, method == "session/prompt");
        let session = params.str_prop("sessionId").unwrap_or_default().to_owned();
        match method {
            "session/list" if params.str_prop("cursor").is_some() => return Ok(json!({ "sessions": [{ "sessionId": OLD, "cwd": "another" }] })),
            "session/list" => return Ok(json!({ "sessions": [{ "sessionId": SOURCE, "cwd": WORKSPACE }], "nextCursor": "second" })),
            "session/fork" => {
                assert_eq!(session, SOURCE);
                if let Some(after) = self.scenario.after_fork.take() {
                    after();
                }
                return Ok(json!({ "sessionId": self.scenario.fork }));
            }
            _ => assert_eq!(session, CHILD),
        }
        match method {
            "session/resume" => {
                self.emit(CHILD, "replay");
                Ok(json!({ "sessionId": self.scenario.resume, "configOptions": [{ "id": "model", "currentValue": "gemini-4-neon", "options": [] }] }))
            }
            "session/set_mode" => {
                assert_eq!(params["modeId"], "plan");
                Ok(json!({}))
            }
            "session/prompt" => {
                self.scenario.calls.borrow_mut().push(("prompt".to_owned(), session));
                self.emit(SOURCE, "parent");
                self.emit(CHILD, "one");
                self.emit(CHILD, "two");
                if self.scenario.busy {
                    let stopped = tb_js::Deferred::<()>::new();
                    let told = stopped.clone();
                    let _listener = self.signal.on_abort(move |_| _ = told.resolve(()));
                    let _ = stopped.promise().await;
                    return Err(JsError::new("cancelled"));
                }
                Ok(json!({ "stopReason": "end_turn" }))
            }
            other => panic!("unexpected method {other}"),
        }
    }

    fn notify(&self, method: &'static str, params: Value) {
        self.scenario.calls.borrow_mut().push((method.to_owned(), params["sessionId"].as_str().unwrap().to_owned()));
    }

    fn opened(&self, _session_id: &str) {}
}

impl SideHost for Host {
    fn connect(&self, signal: AbortSignal, run: SideRun, update: Option<SideUpdate>) -> Promise<()> {
        Promise::start(run(Rc::new(Native { scenario: self.0.clone(), signal, update })))
    }

    fn same_workspace(&self, cwd: &str) -> LocalFuture<'static, bool> {
        let same = cwd == WORKSPACE && !self.0.other_folder;
        Box::pin(async move { same })
    }

    fn usage(&self, _result: &Value, config_options: Option<&Value>) -> Option<AdapterUsage> {
        assert_eq!(config_options.unwrap()[0]["currentValue"], "gemini-4-neon");
        Some(AdapterUsage { input_tokens: 12, output_tokens: 1, ..Default::default() })
    }

    fn clean(&self, args: &[&str]) -> Promise<String> {
        self.0.cleaned.borrow_mut().push(args.iter().map(|arg| (*arg).to_owned()).collect());
        Promise::resolved(if args[0] == "--help" { "clean [id...] --dry-run --yes".to_owned() } else { self.0.preview.clone() })
    }
}

async fn open(scenario: &Rc<Scenario>, open_signal: Option<AbortSignal>) -> Res<Rc<AgySide>> {
    let host = Rc::new(Host(scenario.clone()));
    open_agy_side(SideOptions { source: SOURCE.to_owned(), workspace: WORKSPACE.to_owned(), open_signal, host }).await
}

async fn ask(side: &Rc<AgySide>) -> Res<AdapterResponse> {
    side.send(SideMessage {
        text: "ask".to_owned(),
        attachments: Vec::new(),
        app_platform_tools: None,
        turn_instructions: None,
        on_engine_event: Rc::new(|_| Promise::resolved(())),
        abort_signal: AbortController::new().signal(),
    })
    .await
}

fn cleaned(scenario: &Scenario) -> Vec<String> {
    scenario.cleaned.borrow().iter().map(|args| args.join(" ")).collect()
}

fn message<T>(result: Res<T>) -> String {
    result.err().expect("an error").message().to_owned()
}

#[test]
fn resumes_just_the_fork_on_every_question_and_cleans_once() {
    run(async {
        let scenario = Rc::new(Scenario::default());
        let side = open(&scenario, None).await.unwrap();
        for _ in 0..2 {
            let answer = ask(&side).await.unwrap();
            assert_eq!(answer.usage.unwrap().input_tokens, 12);
            assert_eq!((answer.text.as_str(), answer.session_id.as_deref()), ("onetwo", Some(CHILD)));
        }
        let prompt = || ("prompt".to_owned(), CHILD.to_owned());
        assert_eq!(*scenario.calls.borrow(), [prompt(), prompt()]);
        let (first, second) = tokio::join!(side.dispose(), side.dispose());
        first.and(second).unwrap();
        assert_eq!(cleaned(&scenario), ["--help".to_owned(), format!("--dry-run {CHILD}"), format!("--yes {CHILD}")]);
        assert_eq!(message(ask(&side).await), "unsupported");
    });
}

#[test]
fn never_closes_or_deletes_a_recycled_or_invalid_fork() {
    for fork in [SOURCE, &SOURCE.to_uppercase(), OLD, "", "--yes", &CHILD[..12]] {
        run(async {
            let scenario = Rc::new(Scenario { fork: fork.to_owned(), ..Scenario::default() });
            assert_eq!(message(open(&scenario, None).await), "invalid side id", "{fork}");
            assert_eq!(cleaned(&scenario), ["--help"]);
        });
    }
}

#[test]
fn refuses_to_use_a_parent_in_another_folder() {
    run(async {
        let scenario = Rc::new(Scenario { other_folder: true, ..Scenario::default() });
        assert_eq!(message(open(&scenario, None).await), "no_main_session");
        assert_eq!(cleaned(&scenario), ["--help"]);
    });
}

#[test]
fn does_not_send_to_a_redirected_resume() {
    run(async {
        let scenario = Rc::new(Scenario { resume: SOURCE.to_owned(), ..Scenario::default() });
        let side = open(&scenario, None).await.unwrap();
        assert_eq!(message(ask(&side).await), "invalid side id");
        assert!(scenario.calls.borrow().is_empty());
        side.dispose().await.unwrap();
    });
}

#[test]
fn reclaims_a_late_fork_when_closing_during_setup() {
    run(async {
        let stop = AbortController::new();
        let (scenario, signal) = (Rc::new(Scenario::default()), stop.signal());
        *scenario.after_fork.borrow_mut() = Some(Box::new(move || stop.abort()));
        assert!(open(&scenario, Some(signal)).await.is_err());
        assert_eq!(cleaned(&scenario).last().unwrap(), &format!("--yes {CHILD}"));
    });
}

#[test]
fn never_deletes_an_unverified_match() {
    for preview in [String::new(), format!("Matched 2 conversation(s) to delete\n{CHILD}"), format!("Matched 1 conversation(s) to delete\n {SOURCE} {CHILD}")] {
        run(async {
            let scenario = Rc::new(Scenario { preview, ..Scenario::default() });
            let side = open(&scenario, None).await.unwrap();
            assert_eq!(message(side.dispose().await), "Unable to verify Antigravity side history");
            assert_eq!(cleaned(&scenario), ["--help".to_owned(), format!("--dry-run {CHILD}")]);
        });
    }
}

#[test]
fn cancels_the_child_alone_before_disposal() {
    run(async {
        let scenario = Rc::new(Scenario { busy: true, ..Scenario::default() });
        let side = open(&scenario, None).await.unwrap();
        let asked = side.clone();
        let running = Promise::start(async move { ask(&asked).await });
        settle().await;
        assert_eq!(scenario.calls.borrow().len(), 1);
        assert_eq!(message(ask(&side).await), "busy");
        side.dispose().await.unwrap();
        assert_eq!(message(running.await), "cancelled");
        assert_eq!(scenario.calls.borrow()[1], ("session/cancel".to_owned(), CHILD.to_owned()));
        assert_eq!(cleaned(&scenario).last().unwrap(), &format!("--yes {CHILD}"));
    });
}

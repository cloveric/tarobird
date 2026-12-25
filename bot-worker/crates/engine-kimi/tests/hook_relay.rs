//! From `tests/kimi-hook-relay.test.ts`; its parsing and plugin cases are
//! recorded results in `helpers.rs`.
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{TempDir, pass, post, run, until};
use tb_engine_kimi::kimi_hook_relay::{
    KIMI_HOOK_RELAY_TOKEN_ENV, KIMI_HOOK_RELAY_URL_ENV, KimiHook, KimiHookEvent, KimiHookRelayRuntime, OnKimiHookEvent, start_kimi_hook_relay,
};
use tb_js::{Deferred, Promise, json};

async fn start(home: &TempDir, on_event: OnKimiHookEvent) -> (Rc<dyn KimiHookRelayRuntime>, String, String) {
    static NODE: std::sync::Once = std::sync::Once::new();
    // SAFETY: every test comes here first and waits for this.
    NODE.call_once(|| unsafe { std::env::set_var("TAROBOT_NODE_EXECUTABLE", "node-is-not-started-here") });
    let runtime = start_kimi_hook_relay(&home.text(), on_event).await.unwrap();
    let env = runtime.env();
    let value = |name: &str| env.iter().find(|(key, _)| key == name).unwrap().1.clone();
    let (url, token) = (value(KIMI_HOOK_RELAY_URL_ENV), value(KIMI_HOOK_RELAY_TOKEN_ENV));
    (runtime, url, token)
}

fn task_started(task: &str) -> tb_js::Value {
    json!({ "hook_event_name": "TaskStarted", "session_id": "session-1", "task_id": task, "detached": true })
}

#[test]
fn authenticates_loopback_posts_and_serializes_accepted_hook_events() {
    run(async {
        let (home, received) = (TempDir::new(), Rc::new(RefCell::new(Vec::new())));
        let sink = received.clone();
        let on_event: OnKimiHookEvent = Rc::new(move |event: KimiHookEvent| {
            let sink = sink.clone();
            Box::pin(async move {
                match event.hook {
                    KimiHook::TaskStarted { task_id, .. } => {
                        pass(10).await;
                        sink.borrow_mut().push(format!("start:{task_id}"));
                    }
                    KimiHook::Notification { source_id, .. } => sink.borrow_mut().push(format!("done:{source_id}")),
                    _ => {}
                }
                Ok(())
            })
        });
        let (runtime, url, token) = start(&home, on_event).await;
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        assert_eq!(post(&url, None, &task_started("bash-1")).await, 403);
        assert_eq!(post(&url, Some("wrong"), &task_started("bash-1")).await, 403);
        assert_eq!(post(&url, Some(&token), &task_started("bash-1")).await, 202);
        let done = json!({
            "hook_event_name": "Notification", "session_id": "session-1", "notification_type": "task.completed", "source_kind": "background_task",
            "source_id": "bash-1"
        });
        assert_eq!(post(&url, Some(&token), &done).await, 202);
        runtime.drain_accepted_events().await.unwrap();
        assert_eq!(*received.borrow(), ["start:bash-1", "done:bash-1"]);
        runtime.close().await.unwrap();
    });
}

/// A receiver that waits until the test releases it, and whether it runs.
fn held() -> (OnKimiHookEvent, Deferred<()>, Rc<Cell<bool>>) {
    let (released, started) = (Deferred::<()>::new(), Rc::new(Cell::new(false)));
    let (wait, running) = (released.promise(), started.clone());
    let on_event: OnKimiHookEvent = Rc::new(move |_| {
        running.set(true);
        Box::pin(wait.clone())
    });
    (on_event, released, started)
}

#[test]
fn waits_for_accepted_hook_handlers_when_explicitly_drained() {
    run(async {
        let home = TempDir::new();
        let (on_event, released, _) = held();
        let (runtime, url, token) = start(&home, on_event).await;
        assert_eq!(post(&url, Some(&token), &task_started("bash-explicit-drain")).await, 202);
        assert!(runtime.pending_for_session("session-1").is_some());
        assert!(runtime.pending_for_session("other-session").is_none());
        let drained: Promise<()> = runtime.drain_accepted_events();
        pass(20).await;
        assert!(!drained.is_settled());
        released.resolve(());
        drained.await.unwrap();
        assert!(runtime.pending_for_session("session-1").is_none());
        runtime.close().await.unwrap();
    });
}

#[test]
fn waits_for_accepted_hook_handlers_before_close_resolves() {
    run(async {
        let home = TempDir::new();
        let (on_event, released, started) = held();
        let (runtime, url, token) = start(&home, on_event).await;
        assert_eq!(post(&url, Some(&token), &task_started("bash-drain")).await, 202);
        until(|| started.get()).await;
        let closed = runtime.close();
        pass(20).await;
        assert!(!closed.is_settled());
        released.resolve(());
        closed.await.unwrap();
    });
}

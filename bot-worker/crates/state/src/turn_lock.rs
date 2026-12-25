//! The lock one conversation turn holds, shared with every other process that
//! may drive the same engine session.
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;

use tb_js::hash::sha256_hex;
use tb_js::json::json;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, AbortSignal, JsError, Res, abort, path};

use crate::conversation_key::get_conversation_key;
use crate::file_mutex::{FileMutexOptions, FileMutexWaitEvent, WaitReason, with_file_mutex};

const TURN_LOCK_STALE_MS: i64 = 12 * 60 * 60 * 1000;
pub const TURN_LOCK_WAIT_NOTIFY_AFTER_MS: i64 = 10_000;

thread_local! {
    static ORDINARY_TURNS: RefCell<HashMap<String, usize>> = RefCell::default();
    static HISTORY_READERS: RefCell<HashMap<String, AbortController>> = RefCell::default();
}

pub(crate) fn history_busy() -> JsError {
    JsError::new("history_busy")
}

pub fn resolve_bridge_turn_lock_path(session_id: &str) -> String {
    path::join(&[&path::tmp(), "tarocub-turn-locks", &sha256_hex(session_id)])
}

/// The real path of the session file, also before it exists.
pub async fn session_lock_namespace(session_file: &str) -> Res<String> {
    match tb_js::fs::realpath(session_file).await {
        Ok(real) => return Ok(real),
        Err(error) if !error.has_code("ENOENT") => return Err(error),
        Err(_) => {}
    }
    let directory = path::dirname(session_file);
    let parent = match tb_js::fs::realpath(&directory).await {
        Ok(real) => real,
        Err(error) if error.has_code("ENOENT") => path::resolve(&[&directory]),
        Err(error) => return Err(error),
    };
    Ok(path::join(&[&parent, path::basename(session_file)]))
}

/// `namespace`: see `session_lock_namespace`.
pub fn bridge_conversation_lock_id(chat_id: i64, message_thread_id: Option<i64>, conversation_key: Option<&str>, namespace: Option<&str>) -> String {
    let logical = conversation_key.map_or_else(|| get_conversation_key(chat_id, message_thread_id), str::to_owned);
    match namespace.filter(|namespace| !namespace.is_empty()) {
        Some(namespace) => format!("conversation-scope:{}", tb_js::json::stringify(&json!([namespace, logical]))),
        None => format!("conversation-scope:{logical}"),
    }
}

#[derive(Clone, Debug)]
pub struct BridgeTurnLockWaitEvent {
    pub session_id: String,
    pub waited_ms: i64,
    pub reason: WaitReason,
    pub lock_path: String,
}

pub type OnTurnLockWait = Rc<dyn Fn(BridgeTurnLockWaitEvent) -> LocalFuture<'static, Res>>;

#[derive(Clone, Default)]
pub struct BridgeTurnLockOptions {
    pub signal: Option<AbortSignal>,
    /// `TURN_LOCK_WAIT_NOTIFY_AFTER_MS` when absent.
    pub wait_notify_after_ms: Option<i64>,
    /// Called at most once.
    pub on_wait: Option<OnTurnLockWait>,
    /// This turn takes precedence over a history read of the same session.
    pub interrupt_history_snapshot: bool,
}

struct OrdinaryTurn(String);

impl OrdinaryTurn {
    fn enter(session_id: &str) -> Self {
        ORDINARY_TURNS.with_borrow_mut(|turns| *turns.entry(session_id.to_owned()).or_default() += 1);
        Self(session_id.to_owned())
    }
}

impl Drop for OrdinaryTurn {
    fn drop(&mut self) {
        ORDINARY_TURNS.with_borrow_mut(|turns| {
            if let Some(count) = turns.get_mut(&self.0) {
                *count -= 1;
                if *count == 0 {
                    turns.remove(&self.0);
                }
            }
        });
    }
}

fn has_ordinary_turn(session_id: &str) -> bool {
    ORDINARY_TURNS.with_borrow(|turns| turns.contains_key(session_id))
}

/// Runs `task` while no other turn of the same session does, in any process.
/// As with `with_file_mutex`, the place in the queue is taken by the call
/// itself and dropping the returned future cancels nothing.
pub fn with_bridge_turn_lock<T, F, Fut>(session_id: &str, task: F, options: BridgeTurnLockOptions) -> LocalFuture<'static, Res<T>>
where
    T: 'static,
    F: FnOnce() -> Fut + 'static,
    Fut: Future<Output = Res<T>> + 'static,
{
    let turn = if options.interrupt_history_snapshot {
        if let Err(error) = abort::check(options.signal.as_ref()) {
            return Box::pin(async move { Err(error) });
        }
        let turn = OrdinaryTurn::enter(session_id);
        if let Some(reader) = HISTORY_READERS.with_borrow(|readers| readers.get(session_id).cloned()) {
            reader.abort_with(history_busy());
        }
        Some(turn)
    } else {
        None
    };
    let session = session_id.to_owned();
    let on_wait = options.on_wait.map(|notify| -> crate::file_mutex::OnWait {
        Rc::new(move |event: FileMutexWaitEvent| {
            notify(BridgeTurnLockWaitEvent { session_id: session.clone(), waited_ms: event.waited_ms, reason: event.reason, lock_path: event.lock_path })
        })
    });
    let locked = with_file_mutex(
        &resolve_bridge_turn_lock_path(session_id),
        task,
        FileMutexOptions {
            signal: options.signal,
            stale_lock_ms: Some(TURN_LOCK_STALE_MS),
            wait_notify_after_ms: Some(options.wait_notify_after_ms.unwrap_or(TURN_LOCK_WAIT_NOTIFY_AFTER_MS)),
            on_wait,
            ..FileMutexOptions::default()
        },
    );
    let Some(turn) = turn else { return locked };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    tb_js::spawn(async move {
        let result = locked.await;
        drop(turn);
        let _ = sender.send(result);
    });
    Box::pin(async move { receiver.await.unwrap_or_else(|_| Err("turn lock task ended without a result".into())) })
}

/// A history read never waits: it fails with `history_busy` when the session
/// is in use, and gives way to a turn that starts while it runs.
pub fn with_bridge_history_snapshot_lock<T, F, Fut>(session_id: &str, controller: &AbortController, task: F) -> LocalFuture<'static, Res<T>>
where
    T: 'static,
    F: FnOnce() -> Fut + 'static,
    Fut: Future<Output = Res<T>> + 'static,
{
    struct Reader(String);
    impl Drop for Reader {
        fn drop(&mut self) {
            HISTORY_READERS.with_borrow_mut(|readers| readers.remove(&self.0));
        }
    }
    if has_ordinary_turn(session_id) {
        return Box::pin(async { Err(history_busy()) });
    }
    let (session, held) = (session_id.to_owned(), controller.clone());
    let locked = move || async move {
        if has_ordinary_turn(&session) {
            return Err(history_busy());
        }
        HISTORY_READERS.with_borrow_mut(|readers| readers.insert(session.clone(), held.clone()));
        let _reader = Reader(session);
        // Wait for the adapter to finish cleanup before releasing either lock.
        let snapshot = task().await?;
        held.signal().throw_if_aborted()?;
        Ok(snapshot)
    };
    with_bridge_turn_lock(session_id, locked, busy_when_held(controller))
}

/// Options that abort `controller` with `history_busy` instead of waiting.
pub(crate) fn busy_when_held(controller: &AbortController) -> BridgeTurnLockOptions {
    let waiting = controller.clone();
    BridgeTurnLockOptions {
        signal: Some(controller.signal()),
        wait_notify_after_ms: Some(0),
        on_wait: Some(Rc::new(move |_| {
            waiting.abort_with(history_busy());
            Box::pin(async { Ok(()) })
        })),
        interrupt_history_snapshot: false,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use tb_js::Deferred;
    use tb_js::hash::uuid;

    use super::*;
    use crate::testing::{local, sleep, temp};

    #[test]
    fn serializes_turns_that_share_a_session_id() {
        local(async {
            let session = format!("turn-lock-serialize-{}", uuid());
            let (active, most, second_started) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
            let (held, started) = (Deferred::<()>::new(), Deferred::<()>::new());
            let turn = |hold: Option<tb_js::Promise<()>>, on_start: Box<dyn FnOnce()>| {
                let (active, most) = (active.clone(), most.clone());
                move || async move {
                    on_start();
                    active.set(active.get() + 1);
                    most.set(most.get().max(active.get()));
                    if let Some(hold) = hold {
                        hold.await?;
                    }
                    active.set(active.get() - 1);
                    Ok("ok")
                }
            };
            let signal = started.clone();
            let first =
                with_bridge_turn_lock(&session, turn(Some(held.promise()), Box::new(move || assert!(signal.resolve(())))), BridgeTurnLockOptions::default());
            started.promise().await.unwrap();
            let flag = second_started.clone();
            let second = with_bridge_turn_lock(&session, turn(None, Box::new(move || flag.set(true))), BridgeTurnLockOptions::default());
            sleep(30).await;
            assert!(!second_started.get());
            held.resolve(());
            assert_eq!((first.await.unwrap(), second.await.unwrap()), ("ok", "ok"));
            assert!(second_started.get());
            assert_eq!(most.get(), 1);
        });
    }

    #[test]
    fn a_turn_interrupts_a_history_read_and_a_read_never_waits_for_a_turn() {
        local(async {
            let session = format!("turn-lock-history-{}", uuid());
            let (reading, controller) = (Deferred::<()>::new(), AbortController::new());
            let (signal, started) = (controller.signal(), reading.clone());
            let cleaned = Rc::new(Cell::new(false));
            let done = cleaned.clone();
            let read = tb_js::Promise::start(with_bridge_history_snapshot_lock(&session, &controller, move || async move {
                started.resolve(());
                signal.cancelled().await;
                sleep(20).await;
                done.set(true);
                Ok(1)
            }));
            reading.promise().await.unwrap();
            let seen = cleaned.clone();
            let (inside, release) = (Deferred::<()>::new(), Deferred::<()>::new());
            let (entered, open) = (inside.clone(), release.promise());
            let turn = tb_js::Promise::start(with_bridge_turn_lock(
                &session,
                move || async move {
                    entered.resolve(());
                    open.await?;
                    // The reader finished its cleanup before the turn began.
                    Ok(seen.get())
                },
                BridgeTurnLockOptions { interrupt_history_snapshot: true, ..BridgeTurnLockOptions::default() },
            ));
            assert_eq!(read.await.unwrap_err().message(), "history_busy");
            inside.promise().await.unwrap();
            let refused = with_bridge_history_snapshot_lock(&session, &AbortController::new(), || async { Ok(()) }).await;
            assert_eq!(refused.unwrap_err().message(), "history_busy");
            release.resolve(());
            assert!(turn.await.unwrap());
            let free = with_bridge_history_snapshot_lock(&session, &AbortController::new(), || async { Ok(7) }).await;
            assert_eq!(free.unwrap(), 7);
            assert!(!has_ordinary_turn(&session));
        });
    }

    #[test]
    fn a_read_fails_at_once_while_a_plain_holder_works() {
        local(async {
            let session = format!("turn-lock-plain-{}", uuid());
            let release = Deferred::<()>::new();
            let open = release.promise();
            let entered = Deferred::<()>::new();
            let inside = entered.clone();
            let held = with_bridge_turn_lock(
                &session,
                move || async move {
                    inside.resolve(());
                    open.await
                },
                BridgeTurnLockOptions::default(),
            );
            entered.promise().await.unwrap();
            let refused = with_bridge_history_snapshot_lock(&session, &AbortController::new(), || async { Ok(()) }).await;
            assert_eq!(refused.unwrap_err().message(), "history_busy");
            release.resolve(());
            held.await.unwrap();
        });
    }

    #[test]
    fn names_the_session_file_before_it_exists() {
        local(async {
            let root = temp("namespace");
            let file = root.join("session.json");
            assert_eq!(session_lock_namespace(&file).await.unwrap(), file);
            std::fs::write(&file, "{}").unwrap();
            assert_eq!(session_lock_namespace(&file).await.unwrap(), file);
            #[cfg(unix)]
            {
                let link = root.join("linked");
                std::os::unix::fs::symlink(root.path(), &link).unwrap();
                assert_eq!(session_lock_namespace(&path::join(&[&link, "session.json"])).await.unwrap(), file);
                assert_eq!(session_lock_namespace(&path::join(&[&link, "other.json"])).await.unwrap(), root.join("other.json"));
            }
            assert_eq!(session_lock_namespace(&root.join("none/session.json")).await.unwrap(), root.join("none/session.json"));
        });
    }

    #[test]
    fn lock_ids_have_the_shared_form() {
        assert_eq!(bridge_conversation_lock_id(5, None, None, None), format!("conversation-scope:{}", get_conversation_key(5, None)));
        assert_eq!(
            bridge_conversation_lock_id(5, Some(2), Some("lark:a\"b"), Some("/s/session.json")),
            r#"conversation-scope:["/s/session.json","lark:a\"b"]"#
        );
        assert!(resolve_bridge_turn_lock_path("a").ends_with(&format!("tarocub-turn-locks{}{}", if cfg!(windows) { '\\' } else { '/' }, sha256_hex("a"))));
    }
}

use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;

use tb_core_api::receipt_deferred;
use tb_gateway::receipts::{Authorize, ReceiptResult, Receipts};
use tb_js::{Deferred, JsError, Promise, Value, obj};

fn run<F: Future<Output = ()>>(test: impl FnOnce(String) -> F) {
    let directory = std::env::temp_dir().join(format!("tb-receipts-{}", tb_js::hash::uuid()));
    std::fs::create_dir_all(&directory).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, test(directory.to_string_lossy().into_owned()));
    std::fs::remove_dir_all(&directory).unwrap();
}

/// An operation that counts its runs.
fn counted(calls: &Rc<Cell<u32>>, result: Result<Value, JsError>) -> impl Future<Output = Result<Value, JsError>> + 'static {
    let calls = calls.clone();
    async move {
        calls.set(calls.get() + 1);
        result
    }
}

#[test]
fn runs_an_operation_once_and_remembers_its_result() {
    run(|directory| async move {
        let calls = Rc::default();
        let done = ReceiptResult::Done(Some(obj! { "a": 1 }));
        for _ in 0..2 {
            // A new instance reads what the first one stored.
            let receipts = Receipts::new(&directory);
            assert_eq!(receipts.run("one", counted(&calls, Ok(obj! { "a": 1 }))).await.unwrap(), done);
        }
        let receipts = Receipts::new(&directory);
        assert_eq!(receipts.run("two", counted(&calls, Err(JsError::new("private")))).await.unwrap(), ReceiptResult::Failed);
        assert_eq!(receipts.run("two", counted(&calls, Ok(Value::Null))).await.unwrap(), ReceiptResult::Failed);
        assert_eq!(calls.get(), 2);
        let stored = receipts.inspect("two").await.unwrap().unwrap();
        assert_eq!((stored.complete, stored.result, stored.retry_until), (true, Some(ReceiptResult::Failed), None));
        assert!(receipts.inspect("three").await.unwrap().is_none());
    });
}

#[test]
fn callers_share_a_running_operation() {
    run(|directory| async move {
        let receipts = Receipts::new(&directory);
        let gate: Deferred<()> = Deferred::new();
        let calls: Rc<Cell<u32>> = Rc::default();
        let start = || {
            let (receipts, gate, work) = (receipts.clone(), gate.promise(), counted(&calls, Ok("done".into())));
            Promise::start(async move {
                receipts
                    .run("shared", async move {
                        gate.await?;
                        work.await
                    })
                    .await
            })
        };
        let (first, second) = (start(), start());
        assert!(receipts.is_running("shared"));
        gate.resolve(());
        assert_eq!(first.await.unwrap(), second.await.unwrap());
        assert!(calls.get() == 1 && !receipts.is_running("shared"));
    });
}

#[test]
fn an_interrupted_operation_is_not_repeated() {
    run(|directory| async move {
        let receipts = Receipts::new(&directory);
        let calls = Rc::default();
        let file = format!("{directory}/gateway-receipts/{}.json", tb_js::hash::sha256_hex(b"key"));
        std::fs::create_dir_all(format!("{directory}/gateway-receipts")).unwrap();
        std::fs::write(&file, r#"{"state":"running"}"#).unwrap();
        assert_eq!(receipts.run("key", counted(&calls, Ok(Value::Null))).await.unwrap(), ReceiptResult::Interrupted);
        // A notification may repeat within its window.
        std::fs::write(&file, format!(r#"{{"state":"running","retryUntil":{}}}"#, tb_js::time::now_ms() + 60_000)).unwrap();
        assert!(receipts.run_with("key", counted(&calls, Ok(Value::Null)), 1, None).await.unwrap().is_ok());
        std::fs::write(&file, r#"{"state":"running","retryUntil":5}"#).unwrap();
        assert_eq!(receipts.run_with("key", counted(&calls, Ok(Value::Null)), 1_000, None).await.unwrap(), ReceiptResult::Interrupted);
        assert_eq!(calls.get(), 1);
    });
}

#[test]
fn deferred_input_and_refused_callers_leave_no_trace() {
    run(|directory| async move {
        let receipts = Receipts::new(&directory);
        let calls: Rc<Cell<u32>> = Rc::default();
        assert!(receipts.run("input", counted(&calls, Err(receipt_deferred()))).await.unwrap_err().is("ReceiptDeferredError"));
        assert!(receipts.inspect("input").await.unwrap().is_none());
        // Refused on the third check, just before the operation.
        let checks = Rc::new(Cell::new(0));
        let refuse: Authorize = Rc::new({
            let checks = checks.clone();
            move || {
                checks.set(checks.get() + 1);
                let refused = checks.get() == 3;
                Box::pin(async move { if refused { Err(JsError::new("forbidden")) } else { Ok(()) } })
            }
        });
        let refused = receipts.run_with("input", counted(&calls, Ok(Value::Null)), 0, Some(refuse.clone())).await;
        assert_eq!(refused.unwrap_err().message(), "forbidden");
        assert!(receipts.inspect("input").await.unwrap().is_none());
        assert_eq!(calls.get(), 1);
        assert!(receipts.run_with("input", counted(&calls, Ok(Value::Null)), 0, Some(refuse)).await.unwrap().is_ok());
        assert_eq!((calls.get(), checks.get()), (2, 6));
    });
}

#[test]
fn the_store_has_one_identity_until_it_is_replaced() {
    run(|directory| async move {
        let receipts = Receipts::new(&directory);
        let (first, second) = tokio::join!(receipts.epoch(), receipts.epoch());
        let id = first.unwrap();
        assert_eq!(id, second.unwrap());
        assert_eq!(Receipts::new(&directory).epoch().await.unwrap(), id);
        std::fs::remove_dir_all(format!("{directory}/gateway-receipts")).unwrap();
        assert_ne!(receipts.epoch().await.unwrap(), id);
    });
}

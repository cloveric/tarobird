//! `tests/claude-session-usage.test.ts` and `tests/claude-turn-recovery.test.ts` for the two stores themselves.
use tb_js::{Deferred, Promise, Value, hash, json, path};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use super::run_in_real_time as run;
use crate::session_usage::{ClaudeSessionUsage, RecordResult};
use crate::turn_recovery::{ClaudeInterruptedTurn, ClaudeTurnRecovery};

/// A store that a busy computer cannot make give up.
fn patient(file: &str) -> ClaudeSessionUsage {
    ClaudeSessionUsage::with_timeout(Some(file), 60_000)
}

struct Folder(String);

impl Folder {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("tarobot-claude-{name}-{}", hash::uuid()));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder.to_str().unwrap().to_owned())
    }

    fn file(&self, name: &str) -> String {
        path::join(&[&self.0, name])
    }

    fn names(&self) -> Vec<String> {
        std::fs::read_dir(&self.0).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy, Default)]
struct Options<'a> {
    session: Option<&'a str>,
    workspace: Option<&'a str>,
    result: Option<&'a str>,
    fresh: bool,
}

const FRESH: Options = Options { session: None, workspace: None, result: None, fresh: true };
const KNOWN: Options = Options { session: None, workspace: None, result: None, fresh: false };

fn in_session(session: &str, fresh: bool) -> Options<'_> {
    Options { session: Some(session), fresh, ..KNOWN }
}

async fn cost_of(usage: &ClaudeSessionUsage, total: Option<&Value>, options: Options<'_>) -> Option<f64> {
    let input = RecordResult {
        session_id: options.session.unwrap_or("native-1"),
        workspace: Some(options.workspace.unwrap_or("/work/a")),
        total_cost_usd: total,
        result_id: options.result,
        fresh_ledger: options.fresh,
    };
    usage.record_result(input).await.cost_usd
}

async fn cost(usage: &ClaudeSessionUsage, total: f64, options: Options<'_>) -> Option<f64> {
    cost_of(usage, Some(&json!(total)), options).await
}

/// In memory and in a file.
fn both(work: impl AsyncFn(ClaudeSessionUsage)) {
    let folder = Folder::new("usage");
    run(async {
        work(ClaudeSessionUsage::new(None)).await;
        work(patient(&folder.file("usage.json"))).await;
    });
}

#[test]
fn records_each_increase_and_never_the_total_of_an_unknown_session() {
    both(async |usage| {
        assert_eq!(cost(&usage, 0.0045, FRESH).await, Some(0.0045));
        assert_eq!(cost(&usage, 0.0045, KNOWN).await, Some(0.0));
        assert_eq!(cost(&usage, 0.009, KNOWN).await, Some(0.0045));
        assert_eq!(cost(&usage, 327.64, in_session("resumed", false)).await, None);
        assert_eq!(cost(&usage, 327.65, in_session("resumed", false)).await, Some(0.01));
    });
}

#[test]
fn keys_baselines_by_native_session_and_workspace() {
    both(async |usage| {
        let workspace = |workspace, fresh| Options { workspace: Some(workspace), fresh, ..KNOWN };
        assert_eq!(cost(&usage, 0.009, workspace("/work/a", true)).await, Some(0.009));
        assert_eq!(cost(&usage, 0.0135, workspace("/work/b", false)).await, None);
        assert_eq!(cost(&usage, 0.018, workspace("/work/b", false)).await, Some(0.0045));
        assert_eq!(cost(&usage, 0.0135, workspace("/work/a/../a", false)).await, Some(0.0045));
        assert_eq!(cost(&usage, 0.5, in_session("native-2", false)).await, None);
    });
}

#[test]
fn keeps_the_high_water_mark_and_ignores_late_or_repeated_frames() {
    both(async |usage| {
        assert_eq!(cost(&usage, 0.01, FRESH).await, Some(0.01));
        assert_eq!(cost(&usage, 0.004, KNOWN).await, None);
        assert_eq!(cost(&usage, 0.01, KNOWN).await, Some(0.0));
        assert_eq!(cost(&usage, 0.012, KNOWN).await, Some(0.002));

        let frame = |result, fresh| Options { session: Some("frames"), result: Some(result), fresh, ..KNOWN };
        assert_eq!(cost(&usage, 0.004, frame("r-1", true)).await, Some(0.004));
        assert_eq!(cost(&usage, 0.006, frame("r-2", false)).await, Some(0.002));
        // Late repeat of an old frame, then a late lower frame with a new id.
        assert_eq!(cost(&usage, 0.004, frame("r-1", false)).await, Some(0.0));
        assert_eq!(cost(&usage, 0.005, frame("r-old", false)).await, None);
        assert_eq!(cost(&usage, 0.007, frame("r-3", false)).await, Some(0.001));
    });
}

#[test]
fn an_unusable_total_is_unknown_and_moves_nothing() {
    both(async |usage| {
        assert_eq!(cost(&usage, 0.004, FRESH).await, Some(0.004));
        for total in [None, Some(Value::Null), Some(json!(-0.01)), Some(json!("0.1"))] {
            assert_eq!(cost_of(&usage, total.as_ref(), KNOWN).await, None);
        }
        assert_eq!(cost(&usage, 0.006, KNOWN).await, Some(0.002));
    });
}

#[test]
fn baselines_survive_a_restart_with_hashed_keys_only() {
    let folder = Folder::new("usage");
    let file = folder.file("usage.json");
    run(async {
        assert_eq!(cost(&patient(&file), 0.009, FRESH).await, Some(0.009));
        let stored = std::fs::read_to_string(&file).unwrap();
        assert!(!stored.contains("native-1") && !stored.contains("/work/a"));
        assert_eq!(cost(&patient(&file), 0.0135, KNOWN).await, Some(0.0045));
    });
}

/// The original stalls the store's own read; here another holder of its lock does.
#[test]
fn a_stalled_transaction_gives_up_without_moving_the_baseline() {
    let folder = Folder::new("usage");
    let file = folder.file("usage.json");
    run(async {
        assert_eq!(cost(&patient(&file), 0.004, FRESH).await, Some(0.004));
        let usage = ClaudeSessionUsage::with_timeout(Some(&file), 50);
        let (held, release) = (Deferred::<()>::new(), Deferred::<()>::new());
        let (holding, until, locked) = (held.clone(), release.promise(), file.clone());
        let holder = Promise::start(async move {
            let task = move || async move {
                holding.resolve(());
                until.await
            };
            with_file_mutex(&locked, task, FileMutexOptions::default()).await
        });
        held.promise().await.unwrap();
        assert_eq!(cost(&usage, 0.006, KNOWN).await, None);
        release.resolve(());
        holder.await.unwrap();
        usage.flush().await;
        assert_eq!(cost(&patient(&file), 0.009, KNOWN).await, Some(0.005));
    });
}

#[test]
fn two_adapters_never_lose_each_others_baselines() {
    let folder = Folder::new("usage");
    let file = folder.file("usage.json");
    run(async {
        let (first, second) = (patient(&file), patient(&file));
        assert_eq!(cost(&first, 0.004, FRESH).await, Some(0.004));
        assert_eq!(cost(&second, 0.006, KNOWN).await, Some(0.002));
        assert_eq!(cost(&first, 0.009, KNOWN).await, Some(0.003));
        let (a, b, one, other) = tokio::join!(
            cost(&first, 0.001, in_session("native-a", true)),
            cost(&second, 0.002, in_session("native-b", true)),
            cost(&first, 0.012, KNOWN),
            cost(&second, 0.012, KNOWN),
        );
        assert_eq!((a, b), (Some(0.001), Some(0.002)));
        // The same cumulative total is charged once.
        assert!([(Some(0.0), Some(0.003)), (Some(0.003), Some(0.0))].contains(&(one, other)), "{one:?} {other:?}");
        let reloaded = patient(&file);
        assert_eq!(cost(&reloaded, 0.002, in_session("native-a", false)).await, Some(0.001));
        assert_eq!(cost(&reloaded, 0.003, in_session("native-b", false)).await, Some(0.001));
    });
}

#[test]
fn a_corrupt_cache_is_set_aside_and_newer_state_is_never_overwritten() {
    let folder = Folder::new("usage");
    let file = folder.file("usage.json");
    run(async {
        std::fs::write(&file, r#"{"version":1,"entries":[{"key":"native-secret-session","totalCostUsd":1}"#).unwrap();
        let usage = patient(&file);
        assert_eq!(cost(&usage, 0.2, KNOWN).await, None);
        assert!(folder.names().iter().any(|name| name.contains(".corrupt.") && name.ends_with(".bak")), "{:?}", folder.names());
        assert_eq!(cost(&usage, 0.003, in_session("native-new", true)).await, Some(0.003));
        assert_eq!(cost(&patient(&file), 0.005, in_session("native-new", false)).await, Some(0.002));

        let newer = r#"{"schemaVersion":999,"version":2,"entries":[]}"#;
        std::fs::write(&file, newer).unwrap();
        assert_eq!(cost(&patient(&file), 0.004, FRESH).await, None);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);
    });
}

#[test]
fn an_unwritable_baseline_releases_no_cost_and_leaves_no_temporary_files() {
    let folder = Folder::new("usage");
    let file = folder.file("usage.json");
    run(async {
        // The atomic rename onto a directory fails.
        std::fs::create_dir(&file).unwrap();
        assert_eq!(cost(&patient(&file), 0.004, FRESH).await, None);
        assert!(!folder.names().iter().any(|name| name.ends_with(".tmp")), "{:?}", folder.names());
    });
}

#[test]
fn bounds_the_remembered_sessions_evicting_the_oldest() {
    let folder = Folder::new("usage");
    let file = folder.file("usage.json");
    run(async {
        let key = |index: usize| hash::sha256_hex(json!([format!("native-{index}"), path::resolve(&["/work/a"])]).to_string());
        let entries: Vec<Value> = (0..512).map(|index| json!({ "key": key(index), "totalCostUsd": 0.001, "resultIds": [], "updatedAt": index })).collect();
        std::fs::write(&file, json!({ "version": 1, "entries": entries }).to_string()).unwrap();
        let usage = patient(&file);
        assert_eq!(cost(&usage, 0.001, in_session("native-new", true)).await, Some(0.001));
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(stored["entries"].as_array().unwrap().len(), 512);
        assert_eq!(cost(&usage, 0.002, in_session("native-511", false)).await, Some(0.001));
        assert_eq!(cost(&usage, 0.002, in_session("native-0", false)).await, None);
    });
}

fn receipt(pending: &str) -> ClaudeInterruptedTurn {
    ClaudeInterruptedTurn { started_at: 1_000.0, stopped_at: 20_000.0, tool_calls: 2.0, tool_results: 1.0, pending_tools: vec![pending.to_owned()] }
}

async fn facts(store: &ClaudeTurnRecovery, session: &str) -> String {
    store.instructions(session, None).await.unwrap_or_default()
}

#[test]
fn an_interruption_survives_a_restart_and_is_cleared_after_completion() {
    let folder = Folder::new("recovery");
    let file = folder.file("recovery.json");
    run(async {
        let store = ClaudeTurnRecovery::new(Some(&file));
        store.remember("native-A", Some("/workspace/A"), receipt("Bash"));
        store.flush().await;
        let restarted = ClaudeTurnRecovery::new(Some(&file));
        let text = restarted.instructions("native-A", Some("/workspace/A")).await.unwrap();
        assert!(text.contains(r#""toolsWithoutResultsSample":["Bash"]"#) && text.contains("not a new user request"), "{text}");
        assert_eq!(restarted.instructions("native-B", Some("/workspace/A")).await, None);
        assert_eq!(restarted.instructions("native-A", Some("/workspace/B")).await, None);
        assert_eq!(ClaudeTurnRecovery::new(Some(&folder.file("other-bot.json"))).instructions("native-A", Some("/workspace/A")).await, None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        restarted.clear("native-A", Some("/workspace/A"));
        restarted.flush().await;
        assert_eq!(ClaudeTurnRecovery::new(Some(&file)).instructions("native-A", Some("/workspace/A")).await, None);
        let stored = std::fs::read_to_string(&file).unwrap();
        assert!(!stored.contains("native-A") && !stored.contains("/workspace/A"));
    });
}

#[test]
fn receipts_that_cannot_be_read_or_written_stay_on_disk_and_never_block_a_prompt() {
    let folder = Folder::new("recovery");
    let file = folder.file("future.json");
    run(async {
        let contents = r#"{"version":2,"entries":[],"futureField":"preserve"}"#;
        std::fs::write(&file, contents).unwrap();
        let store = ClaudeTurnRecovery::new(Some(&file));
        store.remember("native", None, receipt("Bash"));
        assert!(facts(&store, "native").await.contains("toolCallsObserved"));
        store.flush().await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), contents);

        std::fs::write(&file, r#"{"version":1,"entries":[{"key":"malicious"}]}"#).unwrap();
        assert_eq!(ClaudeTurnRecovery::new(Some(&file)).instructions("native", None).await, None);
        // A file where a folder would have to be.
        let store = ClaudeTurnRecovery::new(Some(&path::join(&[&file, "not-a-directory.json"])));
        store.remember("native", None, receipt("Bash"));
        assert!(facts(&store, "native").await.contains("toolCallsObserved"));
        store.flush().await;
    });
}

#[test]
fn bounds_the_receipts_and_keeps_the_order_of_changes() {
    run(async {
        let store = ClaudeTurnRecovery::new(None);
        for index in 0..70 {
            store.remember(&format!("session-{index}"), None, receipt("Bash"));
        }
        assert_eq!(facts(&store, "session-0").await, "");
        assert!(facts(&store, "session-69").await.contains("toolCallsObserved"));
        store.remember("same", None, receipt("Bash"));
        store.clear("same", None);
        store.remember("same", None, receipt("Read"));
        assert!(facts(&store, "same").await.contains(r#""Read""#));
    });
}

/// `persists the latest cleared state after an earlier write finishes`
#[test]
fn a_change_during_a_write_is_written_after_it() {
    let folder = Folder::new("recovery");
    let file = folder.file("recovery.json");
    run(async {
        let store = ClaudeTurnRecovery::new(Some(&file));
        store.remember("native", None, receipt("Bash"));
        assert!(!facts(&store, "native").await.is_empty());
        store.clear("native", None);
        store.flush().await;
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(stored["entries"], json!([]));
    });
}

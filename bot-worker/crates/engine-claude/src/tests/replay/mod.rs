//! Replays `bot-worker/vectors/claude-adapter.json`: what the original's own
//! tests did with `ClaudeStreamAdapter` and what it answered.
mod compare;
mod convert;
mod stage;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tb_js::Value;

/// How far the adapter gets between two steps that the original's test took
/// without leaving its turn of the event loop. The recording does not say how
/// many microtasks ran there, so one of these must fit.
#[derive(Clone, Copy, PartialEq)]
enum Pace {
    /// Until nothing is left to do.
    Settled,
    /// Until the input has arrived.
    Arrived,
    /// Not at all.
    Burst,
    /// Until the input has arrived, and calls start a few microtasks late: an
    /// `await` that has nothing to wait for goes straight on in Rust.
    LateCalls,
}

/// Recordings whose test changes something the adapter cannot see in Rust.
const NOT_PLAYED: [(&str, &str); 5] = [
    ("a changed credential source hides them", "changes the environment object it gave the adapter"),
    ("after the selected binding changes during confirmation", "replaces listRestartTasks by a mock"),
    ("publishes no cost when the baseline cannot be saved", "makes a file operation fail; see stream_adapter.rs"),
    ("slow/chunked CRLF UTF-8 get_usage responses", "gets its answer just when a limit of 20 ms ends, and goes either way"),
    ("preserves non-Claude workspace selection", "starts a program that is not there; see stream_adapter.rs"),
];

fn play(case: &Value, number: usize, pace: Pace) -> Vec<String> {
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let root = temp.join(format!("tbcr-{}-{number}", std::process::id())).to_string_lossy().into_owned();
    let stage = stage::Stage::new(case, root.clone(), pace);
    let played = stage.clone();
    let options = case["options"].clone();
    super::run(async move { played.play(&options).await });
    let _ = std::fs::remove_dir_all(root);
    stage.problems()
}

#[test]
fn behaves_like_the_original_in_its_own_tests() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/claude-adapter.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let only = std::env::var("CLAUDE_REPLAY").ok();
    let cases: Arc<Vec<(usize, Value)>> = Arc::new(
        cases
            .into_iter()
            .enumerate()
            .filter(|(number, case)| {
                case["steps"].as_array().is_some_and(|steps| !steps.is_empty())
                    && !NOT_PLAYED.iter().any(|(test, _)| case["test"].as_str().unwrap().contains(test))
                    && only.as_ref().is_none_or(|only| only.parse() == Ok(*number) || case["test"].as_str().unwrap().contains(only.as_str()))
            })
            .collect(),
    );
    let (next, failures) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (cases, next, failures) = (cases.clone(), next.clone(), failures.clone());
            std::thread::spawn(move || {
                while let Some((number, case)) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    // Every case has the clock and the hooks of its thread to itself.
                    let play = |pace| {
                        std::thread::scope(|scope| {
                            let played = std::thread::Builder::new().stack_size(16 << 20).spawn_scoped(scope, || play(case, *number, pace)).unwrap();
                            played.join().unwrap_or_else(|_| vec!["panicked".into()])
                        })
                    };
                    let mut problems = play(Pace::Settled);
                    if !problems.is_empty() && [Pace::Arrived, Pace::Burst, Pace::LateCalls].into_iter().any(|pace| play(pace).is_empty()) {
                        problems.clear();
                    }
                    if !problems.is_empty() {
                        failures.lock().unwrap().push((*number, case["test"].as_str().unwrap().to_owned(), problems));
                    }
                }
            })
        })
        .collect();
    threads.into_iter().for_each(|thread| thread.join().unwrap());
    let mut failures = failures.lock().unwrap().clone();
    failures.sort();
    for (number, test, problems) in &failures {
        eprintln!("\n#{number} {test}");
        for problem in problems.iter().take(3) {
            eprintln!("  {}", problem.chars().take(1500).collect::<String>());
        }
        if problems.len() > 3 {
            eprintln!("  … {} more", problems.len() - 3);
        }
    }
    assert!(failures.is_empty(), "{} of {} recorded adapters behave differently", failures.len(), cases.len());
}

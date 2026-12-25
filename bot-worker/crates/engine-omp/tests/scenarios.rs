//! Complete runs of the adapter against a scripted process, compared with what
//! the TypeScript adapter did in the same runs (`bot-worker/vectors/omp.ts`):
//! every command, event, approval request, result and file.
#![cfg(unix)]
mod common;
#[path = "common/compare.rs"]
mod compare;
#[path = "common/scenario.rs"]
mod scenario;

use common::*;
use compare::{Check, list, recorded};
use scenario::play;
use tb_js::json::ValueExt;

#[test]
fn behaves_like_the_original_in_every_recorded_run() {
    let data = recorded();
    let only = std::env::var("OMP_SCENARIO").ok();
    let mut check = Check::default();
    for case in list(&data, "runs") {
        let name = text(&case["scenario"], "name");
        if only.as_deref().is_some_and(|only| !name.contains(only)) {
            continue;
        }
        let got = run(play(&case["scenario"]));
        for (part, expected) in case["out"].as_object().unwrap() {
            check.same(format!("{name}: {part}"), Some(expected), got.prop(part).cloned().unwrap_or_default());
        }
    }
    check.done();
}

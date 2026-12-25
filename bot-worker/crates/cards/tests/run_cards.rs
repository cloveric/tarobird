//! Compares run records and run cards with what the original gave after every
//! event of many random runs (`bot-worker/vectors/cards-run.ts`).
mod common;

use common::{card_text, digest, event, locale, same, text, vectors};
use tb_cards::card_renderer::*;
use tb_cards::run_record::{create_run_record, record_run_event_at};
use tb_engine_api::Locale;
use tb_js::json::{Value, ValueExt, json, stringify};
use tb_js::time;
use tb_media::message_normalizer::BridgeChatType;

fn status(name: &str) -> RunStatus {
    RunStatus::ALL.into_iter().find(|status| status.as_str() == name).expect("status")
}

#[test]
fn records_and_cards_match_after_every_event() {
    let vectors = vectors("cards-run");
    let recorded = vectors.i64_prop("now").unwrap();
    // SAFETY: the only test of this program that reads or sets it.
    unsafe { std::env::set_var("HOME", "/home/tester") };
    let mut cards = 0;
    for (index, run) in vectors.arr_prop("runs").unwrap().iter().enumerate() {
        let (started, locale, options) = (time::now_ms(), locale(run), run.prop("options").unwrap());
        let chat_type = options.str_prop("chatType").map(|name| BridgeChatType::from_name(name).unwrap());
        let mut state = initial_core_run_state("lark:chat-1", chat_type, options.bool_prop("groupDiscussion") == Some(true));
        if run.bool_prop("native") == Some(true) {
            let mut record = create_run_record(options.str_prop("model"), options.str_prop("effort"));
            record.id = "run-1".to_owned();
            (record.started_at, record.updated_at) = (recorded, recorded);
            state.native_run = Some(record);
        }
        state.goal_objective = options.str_prop("goal").map(str::to_owned);
        let mut check = |card: tb_core_api::Card, expected: &Value, what: &str| {
            if expected == "split" {
                return;
            }
            cards += 1;
            same(&digest(&card_text(&card, started, recorded)), expected.as_str().unwrap(), format_args!("run {index} ({}), {what}", text(run, "engine")));
        };
        for (number, step) in run.arr_prop("steps").unwrap().iter().enumerate() {
            if let Some(mark) = step.str_prop("mark") {
                mark_stream_text_boundary(&mut state, Locale::from_name(mark).unwrap());
            }
            if let Some(value) = step.prop("event") {
                let event = event(value);
                if let Some(record) = &mut state.native_run {
                    record_run_event_at(record, &event, step.i64_prop("now").unwrap());
                }
                apply_core_engine_event(&mut state, &event);
            }
            let what = format!("step {number} {}", stringify(step).chars().take(300).collect::<String>());
            assert_eq!(state.native_run.as_ref().map(|run| run.bytes() as i64), step.i64_prop("bytes"), "run {index}, {what}");
            check(render_core_run_card(&mut state, locale), step.prop("card").unwrap(), &what);
        }
        let end = run.prop("end").unwrap();
        assert_eq!(state.evicted_stream_text_count as i64, end.i64_prop("evicted").unwrap(), "run {index}");
        assert_eq!(stream_text_count(&state, locale) as i64, end.i64_prop("count").unwrap(), "run {index}");
        state.status = status(text(end, "status"));
        state.footer = None;
        state.goal_turn_ended = end.bool_prop("goalTurnEnded").unwrap();
        state.error_text = text(end, "errorText").to_owned();
        if let Some(result) = end.str_prop("resultText") {
            state.result_text = result.to_owned();
        }
        state.final_answer_block_start = end.i64_prop("start").unwrap_or(0) as usize;
        state.idle_timeout_minutes = end.f64_prop("idleMinutes");
        state.runtime_limit_minutes = end.f64_prop("limitMinutes");
        let expected = run.arr_prop("cards").unwrap();
        check(render_core_run_card(&mut state, locale), &expected[0], "final card");
        check(render_core_run_card_compact(&mut state, locale), &expected[1], "compact card");
        check(render_core_run_card_minimal(&mut state, locale), &expected[2], "minimal card");
        let progress = retained_stream_progress(&state, locale).map_or(Value::Null, |parts| {
            parts.into_iter().map(|part| part.id.map_or_else(|| json!({ "text": part.text }), |id| json!({ "id": id, "text": part.text }))).collect()
        });
        if text(run, "progress") != "split" {
            same(&digest(&stringify(&progress)), text(run, "progress"), format_args!("run {index}, progress"));
        }
        let answer = resolve_core_final_answer_text(&state, &state.result_text, state.final_answer_block_start);
        same(&digest(&answer), text(run, "answer"), format_args!("run {index}, answer"));
        state.status = RunStatus::Running;
        check(render_core_run_card_compact(&mut state, locale), run.prop("compactLive").unwrap(), "live compact card");
    }
    println!("{cards} cards");
    assert!(cards > 1000);
}

#[test]
fn cleaned_texts_match() {
    for case in vectors("cards-run").arr_prop("texts").unwrap() {
        let (source, locale) = (text(case, "text"), locale(case));
        same(&digest(&clean_card_text(source, locale)), text(case, "clean"), source);
        let live = CleanOptions { streaming: true, ..CleanOptions::default() };
        same(&digest(&clean_card_text_with(source, locale, live)), text(case, "live"), source);
        same(&digest(&normalize_core_markdown(source)), text(case, "plain"), source);
    }
}

//! Replays `bot-worker/vectors/state-text.json`, recorded from the TypeScript
//! modules by `state-text.ts`.
use tb_js::hash::sha256_hex;
use tb_js::{Value, json};

use crate::audit_log::{AuditEventFilter, filter_audit_events, get_latest_failure, parse_audit_events, summarize_audit_events};
use crate::cron_store::parse_cron_store_state;
use crate::cron_timezone::{format_in_cron_timezone, normalize_cron_timezone, resolve_default_cron_timezone_from};
use crate::timeline_log::{TimelineChannel, TimelineEventFilter, TimelineEventType, filter_timeline_events, parse_timeline_events, summarize_timeline_events};

fn recorded(name: &str) -> Vec<Value> {
    let all: Value = json::parse(include_str!("../../../vectors/state-text.json")).unwrap();
    all[name].as_array().unwrap().clone()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// Shows the first few differences and how many there are.
fn same<T: PartialEq + std::fmt::Debug>(name: &str, rows: impl IntoIterator<Item = (String, T, T)>) {
    let mut total = 0;
    let wrong: Vec<_> = rows.into_iter().inspect(|_| total += 1).filter(|(_, got, want)| got != want).collect();
    assert!(total > 0, "{name}: nothing recorded");
    assert!(wrong.is_empty(), "{name}: {} of {total} differ (input, Rust, TypeScript): {:#?}", wrong.len(), &wrong[..wrong.len().min(8)]);
}

#[test]
fn secrets_are_hidden_as_recorded() {
    same(
        "redacted",
        recorded("redacted").iter().map(|row| {
            let input = text(&row[0]);
            (input.to_owned(), crate::secret_redaction::redact_secrets(input), row.get(1).map_or(input, text).to_owned())
        }),
    );
    same(
        "metadata",
        recorded("metadata").iter().map(|row| {
            let got = crate::log_redaction::redact_log_metadata(row[0].as_object().unwrap());
            (row[0].to_string(), json::stringify(&Value::Object(got)), json::stringify(&row[1]))
        }),
    );
    same(
        "files",
        recorded("files")
            .iter()
            .map(|row| (text(&row[0]).to_owned(), crate::credential_files::is_credential_style_path(text(&row[0])), row[1].as_bool().unwrap())),
    );
}

#[test]
fn failures_are_sorted_as_recorded() {
    same(
        "failures",
        recorded("failures").iter().map(|row| {
            (text(&row[0]).to_owned(), tb_engine_kit::error_classification::classify_failure(text(&row[0])).as_str().to_owned(), text(&row[1]).to_owned())
        }),
    );
}

#[test]
fn time_zones_are_read_as_recorded() {
    let instants = recorded("instants");
    same(
        "zones",
        recorded("zones").iter().map(|row| {
            let zone = text(&row[0]);
            let known = normalize_cron_timezone(Some(zone));
            let shown =
                known.is_some().then(|| instants.iter().map(|at| format_in_cron_timezone(text(at), Some(zone))[..16].to_owned()).collect::<Vec<_>>().join("|"));
            (zone.to_owned(), (known, shown), (row[1].as_str().map(str::to_owned), row[2].as_str().map(str::to_owned)))
        }),
    );
    same(
        "defaults",
        recorded("defaults")
            .iter()
            .map(|row| (row[0].to_string(), resolve_default_cron_timezone_from(|name| row[0][name].as_str().map(str::to_owned)), text(&row[1]).to_owned())),
    );
}

#[test]
fn logs_are_summed_up_as_recorded() {
    let filters = recorded("filters");
    let positions = |value: &Value| value.as_array().unwrap().iter().map(|at| at.as_u64().unwrap() as usize).collect::<Vec<_>>();
    let tail = |filter: &Value| filter["tail"].as_u64().map(|tail| tail as usize);
    let outcome = |filter: &Value| filter["outcome"].as_str().map(str::to_owned);
    let mut rows = Vec::new();
    for row in recorded("audits") {
        let raw = text(&row["raw"]);
        let events = parse_audit_events(raw);
        let summary = summarize_audit_events(&events);
        let mut shown = tb_js::obj! { "totalEvents": summary.total_events };
        for (key, value) in [("lastSuccessAt", summary.last_success_at), ("lastErrorAt", summary.last_error_at)] {
            if let Some(value) = value {
                shown[key] = value.into();
            }
        }
        let failure = get_latest_failure(&events).map_or(Value::Null, |failure| {
            let mut shown = tb_js::obj! { "category": failure.category.as_str() };
            for (key, value) in [("timestamp", failure.timestamp), ("detail", failure.detail)] {
                if let Some(value) = value {
                    shown[key] = value.into();
                }
            }
            shown
        });
        rows.push((
            raw.to_owned(),
            format!("{} {shown} {failure}", events.len()),
            format!("{} {} {}", row["events"], sorted(&row["summary"], &shown), sorted(&row["failure"], &failure)),
        ));
        for (at, filter) in filters.iter().enumerate() {
            let filter = AuditEventFilter { tail: tail(filter), chat_id: filter["chatId"].as_i64(), outcome: outcome(filter), ..Default::default() };
            let want = positions(&row["filtered"][at]).into_iter().map(|at| events[at].clone()).collect::<Vec<_>>();
            rows.push((format!("{filter:?} {raw}"), format!("{:?}", filter_audit_events(events.clone(), &filter)), format!("{want:?}")));
        }
    }
    same("audits", rows);

    let mut rows = Vec::new();
    for row in recorded("timelines") {
        let raw = text(&row["raw"]);
        let events = parse_timeline_events(raw);
        let summary = serde_json::to_value(summarize_timeline_events(&events)).unwrap();
        rows.push((raw.to_owned(), format!("{} {summary}", events.len()), format!("{} {}", row["events"], sorted(&row["summary"], &summary))));
        let mut wanted: Vec<_> = filters
            .iter()
            .map(|filter| TimelineEventFilter { tail: tail(filter), chat_id: filter["chatId"].as_i64(), outcome: outcome(filter), ..Default::default() })
            .collect();
        wanted.push(TimelineEventFilter { channel: TimelineChannel::from_name("lark"), ..Default::default() });
        wanted.push(TimelineEventFilter { kind: TimelineEventType::from_name("turn.completed"), ..Default::default() });
        for (at, filter) in wanted.iter().enumerate() {
            let want = positions(&row["filtered"][at]).into_iter().map(|at| events[at].clone()).collect::<Vec<_>>();
            rows.push((format!("{filter:?} {raw}"), format!("{:?}", filter_timeline_events(events.clone(), filter)), format!("{want:?}")));
        }
    }
    same("timelines", rows);
}

/// `value` with its keys in the order of `like`; summaries are never stored,
/// so only their contents count.
fn sorted(value: &Value, like: &Value) -> Value {
    let (Some(from), Some(order)) = (value.as_object(), like.as_object()) else { return value.clone() };
    let known = order.keys().filter(|key| from.contains_key(*key));
    let more = from.keys().filter(|key| !order.contains_key(*key));
    Value::Object(known.chain(more).map(|key| (key.clone(), from[key].clone())).collect())
}

#[test]
fn cron_files_are_read_as_recorded() {
    same(
        "cron",
        recorded("cron").iter().map(|row| {
            let got = match parse_cron_store_state(&row["input"], "Etc/UTC") {
                Ok(state) => serde_json::to_value(state).unwrap(),
                Err(error) => Value::from(format!("! {}", error.message())),
            };
            // `z` has no `.regex(pattern, message)`; the message is the same.
            let want = json::stringify(&row["out"]).replace(
                r#"\"origin\": \"string\",\n    \"code\": \"invalid_format\",\n    \"format\": \"regex\",\n    \"pattern\": \"/^[a-f0-9]{8}$/\""#,
                r#"\"code\": \"custom\""#,
            );
            (row["input"].to_string(), got, json::parse(&want).unwrap())
        }),
    );
}

#[test]
fn small_texts_are_made_as_recorded() {
    same(
        "locales",
        recorded("locales").iter().map(|row| {
            (text(&row[0]).to_owned(), tb_locale::normalize_locale(text(&row[0]), tb_engine_api::Locale::En).as_str().to_owned(), text(&row[1]).to_owned())
        }),
    );
    same(
        "obligations",
        recorded("obligations").iter().map(|row| {
            let [key, reference, content] = [0, 1, 2].map(|at| text(&row[at]));
            (content.to_owned(), crate::delivery_obligation_store::compute_obligation_id(key, reference, content), text(&row[3]).to_owned())
        }),
    );
    same(
        "bounded",
        recorded("bounded").iter().map(|row| {
            let got = crate::file_workflow::bound_archive_summary(text(&row[0]), row[1].as_u64().unwrap() as usize);
            (format!("{} {}", row[1], row[0]), sha256_hex(&got)[..12].to_owned(), text(&row[2]).to_owned())
        }),
    );
}

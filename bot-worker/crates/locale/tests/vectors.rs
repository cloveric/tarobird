//! Compares with results recorded from the original by
//! `bot-worker/vectors/locale.ts`.
use tb_js::hash::{Sha256Stream, hex, sha256};
use tb_js::json::{Value, ValueExt, parse};
use tb_locale::core_locale::{self as core, TranscriptionFailure};
use tb_locale::locale::{SUPPORTED_LANGUAGES, SUPPORTED_LOCALES, is_supported_locale, locale_bcp47, locale_intl_tag, locale_schema};
use tb_locale::{Arg, Locale, host_t, is_chinese_locale, normalize_locale};

const LANGUAGES: [Locale; 3] = [Locale::Zh, Locale::En, Locale::Ja];

fn vectors() -> Value {
    parse(include_str!("../../../vectors/locale.json")).expect("vectors")
}

fn texts(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(|part| part.as_str().unwrap()).collect()
}

#[test]
fn data_file_is_up_to_date() {
    let mut sources = Vec::new();
    for name in ["index.ts", "host-en.ts", "host-ja.ts"] {
        let path = format!("{}/../../../src/locales/{name}", env!("CARGO_MANIFEST_DIR"));
        sources.extend(std::fs::read_to_string(&path).expect(&path).replace("\r\n", "\n").into_bytes());
    }
    assert_eq!(hex(tb_locale::source_digest()), hex(&sha256(&sources)), "src/locales changed: run `npx tsx bot-worker/vectors/locale.ts`");
}

#[test]
fn every_message_matches() {
    let all = vectors();
    let mut messages: Vec<_> = tb_locale::messages().collect();
    messages.sort_unstable();
    assert_eq!(messages.len() as i64, all["table"].i64_prop("count").unwrap());
    let mut digest = Sha256Stream::default();
    for (key, ..) in messages {
        for language in LANGUAGES {
            digest.update(host_t(language, key, &[]));
            digest.update([0]);
        }
    }
    assert_eq!(digest.hex(), all["table"].str_prop("sha256").unwrap());
}

#[test]
fn placeholders_agree_in_every_language() {
    let placeholders = |text: &str| {
        let mut found: Vec<String> = tb_js::re!(r"\{\d+\}").find_iter(text).map(|caps| caps.at(0).to_owned()).collect();
        found.sort();
        found
    };
    for (key, en, ja) in tb_locale::messages() {
        assert_eq!(placeholders(key), placeholders(en), "{key}");
        assert_eq!(placeholders(key), placeholders(ja), "{key}");
    }
}

#[test]
fn tags_match() {
    let all = vectors();
    for case in all.arr_prop("tags").unwrap() {
        let tag = case.str_prop("tag");
        assert_eq!(normalize_locale(tag, Locale::En).as_str(), case.str_prop("normal").unwrap(), "{case}");
        assert_eq!(normalize_locale(tag, Locale::Zh).as_str(), case.str_prop("zh").unwrap(), "{case}");
        assert_eq!(is_chinese_locale(tag), case.bool_prop("chinese").unwrap(), "{case}");
        assert_eq!(is_supported_locale(tag), case.bool_prop("supported").unwrap(), "{case}");
        if let Some(tag) = tag {
            assert_eq!(locale_bcp47(tag), case.str_prop("bcp47").unwrap());
            assert_eq!(locale_intl_tag(tag), case.str_prop("intl").unwrap());
        }
        match locale_schema().parse_opt(case.prop("tag")) {
            Ok(parsed) => assert_eq!(parsed.as_ref(), case.prop("parsed"), "{case}"),
            Err(error) => assert_eq!(Some(error.message()), case.str_prop("error"), "{case}"),
        }
    }
    assert_eq!(SUPPORTED_LOCALES.map(Locale::as_str).to_vec(), texts(&all["locales"]));
    for (entry, expected) in SUPPORTED_LANGUAGES.iter().zip(all.arr_prop("languages").unwrap()) {
        let fields = [("code", entry.code.as_str()), ("bcp47", entry.bcp47), ("intl", entry.intl), ("nativeName", entry.native_name)];
        assert!(fields.iter().all(|(key, value)| expected.str_prop(key) == Some(value)), "{expected}");
    }
}

#[test]
fn calls_match() {
    for case in vectors().arr_prop("calls").unwrap() {
        let values: Vec<Arg> = case
            .arr_prop("values")
            .unwrap()
            .iter()
            .map(|value| match value {
                Value::Number(number) => number.as_f64().unwrap().into(),
                other => other.as_str().into(),
            })
            .collect();
        assert_eq!(host_t(case.str_prop("tag"), case.str_prop("key").unwrap(), &values), case.str_prop("out").unwrap(), "{case}");
    }
}

#[test]
fn macro_takes_any_locale_and_value() {
    let (name, missing): (String, Option<&str>) = ("ja".to_owned(), None);
    assert_eq!(host_t!(&name, "{0} 个配对用户，{1} 个白名单用户", 2, 5_usize), "ペアリング済み 2 名、許可リスト 5 名");
    assert_eq!(host_t!(None::<Locale>, "已停止。"), "已停止。");
    assert_eq!(host_t!(Some(Locale::En), "已停止。"), "Stopped.");
    assert_eq!(host_t!(tb_js::json!("de"), "已停止。"), "Stopped.");
    assert_eq!(host_t!("zh", "{0}/{1}/{2}/{3}", 1.5, &name, missing, String::from("x")), "1.5/ja/{2}/x");
}

#[test]
fn core_texts_match() {
    let all = vectors();
    for case in all.arr_prop("headers").unwrap() {
        let out = LANGUAGES.map(|locale| core::render_core_background_task_header(locale, case.str_prop("status")));
        assert_eq!(out.to_vec(), texts(&case["out"]), "{case}");
    }
    for case in all.arr_prop("failures").unwrap() {
        let reason = match case.str_prop("reason") {
            None => TranscriptionFailure::Unknown,
            Some("qingyu") => TranscriptionFailure::Qingyu,
            Some("converter") => TranscriptionFailure::Converter,
            Some("failed") => TranscriptionFailure::Failed,
            Some("empty") => TranscriptionFailure::Empty,
            Some("audio") => TranscriptionFailure::Audio,
            Some(other) => panic!("{other}"),
        };
        let out = LANGUAGES.map(|locale| core::render_core_audio_transcription_failure(locale, reason));
        assert_eq!(out.to_vec(), texts(&case["out"]), "{case}");
    }
    let rendered = all.obj_prop("core").unwrap();
    for (name, expected) in rendered {
        let out = LANGUAGES.map(|locale| match name.as_str() {
            "stopped" => core::render_core_stop_result(true, locale),
            "idle" => core::render_core_stop_result(false, locale),
            "queuedTaskSkipped" => core::render_core_queued_task_skipped(locale),
            "conversationQueueWait" => core::render_core_conversation_queue_wait(locale),
            "turnPoolWait" => core::render_core_turn_pool_wait(locale),
            "cronRuntimeMissing" => core::render_core_cron_runtime_missing(locale),
            "approvalExpired" => core::render_core_approval_expired(locale),
            "chatAccessDenied" => core::render_core_chat_access_denied(locale),
            "userAccessDenied" => core::render_core_user_access_denied(locale),
            "operatorAccessDenied" => core::render_core_operator_access_denied(locale),
            other => panic!("{other} is not ported"),
        });
        assert_eq!(out.to_vec(), texts(expected), "{name}");
    }
}

#[tokio::test]
async fn config_files_match() {
    let directory = std::env::temp_dir().join(format!("tb-locale-{}", tb_js::hash::uuid()));
    std::fs::create_dir(&directory).unwrap();
    for case in vectors().arr_prop("files").unwrap() {
        if let Some(text) = case.str_prop("text") {
            std::fs::write(directory.join("config.json"), text).unwrap();
        }
        assert_eq!(Some(&core::read_raw_core_config(&directory).await), case.obj_prop("raw"), "{case}");
        assert_eq!(core::resolve_core_locale(&directory).await.as_str(), case.str_prop("locale").unwrap(), "{case}");
    }
    std::fs::remove_dir_all(directory).unwrap();
}

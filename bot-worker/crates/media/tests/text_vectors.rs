//! Compares the text helpers with results recorded from the TypeScript by
//! `bot-worker/vectors/media-text.ts`.
use std::fmt::Debug;

use tb_engine_api::{EngineOverride, Locale, WebSource};
use tb_js::json::{Map, Value, ValueExt, parse, stringify};
use tb_js::{Res, json, obj};
use tb_media::codex_web_citations::{CodexWebCitationOptions, CodexWebSources, add_codex_web_sources, render_codex_web_citations};
use tb_media::message_normalizer::*;
use tb_media::shared::{cron_tags, delivery_tags, goal_clear_command, tool_tags};
use tb_media::{codex_file_citations, markdown_chunks, media_extensions, media_transcript, message_renderer};
use tb_state::usage_store::UsageTotals;

fn vectors(name: &str) -> Vec<Value> {
    let all = parse(include_str!("../../../vectors/media-text.json")).expect("vectors");
    all.arr_prop(name).unwrap_or_else(|| panic!("{name}")).clone()
}
fn text<'a>(case: &'a Value, name: &str) -> &'a str {
    case.str_prop(name).unwrap_or_else(|| panic!("{name} in {case}"))
}
/// `null` stands for the unchanged text.
fn expected<'a>(case: &'a Value, name: &str) -> &'a str {
    case.str_prop(name).unwrap_or_else(|| text(case, "text"))
}
fn locale(case: &Value) -> Locale {
    Locale::from_name(text(case, "locale")).unwrap()
}
#[track_caller]
fn same<T: PartialEq + Debug>(actual: T, expected: T, case: &Value) {
    assert_eq!(actual, expected, "for {}", stringify(case));
}
fn outcome<T: Into<Value>>(result: Res<T>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value.into() }),
        Err(error) => json!({ "error": format!("{}: {}", error.name(), error.message()) }),
    }
}

#[test]
fn tags_match() {
    for case in vectors("tagCases") {
        let input = text(&case, "text");
        let index = |index: usize| index as u64;
        same(
            delivery_tags::mask_markdown_code(input)
                .chars()
                .map(|ch| if ch == '\n' || ch == '\r' { ch } else { '.' })
                .filter(|ch| *ch != '.')
                .collect::<String>(),
            expected(&case, "masked").chars().filter(|ch| matches!(ch, '\n' | '\r')).collect(),
            &case,
        );
        // The mask keeps bytes instead of UTF-16 units; everything else is equal.
        same(delivery_tags::mask_markdown_code(input).replace(' ', ""), expected(&case, "masked").replace(' ', ""), &case);
        let files = delivery_tags::extract_delivery_tag_matches(input)
            .into_iter()
            .map(|found| json!({ "tag": found.tag, "path": found.path, "preferPhoto": found.prefer_photo, "index": index(found.index) }));
        same(Value::Array(files.collect()), case["files"].clone(), &case);
        same(delivery_tags::strip_delivery_tags(input).as_str(), expected(&case, "withoutFiles"), &case);
        same(delivery_tags::strip_delivery_tags_where(input, |found| found.prefer_photo).as_str(), expected(&case, "withoutImages"), &case);
        let pseudo =
            delivery_tags::extract_invalid_delivery_pseudo_tag_matches(input).into_iter().map(|found| json!({ "tag": found.tag, "index": index(found.index) }));
        same(Value::Array(pseudo.collect()), case["pseudo"].clone(), &case);
        same(delivery_tags::strip_invalid_delivery_pseudo_tags(input).as_str(), expected(&case, "withoutPseudo"), &case);
        let tools = tool_tags::extract_core_tool_tag_matches(input)
            .into_iter()
            .map(|found| json!({ "tag": found.tag, "payload": found.payload, "index": index(found.index) }));
        same(Value::Array(tools.collect()), case["tools"].clone(), &case);
        same(tool_tags::strip_core_tool_tags(input).as_str(), expected(&case, "withoutTools"), &case);
        let cron = cron_tags::extract_cron_add_tag_matches(input)
            .into_iter()
            .map(|found| json!({ "tag": found.tag, "payload": found.payload, "index": index(found.index) }));
        same(Value::Array(cron.collect()), case["cron"].clone(), &case);
        same(cron_tags::strip_cron_add_tags(input).as_str(), expected(&case, "withoutCron"), &case);
    }
    for case in vectors("payloads") {
        let raw = text(&case, "raw");
        let parsed = tool_tags::parse_core_tool_tag_payload(raw).map(|found| json!({ "name": found.name, "payload": found.payload }));
        same(outcome(parsed), case["parsed"].clone(), &case);
        same(tool_tags::is_malformed_core_widget_directive(raw), case["widget"] == true, &case);
        same(tool_tags::is_malformed_core_attachment_directive(raw), case["attachment"] == true, &case);
    }
    for case in vectors("goals") {
        let action = text(&case, "action");
        same(goal_clear_command::is_goal_clear_action(action, false), case["plain"] == true, &case);
        same(goal_clear_command::is_goal_clear_action(action, true), case["native"] == true, &case);
    }
}

#[test]
fn markdown_chunks_match() {
    for case in vectors("chunks") {
        let out: Vec<Value> = [1, 9, 24, 60].map(|limit| outcome(markdown_chunks::chunk_markdown(text(&case, "text"), limit))).to_vec();
        same(&out, case.arr_prop("out").unwrap(), &case);
    }
    assert_eq!(outcome(markdown_chunks::chunk_markdown("abc", 0)), vectors("badLimits")[0]);
}

#[test]
fn file_citations_match() {
    for case in vectors("annotations") {
        for (name, streaming) in [("final", false), ("streaming", true)] {
            same(codex_file_citations::render_codex_file_citations(text(&case, "text"), locale(&case), streaming).as_str(), expected(&case, name), &case);
        }
    }
}

fn web_sources(list: &Value) -> Vec<WebSource> {
    let read = |source: &Value| WebSource {
        url: text(source, "url").to_owned(),
        title: source.str_prop("title").map(str::to_owned),
        ref_id: source.str_prop("refId").map(str::to_owned),
    };
    list.as_array().unwrap().iter().map(read).collect()
}
fn entries(sources: Option<CodexWebSources>) -> Value {
    let Some(sources) = sources else { return Value::Null };
    let entry = |(id, source): &(String, _)| {
        let source: &Option<tb_media::codex_web_citations::KnownSource> = source;
        json!([id, source.as_ref().map(|source| obj! { "url": source.url.clone(), "title" ?: source.title.clone() })])
    };
    Value::Array(sources.entries().iter().map(entry).collect())
}
/// JavaScript lists number-like names first; nothing depends on the order.
fn sorted(value: &Value) -> Value {
    let mut list = value.as_array().cloned().unwrap_or_default();
    list.sort_by_key(|entry| entry[0].as_str().map(str::to_owned));
    Value::Array(list)
}

#[test]
fn web_citations_match() {
    let lists = vectors("sources");
    let known = add_codex_web_sources(None, Some(&web_sources(&lists[1]["list"])));
    for case in &lists {
        let list = web_sources(&case["list"]);
        same(sorted(&entries(add_codex_web_sources(None, Some(&list)))), sorted(&case["out"]), case);
        same(sorted(&entries(add_codex_web_sources(known.as_ref(), Some(&list)))), sorted(&case["again"]), case);
    }
    let links = add_codex_web_sources(None, Some(&web_sources(&lists[0]["list"])));
    for (index, case) in vectors("urlLinks").iter().enumerate() {
        let input = format!("\u{e200}cite\u{e202}u{index}\u{e201}");
        let options = CodexWebCitationOptions { sources: links.as_ref(), ..Default::default() };
        same(render_codex_web_citations(&input, Locale::En, options).as_str(), text(case, "out"), case);
    }
    for case in vectors("citations") {
        let render = |options| render_codex_web_citations(text(&case, "text"), locale(&case), options);
        let sources = known.as_ref();
        same(render(CodexWebCitationOptions { sources, ..Default::default() }).as_str(), expected(&case, "final"), &case);
        same(render(CodexWebCitationOptions { sources, streaming: true, ..Default::default() }).as_str(), expected(&case, "streaming"), &case);
        same(render(CodexWebCitationOptions { sources, preserve_unresolved: true, ..Default::default() }).as_str(), expected(&case, "kept"), &case);
        same(render(CodexWebCitationOptions::default()).as_str(), expected(&case, "none"), &case);
    }
}

#[test]
fn transcripts_and_messages_match() {
    for case in vectors("names") {
        let name = text(&case, "name");
        same(media_extensions::has_transcribable_audio_extension(name), case["audio"] == true, &case);
        same(media_extensions::has_transcribable_video_extension(name), case["video"] == true, &case);
    }
    for case in vectors("transcripts") {
        let (name, input) = (text(&case, "name"), text(&case, "text"));
        same(media_transcript::format_bridge_media_transcript(name, input).as_str(), text(&case, "full"), &case);
        for part in case.arr_prop("partial").unwrap() {
            let failed: Vec<i64> = part["failed"].as_array().unwrap().iter().map(|chunk| chunk.as_i64().unwrap()).collect();
            let out = media_transcript::format_bridge_partial_media_transcript(name, input, &failed, part.i64_prop("total").unwrap());
            same(out.as_str(), text(part, "out"), part);
        }
    }
    let error = media_transcript::partial_media_transcription_error("x".into(), vec![1, 3], 4);
    assert_eq!(error.message(), parse(include_str!("../../../vectors/media-text.json")).unwrap()["partialError"]);
    for case in vectors("messages") {
        let locale = locale(&case);
        for entry in case.arr_prop("usage").unwrap() {
            let usage = &entry["usage"];
            let number = |name: &str| usage.f64_prop(name).unwrap();
            let totals = UsageTotals {
                estimated_cost_usd: usage.f64_prop("estimatedCostUsd"),
                estimate_rates_date: usage.str_prop("estimateRatesDate").map(str::to_owned),
                estimated_request_count: usage.f64_prop("estimatedRequestCount"),
                reported_cost_request_count: usage.f64_prop("reportedCostRequestCount"),
                unpriced_request_count: usage.f64_prop("unpricedRequestCount"),
                total_input_tokens: number("totalInputTokens"),
                total_output_tokens: number("totalOutputTokens"),
                total_cached_tokens: number("totalCachedTokens"),
                total_cost_usd: number("totalCostUsd"),
                request_count: number("requestCount"),
                unmetered_request_count: usage.f64_prop("unmeteredRequestCount"),
                last_updated_at: text(usage, "lastUpdatedAt").to_owned(),
            };
            same(message_renderer::render_usage_message(&totals, locale).as_str(), text(entry, "out"), entry);
        }
        let reset = [false, true].map(|repaired| Value::from(message_renderer::render_session_reset_message(repaired, locale)));
        same(&reset[..], &case.arr_prop("reset").unwrap()[..], &case);
        same(message_renderer::render_unauthorized_message(locale).as_str(), text(&case, "unauthorized"), &case);
        same(message_renderer::render_single_chat_locked_message(locale).as_str(), text(&case, "locked"), &case);
        same(message_renderer::render_pairing_message("AB12CD", locale).as_str(), text(&case, "pairing"), &case);
    }
}

fn incoming(raw: &Value) -> IncomingMessage {
    let string = |name: &str| raw.str_prop(name).map(str::to_owned);
    let resource = |resource: &Value| ResourceDescriptor {
        kind: text(resource, "type").to_owned(),
        file_key: resource.str_prop("fileKey").map(str::to_owned),
        file_name: resource.str_prop("fileName").map(str::to_owned),
        file_size: resource.prop("fileSize").cloned(),
        mime: resource.str_prop("mime").map(str::to_owned),
        recording: resource.bool_prop("recording"),
    };
    IncomingMessage {
        native_review_admission: raw.str_prop("reviewAdmission") == Some("native"),
        teamwork_turn: raw.prop("teamworkTurn").cloned(),
        teamwork_background: raw.bool_prop("teamworkBackground") == Some(true),
        bot_source: raw.prop("botSource").cloned(),
        agent_bus: raw.prop("agentBus").cloned(),
        group_discussion: raw.prop("groupDiscussion").cloned(),
        group_schedule: raw.prop("groupSchedule").cloned(),
        group_task: raw.prop("groupTask").map(|task| GroupTaskTurn {
            id: text(task, "id").to_owned(),
            member_conversation_id: text(task, "memberConversationId").to_owned(),
            controller: Default::default(),
        }),
        workspace_override: string("workspaceOverride"),
        message_id: text(raw, "messageId").to_owned(),
        chat_id: text(raw, "chatId").to_owned(),
        chat_type: text(raw, "chatType").to_owned(),
        chat_mode: raw.str_prop("chatMode").and_then(ChatMode::from_name),
        chat_name: string("chatName"),
        sender_id: text(raw, "senderId").to_owned(),
        sender_name: string("senderName"),
        thread_id: string("threadId"),
        root_id: string("rootId"),
        reply_to_message_id: string("replyToMessageId"),
        content: string("content"),
        asr_routing_text: string("asrRoutingText"),
        raw_content_type: string("rawContentType"),
        resources: raw.arr_prop("resources").map(|list| list.iter().map(resource).collect()).unwrap_or_default(),
        mentions: raw.arr_prop("mentions").cloned().unwrap_or_default(),
        mention_all: raw.bool_prop("mentionAll") == Some(true),
        mentioned_bot: raw.bool_prop("mentionedBot") == Some(true),
        ..IncomingMessage::default()
    }
}

/// The object of the original, without the order of its keys.
fn plain(message: NormalizedBridgeMessage) -> Value {
    assert!(message.engine_override.is_none_or(|_: EngineOverride| false) && message.reply_context.is_none() && message.goal_objective.is_none());
    let attachment = |found: NormalizedAttachment| {
        let mut out = obj! { "kind": found.kind.as_str(), "fileKey": found.file_key, "fileName" ?: found.file_name, "mime" ?: found.mime, "recording" ?: found.recording };
        if let (Some(size), Value::Object(out)) = (found.file_size, &mut out) {
            out.insert("fileSize".into(), tb_js::json::parse(&tb_js::json::number_text(size)).unwrap());
        }
        out
    };
    obj! {
        "reviewAdmission" ?: message.native_review_admission.then_some("native"),
        "teamworkTurn" ?: message.teamwork_turn, "teamworkBackground" ?: message.teamwork_background.then_some(true),
        "botSource" ?: message.bot_source, "agentBus" ?: message.agent_bus, "groupDiscussion" ?: message.group_discussion, "groupSchedule" ?: message.group_schedule,
        "groupTask" ?: message.group_task.map(|task| json!({ "id": task.id, "memberConversationId": task.member_conversation_id })),
        "workspaceOverride" ?: message.workspace_override,
        "messageId": message.message_id, "chatId": message.chat_id, "chatMode" ?: message.chat_mode.map(ChatMode::as_str), "chatName" ?: message.chat_name,
        "threadId" ?: message.thread_id, "replyToMessageId" ?: message.reply_to_message_id, "senderId": message.sender_id, "senderName" ?: message.sender_name,
        "bridgeChatId": message.bridge_chat_id, "bridgeAccessChatId": message.bridge_access_chat_id, "bridgeUserId": message.bridge_user_id, "bridgeChatType": message.bridge_chat_type.as_str(),
        "conversationKey": message.conversation_key, "accessConversationKey": message.access_conversation_key, "text": message.text, "asrRoutingText" ?: message.asr_routing_text,
        "mentions": message.mentions, "attachments": message.attachments.into_iter().map(attachment).collect::<Vec<_>>(),
    }
}
fn by_key(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|key| (key.clone(), by_key(&map[key]))).collect::<Map<_, _>>())
        }
        Value::Array(list) => Value::Array(list.iter().map(by_key).collect()),
        other => other.clone(),
    }
}

#[test]
fn normalized_messages_match() {
    for case in vectors("normalized") {
        for (name, require_mention) in [("mention", true), ("open", false)] {
            let out = normalize_core_message(incoming(&case["raw"]), require_mention).map_or(Value::Null, plain);
            same(by_key(&out), by_key(&case[name]), &case["raw"]);
        }
    }
    for case in vectors("ids") {
        same(Some(stable_core_numeric_id(text(&case, "text"))), case.i64_prop("id"), &case);
    }
    for case in vectors("keys") {
        same(core_access_conversation_key_from_conversation_key(text(&case, "key")).as_str(), text(&case, "access"), &case);
        same(Some(core_access_chat_id_from_conversation_key(text(&case, "key"))), case.i64_prop("id"), &case);
    }
    for case in vectors("threads") {
        let mode = case.str_prop("mode").and_then(ChatMode::from_name);
        let thread = core_session_thread_id_for_message(text(&case, "type"), case.str_prop("thread"), mode);
        // An empty thread counts as none wherever the result is used.
        same(thread.filter(|thread| !thread.is_empty()), case.str_prop("out").filter(|thread| !thread.is_empty()), &case);
    }
    let built = [
        build_core_conversation_key("c", None),
        build_core_conversation_key("c", Some("t")),
        build_core_conversation_key("c", Some("")),
        build_core_group_task_key("c", "m", "t"),
    ];
    assert_eq!(vectors("built"), built.map(Value::from));
}

/// Long replies must cost about the same as in the original, which needs a few
/// milliseconds for each of these.
#[test]
fn long_text_stays_fast() {
    let started = std::time::Instant::now();
    let long = [
        "> ".repeat(60_000),
        "`".repeat(200_000),
        "```\n".repeat(50_000),
        "[send-file:/a".repeat(200) + &"x".repeat(200_000),
        "[tool:{\"a\":".repeat(300) + &"x".repeat(100_000),
        "\n \t ".repeat(50_000),
        "普通文字，".repeat(60_000),
        ":codex-followup[a".repeat(300) + &"y".repeat(100_000),
        "\u{e200}cite\u{e202}".repeat(3_000),
    ];
    for input in &long {
        for mask in [
            delivery_tags::strip_delivery_tags(input),
            delivery_tags::strip_invalid_delivery_pseudo_tags(input),
            tool_tags::strip_core_tool_tags(input),
            cron_tags::strip_cron_add_tags(input),
        ] {
            assert!(mask.len() <= input.len());
        }
        let _ = codex_file_citations::render_codex_file_citations(input, Locale::En, true);
        let _ = render_codex_web_citations(input, Locale::En, CodexWebCitationOptions::default());
        let _ = markdown_chunks::chunk_markdown(input, 4000);
        let _ = markdown_chunks::chunk_markdown(input, 100);
    }
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}

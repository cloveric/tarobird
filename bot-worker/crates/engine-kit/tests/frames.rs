//! Replays the results that bot-worker/vectors/kit-frames.ts recorded from the
//! TypeScript original.
mod common;

use common::{Check, TempDir, vectors};
use tb_engine_api::SideAttachment;
use tb_engine_kit::custom_acp_agents::{
    Utf8LineDecoder, custom_agents_file, is_valid_acp_json_rpc_response, parse_acp_initialize_capabilities, read_custom_agent_by_id, read_custom_agents_file,
};
use tb_engine_kit::generated_files::{append_unique_send_image_tag, extract_generated_image_path};
use tb_engine_kit::side_attachments::{AttachmentMode, side_attachment_prompt, side_attachment_prompt_with};
use tb_engine_kit::thread_writer_lock::{ThreadWriterLockHolder, describe_lock_holder_app, render_thread_writer_lock_diagnosis};
use tb_engine_kit::turn_env::merge_allowed_turn_extra_env;
use tb_engine_kit::{BoundedJsonlDecoder, Env, StdoutLineBuffer, Utf8Decoder};
use tb_js::json::ValueExt;
use tb_js::{JsError, Value, json};

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

#[test]
fn streams_are_cut_like_the_original() {
    let recorded = vectors("kit-frames");
    let mut check = Check::default();
    for (index, row) in list(&recorded["streams"]).iter().enumerate() {
        let [wire, cuts, texts, max, frames, buffered, pending, utf8_lines] = list(row) else { panic!() };
        let wire = tb_js::hash::from_hex(wire.as_str().unwrap()).unwrap();
        let mut start = 0;
        let chunks: Vec<&[u8]> = list(cuts)
            .iter()
            .map(|cut| {
                let end = cut.as_u64().unwrap() as usize;
                &wire[std::mem::replace(&mut start, end)..end]
            })
            .collect();

        let mut decoder = Utf8Decoder::new();
        let mut actual: Vec<String> = chunks.iter().map(|chunk| decoder.write(chunk)).collect();
        actual.push(decoder.end());
        check.same(&format!("text {index}"), json!(actual), texts);

        let mut lines = StdoutLineBuffer::new(|text| text.starts_with("{\""));
        let states: Vec<Value> = actual
            .iter()
            .map(|text| {
                let done = lines.push(text);
                json!([done, lines.pending_length(), lines.has_structured_prefix()])
            })
            .collect();
        check.same(&format!("lines {index}"), json!(states), buffered);
        check.same(&format!("pending {index}"), json!(lines.take_pending()), pending);

        let mut decoder = BoundedJsonlDecoder::new(max.as_u64().unwrap() as usize, || JsError::new("overflow"));
        let mut actual = Vec::new();
        for chunk in &chunks {
            let (records, result) = decoder.records(chunk);
            actual.push(json!([records, result.is_err()]));
            if result.is_err() {
                break;
            }
        }
        if !actual.last().is_some_and(|frame| frame[1] == true) {
            let rest = decoder.end();
            actual.push(json!([rest.as_ref().map_or(&[][..], Vec::as_slice), rest.is_err()]));
        }
        check.same(&format!("frames {index}"), json!(actual), frames);

        let mut decoder = Utf8LineDecoder::new();
        let mut actual: Vec<Vec<String>> = chunks.iter().map(|chunk| decoder.push(chunk)).collect();
        actual.push(decoder.flush());
        check.same(&format!("utf8 lines {index}"), json!(actual), utf8_lines);
    }
    check.finish(3000);
}

#[test]
fn acp_messages_are_checked_like_the_original() {
    let recorded = vectors("kit-frames");
    let mut check = Check::default();
    for row in list(&recorded["messages"]) {
        check.same("message", json!(is_valid_acp_json_rpc_response(&row[0])), &row[1]);
    }
    for row in list(&recorded["initialized"]) {
        match parse_acp_initialize_capabilities(&row[0]) {
            Ok(capabilities) => {
                assert!(row[2].is_null(), "{row}");
                check.same("capabilities", json!(capabilities), &row[1]);
            }
            Err(_) => assert!(!row[2].is_null(), "{row}"),
        }
    }
    let host = TempDir::new("agents");
    for row in list(&recorded["files"]) {
        let [content, missing, expected, error] = list(row) else { panic!() };
        let file = custom_agents_file(&host.text());
        if missing == false {
            let text = content.as_str().map_or_else(|| tb_js::json::stringify(content), str::to_owned);
            std::fs::write(&file, text).unwrap();
        }
        match read_custom_agents_file(&host.text()) {
            Ok(agents) => check.same("agents", agents, expected),
            Err(failure) => check.same("agents", json!([failure.name(), failure.message()]), error),
        }
        if let Some(first) = expected.arr_prop("agents").and_then(|agents| agents.first()) {
            let id = first["id"].as_str().unwrap();
            let found = read_custom_agent_by_id(&host.text(), id).unwrap().unwrap();
            assert_eq!(
                (json!(found.name), json!(found.args), json!(found.executable)),
                (first["name"].clone(), first["args"].clone(), first["executable"].clone())
            );
            assert_eq!(read_custom_agent_by_id(&host.text(), "agent-9").unwrap(), None);
        }
    }
    check.finish(35);
}

#[test]
fn prompts_and_texts_match_the_original() {
    let recorded = vectors("kit-frames");
    let mut check = Check::default();
    for row in list(&recorded["prompts"]) {
        let [text, files, mode, fence, prompt] = list(row) else { panic!() };
        let name = |file: &Value, key: &str| file[key].as_str().unwrap().to_owned();
        let kind = |value: &Value| match value.as_str().unwrap() {
            "image" => "image",
            "text" => "text",
            _ => "binary",
        };
        let files: Vec<_> = list(files)
            .iter()
            .map(|file| SideAttachment {
                attachment_id: name(file, "id"),
                path: name(file, "path"),
                name: name(file, "name"),
                mime: name(file, "mime"),
                size: file["size"].as_u64().unwrap(),
                kind: kind(&file["kind"]),
                text: file.str_prop("text").map(str::to_owned),
                partial: file.get("partial").is_some_and(|partial| partial == true),
            })
            .collect();
        let native: &'static [&'static str] = match list(&mode["native"]).iter().map(kind).collect::<Vec<_>>()[..] {
            [] => &[],
            ["image"] => &["image"],
            ["image", "text"] => &["image", "text"],
            ["binary"] => &["binary"],
            _ => panic!("{mode}"),
        };
        let mode = AttachmentMode { paths: mode["paths"] == true, native };
        let text = text.as_str().unwrap();
        check.same("prompt", json!(side_attachment_prompt_with(text, &files, mode, fence.as_str().unwrap())), prompt);
        assert_eq!(side_attachment_prompt(text, &files, mode).len(), prompt.as_str().unwrap().len());
    }
    for row in list(&recorded["images"]) {
        check.same("image", json!(extract_generated_image_path(&row[0])), &row[1]);
    }
    for row in list(&recorded["tags"]) {
        check.same("tag", json!(append_unique_send_image_tag(row[0].as_str().unwrap(), row[1].as_str().unwrap())), &row[2]);
    }
    for row in list(&recorded["commands"]) {
        check.same("holder app", json!(describe_lock_holder_app(row[0].as_str().unwrap())), &row[1]);
    }
    for row in list(&recorded["holders"]) {
        let holder = row[0].as_object().map(|holder| ThreadWriterLockHolder {
            pid: holder["pid"].as_u64().unwrap() as u32,
            command: None,
            is_own_child: holder["isOwnChild"] == true,
            app_label: holder.get("command").and_then(Value::as_str).and_then(describe_lock_holder_app),
        });
        check.same("diagnosis", json!(render_thread_writer_lock_diagnosis(holder.as_ref())), &row[1]);
    }
    for row in list(&recorded["turnEnvs"]) {
        let pairs = |value: &Value| -> Option<Vec<(String, String)>> {
            Some(value.as_object()?.iter().map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned())).collect())
        };
        let base: Env = pairs(&row[0]).unwrap().into_iter().collect();
        let merged = merge_allowed_turn_extra_env(&base, pairs(&row[1]).as_deref());
        check.same("turn env", json!(merged.iter().collect::<Vec<_>>()), &row[2]);
    }
    check.finish(170);
}

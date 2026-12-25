//! Recorded results of `vectors/core-message.ts`.
use serde::Deserialize;
use tb_core_api::FetchedMessage;
use tb_media::message_normalizer::{IncomingMessage, NormalizedBridgeMessage, ResourceDescriptor, normalize_core_message};

use crate::message_handler::batch::{announces_upcoming_core_attachment, merge_batched_texts};
use crate::message_handler::queue::{QueueEscape, parse_core_queue_escape, strip_core_queue_prefix};
use crate::message_handler::summarize_core_fetched_message;
use crate::message_handler::testing::message;
use crate::shared_turn::is_whole_response_file_block_text;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vectors {
    announcements: Vec<Announcement>,
    escapes: Vec<Escape>,
    batches: Vec<Batch>,
    quotes: Vec<Quote>,
    file_blocks: Vec<FileBlock>,
}

#[derive(Deserialize)]
struct Announcement {
    text: String,
    announces: bool,
}
#[derive(Deserialize)]
struct Escape {
    text: String,
    escape: Option<String>,
    stripped: String,
}
#[derive(Deserialize)]
struct Batch {
    members: Vec<Member>,
    merged: String,
}
#[derive(Deserialize)]
struct Member {
    content: String,
    files: Vec<Vec<String>>,
}
#[derive(Deserialize)]
struct Quote {
    content: String,
    summary: String,
}
#[derive(Deserialize)]
struct FileBlock {
    text: String,
    whole: bool,
}

fn normalized(member: &Member) -> NormalizedBridgeMessage {
    let resource = |file: &Vec<String>| ResourceDescriptor {
        kind: file[0].clone(),
        file_key: Some(file[1].clone()),
        file_name: file.get(2).cloned(),
        ..Default::default()
    };
    let message = IncomingMessage { resources: member.files.iter().map(resource).collect(), ..message("m", &member.content) };
    normalize_core_message(message, false).unwrap()
}

#[test]
fn text_rules_agree_with_the_original() {
    let vectors: Vectors = serde_json::from_str(include_str!("../../../../../vectors/core-message.json")).unwrap();
    for Announcement { text, announces } in &vectors.announcements {
        assert_eq!(announces_upcoming_core_attachment(text), *announces, "{text:?}");
    }
    for Escape { text, escape, stripped } in &vectors.escapes {
        let kind = parse_core_queue_escape(text).map(|escape| if escape == QueueEscape::Bare { "bare" } else { "payload" });
        assert_eq!(kind, escape.as_deref(), "{text:?}");
        assert_eq!(strip_core_queue_prefix(text), *stripped, "{text:?}");
    }
    for Batch { members, merged } in &vectors.batches {
        let members: Vec<NormalizedBridgeMessage> = members.iter().map(normalized).collect();
        assert_eq!(merge_batched_texts(&members), *merged);
    }
    for Quote { content, summary } in vectors.quotes {
        let message = FetchedMessage { message_id: "m".into(), content: Some(content.clone()), ..Default::default() };
        assert_eq!(summarize_core_fetched_message(&message), summary, "{content:?}");
    }
    for FileBlock { text, whole } in &vectors.file_blocks {
        assert_eq!(is_whole_response_file_block_text(text), *whole, "{text:?}");
    }
}

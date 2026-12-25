//! `src/core/card-delivery.ts`. The App shows an answer of any length in one
//! card, so there are no continuation cards.
use tb_cards::card_renderer::normalize_core_markdown;
use tb_core_api::{Card, Channel, SendInput, SendOptions};
use tb_engine_api::Locale;
use tb_js::string::trim;
use tb_js::{JsError, Res};
use tb_locale::host_t;

use crate::redaction::redact_core_error_detail;

pub struct CardWithFallback<'a> {
    pub channel: &'a Channel,
    pub chat_id: &'a str,
    pub card: Card,
    pub fallback_text: &'a str,
    pub options: SendOptions,
    pub locale: Locale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentCard {
    pub message_id: String,
    pub fallback: bool,
}

pub async fn send_core_card_with_fallback(input: CardWithFallback<'_>) -> Res<SentCard> {
    match input.channel.send(input.chat_id, SendInput::Card(input.card), input.options.clone()).await {
        Ok(message_id) => Ok(SentCard { message_id, fallback: false }),
        Err(error) => {
            let text = render_core_card_fallback_text(input.fallback_text, input.locale, &error);
            let message_id = input.channel.send(input.chat_id, SendInput::Text(text), input.options).await?;
            Ok(SentCard { message_id, fallback: true })
        }
    }
}

pub fn render_core_card_fallback_text(fallback_text: &str, locale: Locale, error: &JsError) -> String {
    let hint = host_t!(locale, "卡片显示异常，回复已改用纯文本显示。可在主机运行状态中查看详情。");
    let detail = if error.message().is_empty() { String::new() } else { host_t!(locale, "\n\n详情：{0}", redact_core_error_detail(error)) };
    let text = normalize_core_markdown(fallback_text);
    let parts: Vec<&str> = [trim(&text), &hint].into_iter().filter(|part| !part.is_empty()).collect();
    parts.join("\n\n") + &detail
}

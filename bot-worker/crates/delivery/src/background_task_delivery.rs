//! `src/core/background-task-delivery.ts`
use tb_cards::background_task_notice::{background_task_body, background_task_context};
use tb_cards::card_renderer::{BackgroundNotice, render_core_notification_card};
use tb_cards::scoped_run_presentation::finish_scoped_run_presentation;
use tb_core_api::{Card, Channel};
use tb_engine_api::{Locale, TaskNotification};
use tb_js::{Res, Value};
use tb_locale::background_task_header::render_background_task_header;

use crate::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use crate::delivery::{DeliverResponse, deliver_core_response, reply_options};

/// Whose background card a report belongs to.
struct ScopedRunTarget {
    channel: Channel,
    conversation_key: String,
    reply_to: Option<String>,
}

/// `conversationKey ? await finishScopedRunPresentation(…) : false`
async fn finish(target: Option<&ScopedRunTarget>, event: &TaskNotification, confirmed: bool) -> Res<bool> {
    match target {
        Some(target) => Ok(finish_scoped_run_presentation(&target.channel, &target.conversation_key, target.reply_to.as_deref(), event, confirmed).await),
        None => Ok(false),
    }
}

/// Choice/attachment continuations use the same App report surface as messages.
/// Oversize bodies and file directives keep the established delivery fallback.
pub async fn deliver_background_task_response(input: DeliverResponse, event: &TaskNotification, locale: Locale) -> Res {
    let conversation_key = input.conversation_key.clone().filter(|key| !key.is_empty());
    let target =
        conversation_key.map(|conversation_key| ScopedRunTarget { channel: input.channel.clone(), conversation_key, reply_to: input.reply_to.clone() });
    let delivered = deliver(input, event, locale, target.as_ref()).await;
    if delivered.is_err() {
        let sealed = TaskNotification { suppress_user_delivery: Some(true), ..event.clone() };
        let _ = finish(target.as_ref(), &sealed, false).await;
    }
    delivered
}

async fn deliver(mut input: DeliverResponse, event: &TaskNotification, locale: Locale, target: Option<&ScopedRunTarget>) -> Res {
    if event.suppress_user_delivery == Some(true) || event.settles_current_turn == Some(true) {
        finish(target, event, true).await?;
        return Ok(());
    }
    let body = background_task_body(event, locale);
    let status = event.status.as_deref();
    let card = event.origin.zip(background_task_context(event.origin, locale)).and_then(|(origin, context)| {
        let notice = BackgroundNotice {
            origin,
            context,
            status: if event.reason.as_deref() == Some("engine_exit") { Some("interrupted".to_owned()) } else { event.status.clone() },
            command_output: event.content_kind.as_deref() == Some("command_output"),
            conversation_work: false,
        };
        render_core_notification_card(&render_background_task_header(locale, status), &body, locale, Some(&notice))
    });
    let Some(mut card) = card else {
        let delivery = deliver_core_response(input).await?;
        finish(target, event, delivery.ok).await?;
        return Ok(());
    };
    let fallback_text = std::mem::replace(&mut input.text, body);
    input.send_text = false;
    let (channel, chat_id, options) = (input.channel.clone(), input.chat_id.clone(), reply_options(input.reply_to.as_deref(), input.reply_in_thread));
    let delivery = deliver_core_response(input).await?;
    if finish(target, event, delivery.ok).await? {
        return Ok(());
    }
    if !delivery.ok
        && let Some(Value::Object(task)) = card.get_mut("appBackgroundTask")
    {
        task.insert("delivery".to_owned(), "unconfirmed".into());
    }
    let card = CardWithFallback { channel: &channel, chat_id: &chat_id, card: Card::from(card), fallback_text: &fallback_text, options, locale };
    send_core_card_with_fallback(card).await.map(|_| ())
}

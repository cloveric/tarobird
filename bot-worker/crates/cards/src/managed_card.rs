//! `src/core/managed-card.ts`: a card that was sent and is updated in place.
//!
//! The App updates any message, so the parts for Feishu's card objects are
//! gone: element updates, and the pause that let a card settle after a click.
use tb_core_api::{Card, Channel, ManagedCard, SendInput, SendOptions};
use tb_js::Res;
use tb_js::promise::{LocalFuture, spawn_quiet};

/// `None` when the card could not be sent and the caller uses another message.
/// Fails only when the App connection is stopping.
pub async fn send_managed_card(channel: &Channel, chat_id: &str, card: Card, options: SendOptions) -> Res<Option<ManagedCard>> {
    match channel.send(chat_id, SendInput::Card(card), options).await {
        Ok(message_id) => Ok(Some(ManagedCard::new(message_id))),
        Err(error) if error.message() == "gateway_stopped" => Err(error),
        Err(_) => Ok(None),
    }
}

/// Whether the update arrived. Updates of one card run one after another, in
/// the order of the calls: the update has its place as soon as this returns,
/// whether or not the result is awaited. `run_plan_refresh`: see
/// `CoreChannel::update_card`.
pub fn update_managed_card(channel: &Channel, handle: &ManagedCard, card: Card, run_plan_refresh: bool) -> impl Future<Output = bool> + 'static {
    let (channel, target) = (channel.clone(), handle.0.clone());
    let update = handle.0.updates.push(async move {
        target.sequence.set(target.sequence.get() + 1);
        Ok(channel.update_card(&target.message_id, card, run_plan_refresh).await.is_ok())
    });
    async move { update.await.unwrap_or(false) }
}

/// Schedules the last update of a card the user just clicked and returns at
/// once. `on_failure` runs when it did not arrive, for example to send a fresh
/// notice instead; its own failure is ignored.
pub fn settle_then_update_managed_card(
    channel: &Channel,
    handle: &ManagedCard,
    card: Card,
    on_failure: Option<Box<dyn FnOnce() -> LocalFuture<'static, Res>>>,
) {
    let updated = update_managed_card(channel, handle, card, false);
    spawn_quiet(async move {
        if !updated.await
            && let Some(on_failure) = on_failure
        {
            on_failure().await?;
        }
        Ok(())
    });
}

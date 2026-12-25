//! `src/client-protocol/bot-message-delivery.ts`
/// Gateway capability (issue #62): this worker can merge a signed Bot message
/// into the live turn of the same conversation. Advertised by Codex, Claude
/// Code, OMP and Antigravity workers; every other worker keeps queueing Bot
/// messages.
pub const BOT_MESSAGE_STEER_CAPABILITY: &str = "bot-messages.steer.v1";
/// Engines whose adapters natively append input to a running turn. Others
/// (Pi, Kimi, DeepSeek…) never steer a Bot message, even when their adapter has
/// an owner-only steering path.
pub const BOT_MESSAGE_STEER_ENGINES: [&str; 5] = ["codex", "claude", "omp", "antigravity", "opencode"];

pub fn supports_bot_message_steer_engine(engine: &str) -> bool {
    BOT_MESSAGE_STEER_ENGINES.contains(&engine)
}

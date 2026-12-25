//! `src/client-protocol/voice-settings.ts`
use tb_js::{schema, z};

pub const VOICE_POLICY_CAPABILITY: &str = "integrations.voice-policy.v2";

schema! {
    pub fn voice_routing_mode_schema() = z::choice(["local", "cloud", "auto"]);
}

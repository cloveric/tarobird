//! `src/client-protocol/routes.ts`
use tb_js::{schema, z};

schema! {
    pub fn route_name_schema() = z::choice(["Tailscale", "Direct", "VPS", "Cloudflare"]);
}

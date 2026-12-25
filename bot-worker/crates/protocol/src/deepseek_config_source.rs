//! `src/state/deepseek-config-source.ts`
use tb_js::{schema, z};

schema! {
    pub fn deepseek_config_source_schema() = z::choice(["web", "desktop"]);
}

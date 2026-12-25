//! `src/core/account-card.ts`
//!
//! The App connection never names a Feishu app (`runtime.appInfo`), so the card
//! always shows the values for an unknown one.
use tb_engine_api::Locale;
use tb_js::path::basename;
use tb_js::string::trim;
use tb_js::{Value, re};
use tb_locale::host_t;

use crate::elements::{PADDING, markdown, node, vertical_body};

pub fn is_lark_account_command(text: &str) -> bool {
    re!(r"^\/account(?:@\w+)?(?:\s|$)", "i").test(trim(text))
}

/// Read-only "current Lark app" status card. App switching deliberately goes
/// through `lark wizard` (QR OAuth, no secret typed into chat) rather than an
/// in-card credential form, so the app secret never travels through Lark's
/// card-form submission path / server-side card cache.
pub fn render_lark_account_card(instance_name: Option<&str>, state_dir: &str, locale: Locale) -> Value {
    let title = host_t!(locale, "当前飞书应用");
    let instance = instance_name.map_or_else(|| basename(state_dir).to_owned(), str::to_owned);
    let lines = [
        format!("📋 **{title}**"),
        String::new(),
        "**App ID**: `(unknown)`".to_owned(),
        format!("**{}**: {}", host_t!(locale, "租户"), host_t!(locale, "飞书（国内）")),
        format!("**{}**: {instance}", host_t!(locale, "实例")),
        format!("**{}**: `{state_dir}`", host_t!(locale, "状态目录")),
        String::new(),
        host_t!(locale, "_要更换绑定的 app，请在本机运行 `lark wizard` 扫码绑定（不在聊天里输入 secret）。_"),
    ];
    node! {
        "schema": "2.0",
        "config": node! { "update_multi": true, "summary": node! { "content": title } },
        "body": vertical_body(PADDING, vec![markdown(lines.join("\n"))]),
    }
}

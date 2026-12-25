//! `src/core/approval-scopes.ts`
use tb_engine_api::{ApprovalScopes, Locale};
use tb_locale::host_t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalChoice {
    Once,
    Session,
    Deny,
}

/// How long an answer applies: `once`, `turn`, `session`, `always` or `deny`;
/// `None` when the engine does not offer the choice.
///
/// Legacy integrations retain their original once/turn behavior. Production
/// native adapters declare their actual lifetime instead of inferring it from
/// the transport decision's historical name "session".
pub fn approval_scope(scopes: Option<&ApprovalScopes>, choice: ApprovalChoice) -> Option<&'static str> {
    match (choice, scopes) {
        (ApprovalChoice::Deny, _) => Some("deny"),
        (ApprovalChoice::Once, None) => Some("once"),
        (ApprovalChoice::Session, None) => Some("turn"),
        (ApprovalChoice::Once, Some(scopes)) => scopes.once,
        (ApprovalChoice::Session, Some(scopes)) => scopes.session,
    }
}

/// The text of a button, or of the decision once it is `completed`.
pub fn approval_scope_label(scopes: Option<&ApprovalScopes>, choice: ApprovalChoice, locale: Locale, completed: bool) -> String {
    let Some(scope) = approval_scope(scopes, choice) else { return String::new() };
    let key = match (scope, completed) {
        ("once", true) => "已允许一次。",
        ("turn", true) => "已允许本轮。",
        ("session", true) => "已允许本会话。",
        ("always", true) => "已按引擎的持续授权选项允许后续调用。",
        (_, true) => "已拒绝。",
        ("once", false) => "允许一次",
        ("turn", false) => "本轮允许",
        ("session", false) => "本会话允许",
        ("always", false) => "允许后续调用",
        (_, false) => "拒绝",
    };
    host_t!(locale, key)
}

pub fn unsupported_approval_scope(locale: Locale) -> String {
    host_t!(locale, "该请求不支持此授权范围。请选择卡片上的可用按钮，或拒绝请求。")
}

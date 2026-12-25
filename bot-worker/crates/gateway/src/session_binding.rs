//! `src/gateway/session-binding.ts`
use tb_js::json::ValueExt;
use tb_js::path::join;
use tb_js::{JsError, Res, Value, hash, obj, schema, time, z};
use tb_locale::{Locale, host_t};
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::json_store::JsonStore;
use tb_state::session_store::{SessionRecord, SessionStatus, SessionStore, SuspendedConversationState};

schema! {
    fn receipt_schema() = z::object([
        ("schemaVersion", z::number().int().positive().optional()),
        ("bindingId", z::string()),
        ("state", z::choice(["applying", "applied"])),
    ])
    .strict()
    .nullable();
}

fn receipt_path(state_dir: &str, conversation_id: &str) -> String {
    let name = hash::sha256_hex(build_core_conversation_key(conversation_id, None));
    join(&[state_dir, "gateway-bindings", &format!("{name}.json")])
}

fn receipt_store(file: &str) -> JsonStore<Value> {
    JsonStore::new(file, |value| receipt_schema().parse(&value))
}

/// The session chosen in the App and the operation that chose it.
struct Selection {
    conversation_id: String,
    session_id: String,
    binding_id: Option<String>,
}

impl Selection {
    fn read(conversation: &Value) -> Option<Self> {
        let text = |key: &str| conversation.str_prop(key).filter(|text| !text.is_empty()).map(str::to_owned);
        Some(Self { conversation_id: text("id").unwrap_or_default(), session_id: text("sessionId")?, binding_id: text("bindingId") })
    }
}

/// A follow-up must queue while a new or uncertain selection waits to be
/// applied.
pub async fn gateway_session_binding_allows_steering(state_dir: &str, conversation: &Value) -> bool {
    let Some(selection) = Selection::read(conversation) else { return true };
    let Some(binding_id) = selection.binding_id else { return false };
    let file = receipt_path(state_dir, &selection.conversation_id);
    let store = receipt_store(&file);
    let applied = move || async move {
        let receipt = store.read(Value::Null).await?;
        Ok(receipt.str_prop("bindingId") == Some(&binding_id) && receipt.str_prop("state") == Some("applied"))
    };
    with_file_mutex(&file, applied, FileMutexOptions::default()).await.unwrap_or(false)
}

pub const GATEWAY_SESSION_BINDING_ERROR: &str = "GatewaySessionBindingError";

fn binding_error(code: &str) -> JsError {
    JsError::class(&[GATEWAY_SESSION_BINDING_ERROR], code).with_code(code)
}

/// What the user is told about a `GatewaySessionBindingError`.
pub fn session_binding_user_message(error: &JsError, locale: Locale) -> String {
    let reason = match error.code().unwrap_or("") {
        "legacy_session_binding_requires_reselection" => "旧版恢复选择需要重新确认。",
        "session_binding_interrupted_reselect_required" => "上次会话恢复被中断，无法确认是否完成。",
        "session_not_found_on_instance" => "选择的会话已不在此 Bot 的可恢复列表中。",
        "session_state_unavailable" => "Bot 的会话状态暂时无法读取。",
        "session_binding_storage_unavailable" => "会话恢复状态暂时无法读写，请检查 Bot 的磁盘空间和文件权限后重试。",
        _ => "会话恢复记录无法读取，原记录已保留。",
    };
    let reason = host_t!(locale, reason);
    if error.has_code("session_binding_record_unavailable") {
        return host_t!(
            locale,
            "{0}\n本条消息未交给模型。请打开「对话设置」清除会话选择，再切断或重置会话。之后可使用原生 /resume；再次通过列表绑定前，需要修复恢复记录。",
            reason
        );
    }
    host_t!(
        locale,
        "{0}\n本条消息未交给模型。请打开「对话设置」重新选择会话，或清除会话选择。清除不会撤销已发生的切换；恢复曾中断时，请先切断或重置，再发送普通消息。",
        reason
    )
}

/// A Hub selection is an operation, not a permanent session override. Called
/// after access checks inside the same queue as /resume, /detach and /reset.
pub async fn prepare_gateway_session_binding(state_dir: &str, conversation: &Value) -> Res {
    let Some(selection) = Selection::read(conversation) else { return Ok(()) };
    apply_selection(state_dir, selection)
        .await
        .map_err(|error| if error.is(GATEWAY_SESSION_BINDING_ERROR) { error } else { binding_error("session_binding_storage_unavailable") })
}

async fn apply_selection(state_dir: &str, selection: Selection) -> Res {
    let sessions = SessionStore::new(&join(&[state_dir, "session.json"]));
    let key = build_core_conversation_key(&selection.conversation_id, None);
    let Some(binding_id) = selection.binding_id else {
        // Old Hub metadata has no operation identity. It may predate a reset
        // or detach; never silently resurrect it. Existing bindings go on.
        return match sessions.find_by_conversation_key(&key).await? {
            Some(_) => Ok(()),
            None => Err(binding_error("legacy_session_binding_requires_reselection")),
        };
    };
    let (file, session_id) = (receipt_path(state_dir, &selection.conversation_id), selection.session_id);
    let store = receipt_store(&file);
    let apply = move || async move {
        let receipt = store
            .read(Value::Null)
            .await
            .map_err(|error| if error.is("SyntaxError") || error.is("ZodError") { binding_error("session_binding_record_unavailable") } else { error })?;
        if receipt.str_prop("bindingId") == Some(&binding_id) {
            return match receipt.str_prop("state") {
                Some("applied") => Ok(()),
                _ => Err(binding_error("session_binding_interrupted_reselect_required")),
            };
        }
        let inspected = sessions.inspect().await?;
        if inspected.warning.is_some() {
            return Err(binding_error("session_state_unavailable"));
        }
        let source = inspected.state.chats.into_iter().find(|record| record.codex_session_id == session_id);
        let source = source.ok_or_else(|| binding_error("session_not_found_on_instance"))?;
        let current = sessions.find_by_conversation_key(&key).await?;
        store.write(&obj! { "bindingId": binding_id.as_str(), "state": "applying" }).await?;
        if current.as_ref().map(|current| &current.codex_session_id) != Some(&session_id) {
            // An empty destination is also a previous state: the native detach
            // of Claude needs it when the source has no resume metadata.
            let previous = current.as_ref().and_then(|current| current.suspended_previous.clone()).unwrap_or_else(|| SuspendedConversationState {
                session_id: current.as_ref().map(|current| current.codex_session_id.clone()),
                resume: current.as_ref().and_then(|current| current.resume_state().cloned()),
            });
            let record = SessionRecord {
                telegram_chat_id: stable_core_numeric_id(&key),
                conversation_key: Some(key),
                codex_session_id: source.codex_session_id,
                resume: Some(source.resume.flatten()),
                status: SessionStatus::Idle,
                updated_at: time::now_iso(),
                suspended_previous: Some(previous),
                ..SessionRecord::default()
            };
            sessions.upsert(record).await?;
        }
        store.write(&obj! { "bindingId": binding_id, "state": "applied" }).await
    };
    with_file_mutex(&file, apply, FileMutexOptions::default()).await
}

//! `src/client-protocol/base64.ts`
use tb_js::{JsError, Res};

/// `atob`: standard alphabet only, ASCII white space ignored, padding
/// optional but never misplaced. `Buffer.from(text, "base64")`, which accepts
/// anything, is `tb_js::hash::from_base64`.
pub fn decode_base64(value: &str) -> Res<Vec<u8>> {
    let mut text: String = value.chars().filter(|ch| !matches!(ch, ' ' | '\t' | '\n' | '\u{c}' | '\r')).collect();
    if text.len().is_multiple_of(4) {
        let padding = text.len() - text.trim_end_matches('=').len();
        text.truncate(text.len() - padding.min(2));
    }
    let invalid = |message: &str| Err(JsError::class(&["DOMException", "InvalidCharacterError"], message));
    if !text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/')) {
        return invalid("Invalid character");
    }
    if text.len() % 4 == 1 {
        return invalid("The string to be decoded is not correctly encoded.");
    }
    Ok(tb_js::hash::from_base64(&text))
}

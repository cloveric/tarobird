//! `src/core/async-user-input.ts`
use std::collections::HashSet;

use tb_engine_api::Locale;
use tb_js::json::ValueExt;
use tb_js::{JsError, Res, Value, obj, schema, z};
use tb_locale::host_t;

schema! {
    fn option_schema() = z::union([
        z::string().trim().min(1),
        z::object([("label", z::string().trim().min(1)), ("description", z::string().optional()), ("preview", z::string().optional())]),
    ]);

    fn question_schema() = z::object([
        ("title", z::string().trim().min(1).optional()),
        ("question", z::string().trim().min(1).optional()),
        ("header", z::string().trim().min(1).optional()),
        ("options", z::array(option_schema().clone()).max(100).nullish()),
        ("multiSelect", z::boolean().optional()),
        ("multi_select", z::boolean().optional()),
        ("required", z::boolean().optional()),
    ]);

    fn payload_schema() = z::object([("questions", z::array(question_schema().clone()).min(1).max(100))]);
}

/// Async Codex prompts allow free text without options. Keep every question and
/// disambiguate repeated text, since the shared answer map is keyed by question.
pub fn normalize_async_user_input(raw: &Value, locale: Locale) -> Res<Value> {
    let source = payload_schema().parse(raw)?;
    let items = source.arr_prop("questions").map(Vec::as_slice).unwrap_or_default();
    let mut used = HashSet::new();
    let mut questions = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let number = index + 1;
        let text = item.str_prop("question").or_else(|| item.str_prop("title"));
        let mut question = text.ok_or_else(|| JsError::new("async_question_missing_text"))?.to_owned();
        while used.contains(&question) {
            question += &format!(" ({number})");
        }
        used.insert(question.clone());
        questions.push(obj! {
            "question": question,
            "header": item.str_prop("header").map_or_else(|| host_t!(locale, "问题 {0}", number), str::to_owned),
            "options": item.arr_prop("options").cloned().unwrap_or_default(),
            "multiSelect": item.bool_prop("multiSelect").or(item.bool_prop("multi_select")).unwrap_or(false),
            "required": item.bool_prop("required") != Some(false),
            "allowFreeText": true,
        });
    }
    Ok(obj! { "questions": questions })
}

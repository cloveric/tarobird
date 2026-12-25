//! Derived from codex-cli 0.159.3's generated ToolRequestUserInput{Params,Response}.
//! This is an answer request, never a tool authorization or a session grant.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::ApprovalDecision;
use tb_js::json::ValueExt;
use tb_js::{Map, Value, json, schema, z};

use crate::interaction::NativeQuestion;

schema! {
    fn question_schema() = z::object([
        ("id", z::string().min(1).max(256)),
        ("header", z::string().max(256)),
        ("question", z::string().trim().min(1).max(16_000)),
        ("isOther", z::boolean().default(false)),
        ("isSecret", z::boolean().default(false)),
        ("options", z::array(z::object([("label", z::string().trim().min(1).max(1000)), ("description", z::string().max(4000))])).max(100).nullish()),
    ]);
    fn request_schema() = z::object([
        ("threadId", z::string().min(1)), ("turnId", z::string().min(1)), ("itemId", z::string().min(1)),
        ("isBlocking", z::boolean().optional()),
        ("questions", z::array(question_schema()).min(1).max(20)),
    ]).refine(|value| {
        let questions = value.arr_prop("questions").map(Vec::as_slice).unwrap_or_default();
        questions.iter().filter_map(|question| question.str_prop("id")).collect::<HashSet<_>>().len() == questions.len()
    });
    fn answers_schema() = z::object([("answers", z::record(z::string(), z::string().trim().min(1).max(16_000)))]);
}

/// What the App shows and stores is no place for a secret; Codex learns why it has no answer.
const SECRET_NOT_ANSWERED: &str = "[Not answered. The TaroBird App keeps everything typed there in the chat history, so it does not take secret answers. The user was told to answer this question in Codex in a terminal. Do not ask for the secret in this chat.]";

struct Question {
    id: String,
    is_secret: bool,
    answer_key: String,
    /// The offered labels when no other answer counts.
    closed: Option<Vec<String>>,
}

pub fn normalize_codex_user_input(value: &Value) -> Option<NativeQuestion> {
    let request = request_schema().ok(value)?;
    let asked = request.arr_prop("questions")?;
    let mut keys = HashSet::new();
    let (mut questions, mut shown) = (Vec::new(), Vec::new());
    for question in asked {
        let id = question.str_prop("id").unwrap_or_default();
        let mut key = question.str_prop("question").unwrap_or_default().to_owned();
        while keys.contains(&key) {
            key += &format!(" ({id})");
        }
        keys.insert(key.clone());
        let options = question.arr_prop("options").cloned().unwrap_or_default();
        let is_other = question.bool_prop("isOther") == Some(true);
        let is_secret = question.bool_prop("isSecret") == Some(true);
        let labels = || options.iter().filter_map(|option| option.str_prop("label")).map(str::to_owned).collect();
        questions.push(Question { id: id.to_owned(), is_secret, answer_key: key.clone(), closed: (!options.is_empty() && !is_other).then(labels) });
        let free = is_other || options.is_empty();
        let mut form = json!({
            "question": key, "header": question.str_prop("header"), "options": options,
            "multiSelect": false, "required": true, "allowFreeText": free,
        });
        if is_secret {
            form["secret"] = true.into();
        }
        shown.push(form);
    }
    let field = |key: &str| request.str_prop(key).unwrap_or_default().to_owned();
    Some(NativeQuestion {
        thread_id: field("threadId"),
        turn_id: Some(field("turnId")),
        item_id: Some(field("itemId")),
        is_blocking: request.bool_prop("isBlocking"),
        tool_input: json!({ "questions": shown }),
        response: Rc::new(move |decision| json!({ "answers": answers(&questions, decision).unwrap_or_default() })),
    })
}

/// `None` unless every question has an acceptable answer.
fn answers(questions: &[Question], decision: &ApprovalDecision) -> Option<Map<String, Value>> {
    let ApprovalDecision::Allow { updated_input, .. } = decision else { return None };
    let input = answers_schema().ok(updated_input.as_ref()?)?;
    let given = input.obj_prop("answers")?;
    let mut answers = Map::new();
    for question in questions {
        if question.is_secret {
            answers.insert(question.id.clone(), json!({ "answers": [SECRET_NOT_ANSWERED] }));
            continue;
        }
        let answer = given.get(&question.answer_key)?.as_str().filter(|answer| !answer.is_empty())?;
        if question.closed.as_ref().is_some_and(|labels| !labels.iter().any(|label| label == answer)) {
            return None;
        }
        answers.insert(question.id.clone(), json!({ "answers": [answer] }));
    }
    Some(answers)
}

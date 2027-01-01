//! The questions of an `AskUserQuestion` request: what is asked, the form that
//! asks it, and what was picked in the form.
use tb_cards::command_cards::option_marker;
use tb_engine_api::Engine;
use tb_js::json::{ValueExt, parse};
use tb_js::string::{head16, join_present, trim};
use tb_js::{Map, Value, number, obj};
use tb_locale::host_t;

use super::Locale;
use super::form_value::string_value;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct QuestionOption {
    /// Picked before the user answers.
    pub selected: bool,
    pub label: String,
    pub description: Option<String>,
    pub preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct QuestionInput {
    pub multiline: bool,
    pub placeholder: Option<String>,
    pub prefill: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Question {
    pub question: String,
    pub header: String,
    pub multi_select: bool,
    pub required: bool,
    pub allow_free_text: bool,
    /// Kimi supplies a separate optional text field alongside this choice.
    pub has_other_field: bool,
    pub input: Option<QuestionInput>,
    /// Any whole number of at least zero, as JavaScript sees it.
    pub min_selections: Option<f64>,
    pub max_selections: Option<f64>,
    pub options: Vec<QuestionOption>,
}

impl Question {
    fn to_value(&self, allow_free_text: bool) -> Value {
        let input = self.input.as_ref().map(|input| {
            obj! {
                "kind": if input.multiline { "multiline" } else { "text" },
                "placeholder" ?: input.placeholder.as_deref(),
                "prefill" ?: input.prefill.as_deref(),
            }
        });
        let options: Vec<Value> = self
            .options
            .iter()
            .map(|option| {
                obj! {
                    "label": option.label.as_str(),
                    "description" ?: option.description.as_deref(),
                    "preview" ?: option.preview.as_deref(),
                    "selected" ?: option.selected.then_some(true),
                }
            })
            .collect();
        obj! {
            "question": self.question.as_str(),
            "header": self.header.as_str(),
            "multiSelect": self.multi_select,
            "required": self.required,
            "allowFreeText": allow_free_text,
            "input" ?: input,
            "minSelections" ?: self.min_selections.map(number::to_value),
            "maxSelections" ?: self.max_selections.map(number::to_value),
            "options": options,
        }
    }
}

/// The questions the way the original holds them, for an answer whose request
/// carried no list of its own.
pub(super) fn questions_value(questions: &[Question]) -> Value {
    questions.iter().map(|question| question.to_value(question.allow_free_text)).collect()
}

/// The engines whose `AskUserQuestion` is shown as a form.
pub(super) fn is_ask_user_question_request(engine: Engine, tool_name: &str) -> bool {
    use Engine::*;
    matches!(engine, Claude | Kimi | Deepseek | Codex | Pi | Antigravity | Omp | Opencode) && tool_name == "AskUserQuestion"
}

pub(super) fn render_approval_engine_label(engine: Option<Engine>) -> &'static str {
    match engine {
        Some(Engine::Opencode) => "OpenCode",
        Some(Engine::Omp) => "oh-my-pi",
        Some(Engine::Pi) => "Pi",
        Some(Engine::Deepseek) => "DeepSeek Harness",
        Some(Engine::Kimi) => "Kimi",
        Some(Engine::Codex) => "Codex",
        Some(Engine::Antigravity) => "Antigravity",
        _ => "Claude",
    }
}

fn normalize_option(option: &Value) -> Option<QuestionOption> {
    if let Some(label) = option.as_str() {
        return (!label.is_empty()).then(|| QuestionOption { selected: false, label: label.to_owned(), description: None, preview: None });
    }
    let object = option.as_object()?;
    let text = |key: &str| string_value(object.get(key)).map(str::to_owned);
    let label = text("label").or_else(|| text("value"))?;
    Some(QuestionOption { selected: option.bool_prop("selected") == Some(true), label, description: text("description"), preview: text("preview") })
}

fn normalize_input(input: &Value) -> Option<QuestionInput> {
    let kind = input.str_prop("kind").filter(|kind| matches!(*kind, "text" | "multiline"))?;
    let limited = |key: &str, limit: usize| input.str_prop(key).map(|text| head16(text, limit).to_owned());
    Some(QuestionInput { multiline: kind == "multiline", placeholder: limited("placeholder", 1000), prefill: limited("prefill", 16_000) })
}

/// `question[camel] ?? question[snake]` when it is a whole number from zero.
fn selection_bound(question: &Value, camel: &str, snake: &str) -> Option<f64> {
    let present = |key: &str| question.prop(key).filter(|value| !value.is_null());
    let number = present(camel).or_else(|| present(snake))?.as_f64()?;
    (number.fract() == 0.0 && number >= 0.0).then_some(number)
}

/// A secret must not end up in the card, the logs or the history: such a question can only be skipped here.
pub(super) fn explain_secret_questions(tool_input: &mut Value, locale: Locale) {
    let questions = tool_input.get_mut("questions").and_then(Value::as_array_mut);
    for question in questions.into_iter().flatten().filter(|question| question.bool_prop("secret") == Some(true)) {
        let note = host_t!(locale, "这个问题要求保密回答。在 App 里输入的内容会留在聊天记录中，所以不能在这里回答。需要回答时，请在终端里打开这个引擎回答。");
        question["question"] = format!("{}\n\n{note}", question.str_prop("question").unwrap_or_default()).into();
        question["options"] = Value::Array(vec![obj! { "label": host_t!(locale, "跳过这个问题") }]);
        question["allowFreeText"] = false.into();
    }
}

pub(super) fn normalize_ask_user_questions(tool_input: Option<&Value>, locale: Locale) -> Vec<Question> {
    let questions = tool_input.and_then(|input| input.arr_prop("questions"));
    questions.into_iter().flatten().filter_map(|question| normalize_question(question, locale)).collect()
}

fn normalize_question(question: &Value, locale: Locale) -> Option<Question> {
    question.as_object()?;
    let is = |key: &str, value: bool| question.bool_prop(key) == Some(value);
    let text = string_value(question.prop("question"));
    let options: Vec<QuestionOption> = question.arr_prop("options").into_iter().flatten().filter_map(normalize_option).collect();
    if options.is_empty() && !is("allowFreeText", true) {
        return None;
    }
    // The live can_use_tool payload may snake_case the flag; accept both so
    // multi-select questions are not silently rendered as single-select.
    let multi_select = is("multiSelect", true) || is("multi_select", true);
    let bound = |camel, snake| if multi_select { selection_bound(question, camel, snake) } else { None };
    Some(Question {
        question: text?.to_owned(),
        header: string_value(question.prop("header")).map_or_else(|| host_t!(locale, "问题"), str::to_owned),
        multi_select,
        // Claude and legacy payloads require every answer. Kimi ACP form
        // elicitation marks optional schema properties explicitly false.
        required: !is("required", false),
        allow_free_text: !is("allowFreeText", false),
        has_other_field: question.str_prop("otherField").is_some(),
        input: question.prop("input").and_then(normalize_input),
        min_selections: bound("minSelections", "min_selections"),
        max_selections: bound("maxSelections", "max_selections"),
        options,
    })
}

pub(super) fn field_name(index: usize) -> String {
    format!("q{index}")
}

pub(super) fn other_field_name(index: usize) -> String {
    format!("q{index}_other")
}

/// Selected option values for one field of a submit, as a string list.
pub(super) fn selected_values(raw: Option<&Value>) -> Vec<String> {
    let strings = |items: &[Value]| items.iter().filter_map(Value::as_str).map(str::to_owned).collect();
    match raw {
        Some(Value::Array(items)) => strings(items),
        Some(Value::String(text)) => match trim(text) {
            "" => Vec::new(),
            trimmed => match trimmed.starts_with('[').then(|| parse(trimmed)) {
                Some(Ok(Value::Array(items))) => strings(&items),
                // Otherwise it is a single opaque value.
                _ => vec![trimmed.to_owned()],
            },
        },
        _ => Vec::new(),
    }
}

/// `/^\d+$/` as a number; `None` when it is not one of `count` positions.
fn position_of(value: &str, count: usize) -> Option<usize> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<f64>().ok().filter(|position| *position < count as f64).map(|position| position as usize)
}

/// The free text of a question that takes one.
fn free_text<'a>(question: &Question, form: &'a Map<String, Value>, index: usize) -> Option<&'a str> {
    let raw = form.get(&other_field_name(index));
    match raw.and_then(Value::as_str) {
        _ if !question.allow_free_text => None,
        Some(text) if question.input.is_some() => Some(text),
        _ => string_value(raw),
    }
}

fn push_new(positions: &mut Vec<usize>, position: usize) {
    if !positions.contains(&position) {
        positions.push(position);
    }
}

/// Pi only: the picked options of each question by position, plus free text.
/// `answers` carries trimmed labels, so equal labels, labels the card trimmed
/// and labels containing commas cannot be told apart there. Other engines keep
/// their existing `answers` contract and never receive this field.
pub(super) fn pi_selections(questions: &[Question], form: &Map<String, Value>) -> Value {
    let selection = |(index, question): (usize, &Question)| {
        let mut positions = Vec::new();
        for value in selected_values(form.get(&field_name(index))) {
            if let Some(position) = position_of(trim(&value), question.options.len()) {
                push_new(&mut positions, position);
            }
        }
        obj! { "options": positions, "text" ?: free_text(question, form, index) }
    };
    questions.iter().enumerate().map(selection).collect()
}

/// The only option whose label matches.
fn only_match(question: &Question, matches: impl Fn(&str) -> bool) -> Option<usize> {
    let mut found = question.options.iter().enumerate().filter(|(_, option)| matches(trim(&option.label)));
    let (index, _) = found.next()?;
    found.next().is_none().then_some(index)
}

/// ACP elicitation selections: preserves explicit empty skips
/// (`{ options: [] }`) while resolving both modern index values (`"0"`, `"1"`)
/// and legacy label values (`"Blue"`, `"Yes"`). Non-empty values that match
/// neither an index nor a unique option label yield `null` so the adapter can
/// parse them via its collision-safe `answers` compatibility path.
pub(super) fn elicitation_selections(questions: &[Question], engine: Engine, form: &Map<String, Value>) -> Value {
    let selection = |(index, question): (usize, &Question)| {
        let mut positions = Vec::new();
        for value in selected_values(form.get(&field_name(index))) {
            let value = trim(&value);
            if value.is_empty() {
                continue;
            }
            let lower = value.to_lowercase();
            let position = position_of(value, question.options.len())
                .or_else(|| only_match(question, |label| label == value))
                .or_else(|| only_match(question, |label| label.to_lowercase() == lower));
            match position {
                Some(position) => push_new(&mut positions, position),
                None => return Value::Null,
            }
        }
        let text = if takes_free_text(question, Some(engine)) { free_text(question, form, index) } else { None };
        obj! { "question": question.question.as_str(), "options": positions, "text" ?: text }
    };
    questions.iter().enumerate().map(selection).collect()
}

/// The label behind a selected value. Each select carries the option's INDEX as
/// its value (labels aren't unique per question). A value that isn't a valid
/// index, e.g. of a card rendered before this migration, is used as it is.
fn label_for_value(question: &Question, raw: &str) -> String {
    let trimmed = trim(raw);
    let position = Some(number::from_text(trimmed))
        .filter(|number| !trimmed.is_empty() && number.fract() == 0.0 && *number >= 0.0 && *number < question.options.len() as f64);
    match position {
        Some(position) => question.options[position as usize].label.clone(),
        None => trimmed.to_owned(),
    }
}

fn join_labels(question: &Question, items: &[Value]) -> String {
    items.iter().filter_map(Value::as_str).map(|entry| label_for_value(question, entry)).collect::<Vec<_>>().join(", ")
}

/// Engines whose form has no free-text field ignore one that arrives anyway.
fn takes_free_text(question: &Question, engine: Option<Engine>) -> bool {
    // Kimi permission prompts and pre-2.12 forms only accept choices.
    question.allow_free_text && (engine != Some(Engine::Kimi) || question.has_other_field)
}

/// How many options and texts were given for a question.
pub(super) fn selected_count(question: &Question, engine: Option<Engine>, form: &Map<String, Value>, index: usize) -> usize {
    let other = takes_free_text(question, engine) && string_value(form.get(&other_field_name(index))).is_some();
    selected_values(form.get(&field_name(index))).len() + usize::from(other)
}

/// The answer to a question as text: the labels of the selected options
/// (single = label, multi = joined labels) with the free text.
pub(super) fn answer_text(question: &Question, engine: Option<Engine>, form: &Map<String, Value>, index: usize) -> String {
    let raw = form.get(&field_name(index));
    let mut answer = match raw {
        // multi_select_static → array of selected option values (indices).
        Some(Value::Array(items)) => join_labels(question, items),
        Some(Value::String(text)) => {
            let trimmed = trim(text);
            // Some clients deliver a multi-select value as a JSON string.
            match trimmed.starts_with('[').then(|| parse(trimmed)) {
                Some(Ok(Value::Array(items))) => join_labels(question, &items),
                _ => label_for_value(question, trimmed),
            }
        }
        _ => String::new(),
    };
    // Merge the free-text "Other": for single-select it stands in when nothing
    // was picked; for multi-select it is appended to the chosen labels.
    let other = if takes_free_text(question, engine) { free_text(question, form, index).unwrap_or_default() } else { "" };
    if !other.is_empty() {
        // The answer is already resolved labels and the other is free text:
        // neither is an index, so join directly.
        if answer.is_empty() || (engine == Some(Engine::Kimi) && !question.multi_select) {
            answer = other.to_owned();
        } else if question.multi_select {
            answer = format!("{answer}, {other}");
        }
    }
    answer
}

fn plain_text(content: impl Into<String>) -> Value {
    obj! { "tag": "plain_text", "content": content.into() }
}

fn markdown(content: impl Into<String>) -> Value {
    obj! { "tag": "markdown", "content": content.into() }
}

/// The body shared by all cards of this module.
fn body(elements: Vec<Value>) -> Value {
    obj! { "direction": "vertical", "padding": "12px 12px 12px 12px", "elements": elements }
}

pub(super) struct QuestionCard<'a> {
    pub request_id: &'a str,
    pub tool_input: Option<&'a Value>,
    pub engine: Option<Engine>,
    pub worker_name: Option<&'a str>,
    pub reply_in_thread: bool,
    pub locale: Locale,
    /// Raw form_value of a submit that was rejected for a missing answer.
    /// Replayed as the components' initial values so re-rendering the form does
    /// not throw away the picks the user already made.
    pub selections: Option<&'a Map<String, Value>>,
    /// Why the previous submit was rejected; shown at the top of the form.
    pub notice: Option<&'a str>,
}

pub(super) fn render_core_ask_user_question_card(input: &QuestionCard) -> Value {
    let locale = input.locale;
    let questions = normalize_ask_user_questions(input.tool_input, locale);
    let notice = input.notice.filter(|notice| !notice.is_empty());
    // One card, one form: every question is a native select component whose
    // selection lives client-side, so picking/unpicking never round-trips to the
    // server (no card re-render, no collapse, no lag). Changing a choice before
    // submit is the built-in "undo". Everything resolves on a single Submit.
    let mut form_elements: Vec<Value> = Vec::new();
    if let Some(notice) = notice {
        form_elements.push(markdown(format!("<font color=\"red\">{notice}</font>")));
    }
    for (index, question) in questions.iter().enumerate() {
        if index > 0 {
            form_elements.push(obj! { "tag": "hr" });
        }
        push_question(&mut form_elements, input, question, index);
    }

    let callback = obj! {
        "cctb_lark": "ask_user_question",
        "action": "form_submit",
        "requestId": input.request_id,
        "replyInThread" ?: input.reply_in_thread.then_some(true),
    };
    form_elements.push(obj! {
        "tag": "button",
        "text": plain_text(host_t!(locale, "提交")),
        "type": "primary",
        "width": "fill",
        // A button inside a form container REQUIRES a unique `name`; without it
        // the client may reject the form SUBMIT before the callback is sent, so
        // the bot never even sees it.
        "name": "askq_submit",
        "form_action_type": "submit",
        "behaviors": [obj! { "type": "callback", "value": callback }],
    });

    let worker = input.worker_name.map(trim).filter(|name| !name.is_empty());
    let base_title = if questions.len() > 1 {
        host_t!(locale, "{0} 个问题", questions.len())
    } else {
        questions.first().map(|question| question.header.clone()).filter(|header| !header.is_empty()).unwrap_or_else(|| host_t!(locale, "问题"))
    };
    let title = match worker {
        Some(worker) if !base_title.to_lowercase().contains(&worker.to_lowercase()) => format!("@{worker} · {base_title}"),
        _ => base_title,
    };
    let shown: Vec<Value> = questions.iter().map(|question| question.to_value(takes_free_text(question, input.engine))).collect();
    let form = obj! {
        "tag": "form",
        "name": "askq_form",
        // The native client renders the structured questions directly. Keep the
        // ordinary elements for older clients and the shared callback.
        "tarocub_questions": obj! { "version": 1, "requestId": input.request_id, "questions": shown, "notice" ?: notice },
        "elements": form_elements,
    };
    obj! {
        "schema": "2.0",
        "config": obj! {
            "update_multi": true,
            "summary": obj! { "content": host_t!(locale, "{0} 请求选择", actor_label(input.engine, worker)) },
        },
        "header": obj! { "title": plain_text(title) },
        "body": body(vec![form]),
    }
}

fn actor_label(engine: Option<Engine>, worker: Option<&str>) -> String {
    let label = render_approval_engine_label(engine);
    worker.map_or_else(|| label.to_owned(), |worker| format!("{label} (@{worker})"))
}

fn push_question(form_elements: &mut Vec<Value>, input: &QuestionCard, question: &Question, index: usize) {
    let locale = input.locale;
    let multi_hint = if question.multi_select {
        let limits: Vec<String> = [
            question.min_selections.map(|count| host_t!(locale, "至少 {0} 项", count)),
            question.max_selections.map(|count| host_t!(locale, "最多 {0} 项", count)),
        ]
        .into_iter()
        .flatten()
        .collect();
        match limits.join(&host_t!(locale, "，")) {
            hint if hint.is_empty() => host_t!(locale, "（多选）"),
            hint => host_t!(locale, "（多选；{0}）", hint),
        }
    } else {
        String::new()
    };
    form_elements.push(markdown(if trim(&question.header) == trim(&question.question) {
        format!("**{}{multi_hint}**", question.question)
    } else {
        format!("**{}{multi_hint}**\n{}", question.header, question.question)
    }));
    let lines: Vec<String> = question
        .options
        .iter()
        .enumerate()
        .map(|(position, option)| match &option.description {
            Some(description) => format!("{}. **{}** — {description}", option_marker(position), option.label),
            None => format!("{}. **{}**", option_marker(position), option.label),
        })
        .collect();
    if !lines.is_empty() {
        form_elements.push(obj! { "tag": "markdown", "content": lines.join("\n"), "text_size": "notation" });
        // Value is the option's index, not its label: labels aren't guaranteed
        // unique within a question (duplicates / templated / i18n), so a
        // label-keyed value maps an ambiguous selection back to the wrong
        // option. The submit handler translates the index back to the label.
        let options: Vec<Value> = question
            .options
            .iter()
            .enumerate()
            .map(|(position, option)| obj! { "text": plain_text(option.label.as_str()), "value": position.to_string() })
            .collect();
        // Carry a rejected submit's picks back into the re-rendered form.
        // Without this the user has to redo every choice they already made just
        // because one question was missed. A new form starts with what the asker picked.
        let mut selected = match input.selections {
            Some(selections) => selected_values(selections.get(&field_name(index))),
            None => question.options.iter().enumerate().filter(|(_, option)| option.selected).map(|(position, _)| position.to_string()).collect(),
        };
        selected.retain(|value| (0..question.options.len()).any(|position| position.to_string() == *value));
        let (tag, placeholder) =
            if question.multi_select { ("multi_select_static", host_t!(locale, "可多选")) } else { ("select_static", host_t!(locale, "请选择一项")) };
        let (many, one) = match selected.first() {
            None => (None, None),
            Some(_) if question.multi_select => (Some(&selected), None),
            Some(first) => (None, Some(first)),
        };
        form_elements.push(obj! {
            "tag": tag,
            "min_selected_count" ?: question.min_selections.map(number::to_value),
            "max_selected_count" ?: question.max_selections.map(number::to_value),
            "name": field_name(index),
            // Not `required`: the "Other" free-text below is a valid
            // alternative, so "answered" = a pick OR an Other value (enforced by
            // the submit backstop).
            "placeholder": plain_text(placeholder),
            "options": options,
            "initial_options" ?: many,
            "initial_option" ?: one,
        });
    }
    if takes_free_text(question, input.engine) {
        let own = question.input.as_ref();
        let raw_other = input.selections.and_then(|selections| selections.get(&other_field_name(index))).and_then(Value::as_str);
        let other = raw_other.or_else(|| own.and_then(|own| own.prefill.as_deref())).unwrap_or_default();
        let placeholder = own.and_then(|own| own.placeholder.clone()).unwrap_or_else(|| {
            let key = if question.options.is_empty() { "填写你的回答" } else { "其他 —— 不合适就自己填（选填）" };
            host_t!(locale, key)
        });
        form_elements.push(obj! {
            "tag": "input",
            "name": other_field_name(index),
            "placeholder": plain_text(placeholder),
            "default_value" ?: (!other.is_empty()).then_some(other),
        });
    }
}

/// Submitted answers stay read-only; an admitted follow-up may be cancelled
/// while it is queued.
pub(super) fn render_core_ask_user_question_submitted_card(
    tool_input: Option<&Value>,
    answers: &Map<String, Value>,
    locale: Locale,
    feedback: Option<&str>,
    followup: Option<&Value>,
    cancel_value: Option<&Value>,
) -> Value {
    let none = host_t!(locale, "（未选）");
    let lines: Vec<String> = normalize_ask_user_questions(tool_input, locale)
        .iter()
        .map(|question| {
            let answer = answers.get(&question.question).and_then(Value::as_str).map(trim).filter(|answer| !answer.is_empty());
            format!("**{}**: {}", question.header, answer.unwrap_or(&none))
        })
        .collect();
    let title = host_t!(locale, "已提交");
    let mut elements = vec![markdown(if lines.is_empty() { none } else { lines.join("\n") })];
    if let Some(feedback) = feedback.filter(|feedback| !feedback.is_empty()) {
        elements.push(obj! { "tag": "markdown", "element_id" ?: followup.map(|_| "answer_followup_status"), "content": feedback });
    }
    if let Some(cancel_value) = cancel_value {
        elements.push(obj! {
            "tag": "button",
            "text": plain_text(host_t!(locale, "取消后续处理")),
            "type": "default",
            "behaviors": [obj! { "type": "callback", "value": cancel_value }],
        });
    }
    obj! {
        "schema": "2.0",
        "answerFollowup" ?: followup,
        "config": obj! { "update_multi": true, "summary": obj! { "content": title.as_str() } },
        "header": obj! { "title": plain_text(format!("✅ {title}")) },
        "body": body(elements),
    }
}

/// Terminal replacement for an invalid form after a fresh retry card is sent.
pub(super) fn render_core_ask_user_question_retry_sent_card(notice: &str, locale: Locale) -> Value {
    let title = host_t!(locale, "请填写新表单");
    let guidance = host_t!(locale, "这张表单已停用。下方已发送一张新表单，请在那里填写并提交。");
    closed_card(&title, &title, vec![markdown(format!("<font color=\"red\">{notice}</font>")), markdown(guidance)])
}

fn closed_card(title: &str, header: &str, elements: Vec<Value>) -> Value {
    obj! {
        "schema": "2.0",
        "config": obj! { "update_multi": true, "summary": obj! { "content": title } },
        "header": obj! { "title": plain_text(header) },
        "body": body(elements),
    }
}

/// Read-only replacement for a pending card whose 29-minute wait expired. The
/// form/buttons visually "die" in place — without this the expired card kept
/// looking answerable, and a late submit only produced an easily-missed text
/// reply (the operator hit exactly that: picked options an hour later and
/// concluded the submit button was broken).
pub(super) fn render_core_pending_timed_out_card(is_ask: bool, tool_name: Option<&str>, locale: Locale) -> Value {
    let (title, text) = if is_ask {
        (host_t!(locale, "选择已超时"), host_t!(locale, "29 分钟内未收到答案，没有代你选择默认选项。仍需回答时可以直接发消息。"))
    } else {
        let text = match tool_name.filter(|name| !name.is_empty()) {
            Some(name) => host_t!(locale, "29 分钟内未作决定，该请求（{0}）已按拒绝处理。", name),
            None => host_t!(locale, "29 分钟内未作决定，该请求已按拒绝处理。"),
        };
        (host_t!(locale, "审批已超时"), text)
    };
    render_core_pending_closed_card("⏳", &title, text)
}

/// Read-only replacement for a pending card whose turn was aborted (/stop, the
/// stop button, a preempting turn, or a goal abort). Same treatment as the
/// timeout flip: the form/buttons visibly die in place instead of lingering
/// answerable after the task is already gone.
pub(super) fn render_core_pending_interrupted_card(is_ask: bool, tool_name: Option<&str>, locale: Locale) -> Value {
    let (title, text) = if is_ask {
        (host_t!(locale, "选择已取消"), host_t!(locale, "任务已停止，这次选择不再需要。想继续的话，直接发消息说明你的选择即可。"))
    } else {
        let text = match tool_name.filter(|name| !name.is_empty()) {
            Some(name) => host_t!(locale, "任务已停止，该请求（{0}）无需再审批。", name),
            None => host_t!(locale, "任务已停止，该请求无需再审批。"),
        };
        (host_t!(locale, "审批已取消"), text)
    };
    render_core_pending_closed_card("⏹", &title, text)
}

/// Shared read-only shell for the timed-out / interrupted pending-card flips.
pub(super) fn render_core_pending_closed_card(icon: &str, title: &str, text: String) -> Value {
    closed_card(title, &format!("{icon} {title}"), vec![markdown(text)])
}

/// What a client that cannot show the form gets: the first question.
pub(super) fn render_core_ask_user_question_fallback_text(
    tool_input: Option<&Value>,
    locale: Locale,
    engine: Option<Engine>,
    worker_name: Option<&str>,
) -> String {
    let worker = worker_name.map(trim).filter(|name| !name.is_empty());
    let questions = normalize_ask_user_questions(tool_input, locale);
    let Some(question) = questions.first() else {
        return host_t!(locale, "{0} 需要你选择。", actor_label(engine, worker));
    };
    let options: Vec<String> = question
        .options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            let description = option.description.as_deref().map(|text| format!(" — {text}")).unwrap_or_default();
            format!("{}. {}{description}", option_marker(index), option.label)
        })
        .collect();
    let header = match worker {
        Some(worker) if !question.header.to_lowercase().contains(&worker.to_lowercase()) => format!("@{worker} · {}", question.header),
        _ => question.header.clone(),
    };
    let same_header = trim(&header) == trim(&question.question);
    let (first, second) = if same_header { (format!("**{}**", question.question), "") } else { (format!("**{header}**"), question.question.as_str()) };
    join_present([first.as_str(), second, &options.join("\n")], "\n")
}

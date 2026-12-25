//! elicitation/create: a form agy asks the owner to fill in, shown as
//! questions, and the way back from the answers to the form.
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, ApprovalRequest, Engine, Locale};
use tb_js::json::{ValueExt, safe_integer};
use tb_js::object_order::entries;
use tb_js::string::{len16, trim, trim_start};
use tb_js::{Map, Value, json, number, obj, re};

use super::Adapter;
use super::types::{ToolState, Worker};
use crate::antigravity_swarm::extract_worker_attribution;
use crate::values::as_record;

#[derive(Clone, Debug)]
struct Choice {
    label: String,
    value: String,
    description: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldKind {
    String,
    Number,
    Integer,
    Boolean,
    Array,
}

impl FieldKind {
    fn of(schema: &Value) -> Option<Self> {
        Some(match schema.str_prop("type")? {
            "string" => Self::String,
            "number" => Self::Number,
            "integer" => Self::Integer,
            "boolean" => Self::Boolean,
            "array" => Self::Array,
            _ => return None,
        })
    }
}

struct FormField {
    key: String,
    /// The text field that takes an answer of the owner's own.
    other_key: Option<String>,
    answer_key: String,
    rendered_question_index: Option<usize>,
    kind: FieldKind,
    required: bool,
    constrained: bool,
    minimum: Option<f64>,
    maximum: Option<f64>,
    min_items: Option<f64>,
    max_items: Option<f64>,
    options: Vec<Choice>,
    rendered_options: Vec<Choice>,
}

/// `parseBooleanElicitationAnswer`
fn boolean_answer(raw: &Value) -> Option<bool> {
    if let Some(answer) = raw.as_bool() {
        return Some(answer);
    }
    match trim(raw.as_str()?).to_lowercase().as_str() {
        "true" | "yes" | "y" | "1" | "是" => Some(true),
        "false" | "no" | "n" | "0" | "否" => Some(false),
        _ => None,
    }
}

/// `parseNumberElicitationAnswer`
fn number_answer(raw: &Value, field: &FormField) -> Option<f64> {
    let parsed = match raw {
        Value::Number(_) => raw.as_f64(),
        Value::String(text) => Some(trim(text)).filter(|text| !text.is_empty()).map(number::from_text),
        _ => None,
    }?;
    let fits = parsed.is_finite()
        && (field.kind != FieldKind::Integer || parsed.fract() == 0.0)
        && field.minimum.is_none_or(|minimum| parsed >= minimum)
        && field.maximum.is_none_or(|maximum| parsed <= maximum);
    fits.then_some(parsed)
}

/// `matchElicitationOption`
fn match_option<'a>(options: &'a [Choice], raw: &str) -> Option<&'a Choice> {
    let lower = trim(raw).to_lowercase();
    options.iter().find(|option| option.label.to_lowercase() == lower).or_else(|| options.iter().find(|option| option.value.to_lowercase() == lower))
}

/// Finds the labels and values of the options one after another in a text, so
/// that labels with commas in them still parse cleanly.
struct Labels<'a> {
    text: &'a str,
    /// The option, its label or value in lower case, and that text's length.
    candidates: Vec<(usize, String, usize)>,
}

enum Step {
    None,
    /// The label ends the text.
    End,
    /// After the comma.
    Next(usize),
}

impl<'a> Labels<'a> {
    fn new(text: &'a str, options: &[Choice]) -> Self {
        let both = options.iter().enumerate().flat_map(|(index, option)| [(index, &option.label), (index, &option.value)]);
        Self { text, candidates: both.map(|(index, text)| (index, text.to_lowercase(), len16(text))).collect() }
    }

    fn step(&self, offset: usize, candidate: usize) -> Step {
        let (_, lower, length) = &self.candidates[candidate];
        let rest = &self.text[offset..];
        let mut units = 0;
        let end = rest.char_indices().find(|(_, char)| {
            let is_end = units >= *length;
            units += char.len_utf16();
            is_end
        });
        let end = end.map_or(rest.len(), |(at, _)| at);
        if len16(&rest[..end]) != *length || rest[..end].to_lowercase() != *lower {
            return Step::None;
        }
        if end == rest.len() {
            return Step::End;
        }
        match rest[end..].strip_prefix(',') {
            Some(after) => Step::Next(self.text.len() - trim_start(after).len()),
            None => Step::None,
        }
    }

    /// The options that make up the whole text.
    fn exact(&self) -> Option<Vec<usize>> {
        let mut path = Vec::new();
        let mut open = vec![(0, 0)];
        let mut failed = HashSet::new();
        while let Some((offset, candidate)) = open.last_mut() {
            if *candidate == self.candidates.len() {
                failed.insert(*offset);
                open.pop();
                path.pop();
                continue;
            }
            let option = self.candidates[*candidate].0;
            let step = self.step(*offset, *candidate);
            *candidate += 1;
            match step {
                Step::None => {}
                Step::Next(next) if next < self.text.len() => {
                    if !failed.contains(&next) {
                        path.push(option);
                        open.push((next, 0));
                    }
                }
                Step::End | Step::Next(_) => {
                    path.push(option);
                    return Some(path);
                }
            }
        }
        None
    }

    /// The most options from the left, and the text after them.
    fn longest(&self) -> Option<(Vec<usize>, Option<String>)> {
        let mut best: Option<(Vec<usize>, Option<String>)> = None;
        let mut path = Vec::new();
        let mut open = vec![(0, 0)];
        // From one place the same options follow, so only a longer way there can find more.
        let mut seen: HashMap<usize, usize> = HashMap::new();
        while let Some((offset, candidate)) = open.last_mut() {
            if *candidate == self.candidates.len() {
                open.pop();
                path.pop();
                continue;
            }
            let option = self.candidates[*candidate].0;
            let step = self.step(*offset, *candidate);
            *candidate += 1;
            let length = path.len() + 1;
            let is_longer = best.as_ref().is_none_or(|(selected, _)| length > selected.len());
            let with = |rest: Option<String>| Some((path.iter().copied().chain([option]).collect(), rest));
            match step {
                Step::None => {}
                Step::End => {
                    if is_longer {
                        best = with(None);
                    }
                }
                Step::Next(next) => {
                    let rest = trim(&self.text[next..]);
                    if is_longer {
                        best = with(Some(rest.to_owned()).filter(|rest| !rest.is_empty()));
                    }
                    if next < self.text.len() && seen.get(&next).is_none_or(|known| *known < length) {
                        seen.insert(next, length);
                        path.push(option);
                        open.push((next, 0));
                    }
                }
            }
        }
        best
    }
}

fn values_of(options: &[Choice], selected: &[usize]) -> Vec<String> {
    selected.iter().map(|index| options[*index].value.clone()).collect()
}

/// `parseMultiSelectElicitationAnswer`
fn multi_select_answer(raw: &Value, options: &[Choice]) -> Option<Vec<String>> {
    let map_entry = |entry: &str| {
        let entry = trim(entry);
        match options {
            _ if entry.is_empty() => None,
            [] => Some(entry.to_owned()),
            _ => match_option(options, entry).map(|option| option.value.clone()),
        }
    };
    if let Some(items) = raw.as_array() {
        return items.iter().map(|item| map_entry(item.as_str()?)).collect();
    }
    let text = trim(raw.as_str()?);
    if text.is_empty() {
        return Some(Vec::new());
    }
    // Match labels greedily from left to right so option labels containing commas still parse cleanly.
    if let Some(exact) = Labels::new(text, options).exact() {
        return Some(values_of(options, &exact));
    }
    text.split(',').filter(|part| !trim(part).is_empty()).map(map_entry).collect()
}

/// `parseMultiSelectElicitationWithOther`: the options, and what the owner wrote besides.
fn multi_select_with_other(raw: &Value, options: &[Choice]) -> Option<(Vec<String>, Option<String>)> {
    if let Some(items) = raw.as_array() {
        let (mut selected, mut unmatched) = (Vec::new(), Vec::new());
        for item in items {
            let text = trim(item.as_str()?);
            if text.is_empty() {
                continue;
            }
            match match_option(options, text) {
                Some(option) => selected.push(option.value.clone()),
                None => unmatched.push(text),
            }
        }
        return Some((selected, (!unmatched.is_empty()).then(|| unmatched.join(", "))));
    }
    let text = trim(raw.as_str()?);
    if text.is_empty() {
        return Some((Vec::new(), None));
    }
    if !options.is_empty() {
        if let Some(exact) = multi_select_answer(raw, options) {
            return Some((exact, None));
        }
        // Match known option labels from left to right and route any trailing free text to `other`.
        if let Some((selected, other)) = Labels::new(text, options).longest() {
            return Some((values_of(options, &selected), other));
        }
    }
    Some((Vec::new(), Some(text.to_owned())))
}

/// The questions of a native `ask_question` call: text and whether several answers fit.
fn ask_question_entries(tool: &ToolState) -> Option<Vec<(String, bool)>> {
    if tool.name != "ask_question" {
        return None;
    }
    let questions = as_record(tool.raw_input.as_deref())?.arr_prop("questions").filter(|questions| !questions.is_empty())?;
    let entry = |item: &Value| {
        let question = trim(item.str_prop("question")?);
        let is_multi_select = item.bool_prop("is_multi_select") == Some(true) || item.bool_prop("isMultiSelect") == Some(true);
        (!question.is_empty()).then(|| (question.to_owned(), is_multi_select))
    };
    questions.iter().map(entry).collect()
}

fn is_constrained_choice(schema: &Value) -> bool {
    let has = |schema: &Value, key: &str| schema.arr_prop(key).is_some_and(|choices| !choices.is_empty());
    match FieldKind::of(schema) {
        Some(FieldKind::String) => has(schema, "oneOf") || has(schema, "enum"),
        // Keep array schemas with explicit minItems/maxItems separate from any companion text field:
        // UI minSelections/maxSelections counts options + free text together, whereas JSON Schema bounds apply only to the array.
        Some(FieldKind::Array) => {
            let has_choices = schema.prop("items").is_some_and(|items| has(items, "anyOf") || has(items, "enum"));
            has_choices && schema.f64_prop("minItems").is_none() && schema.f64_prop("maxItems").is_none()
        }
        _ => false,
    }
}

fn is_plain_optional_other(schema: &Value) -> bool {
    if FieldKind::of(schema) != Some(FieldKind::String) || schema.arr_prop("enum").is_some() || schema.arr_prop("oneOf").is_some() {
        return false;
    }
    if ["format", "pattern"].iter().any(|key| schema.prop(key).is_some_and(ValueExt::truthy)) || schema.f64_prop("minLength").is_some() {
        return false;
    }
    matches!(trim(schema.str_prop("title").unwrap_or_default()).to_lowercase().as_str(), "" | "other")
}

/// Identify optional custom-answer (`<choiceKey>_other`) fields that the protocol
/// explicitly attributes to a specific choice field. Never groups by title or
/// adjacency alone, so standalone fields titled "Other" remain separate.
fn companion_other_fields(form: &[(&str, &Value)], required: &HashSet<&str>, tracked: Option<&ToolState>) -> HashMap<String, String> {
    let question_number = |key: &str| re!(r"^q([1-9]\d*)$").exec(key).map(|found| found.at(1).to_owned());
    let asked = tracked.and_then(ask_question_entries).filter(|asked| {
        form.iter().all(|(key, _)| {
            let index = question_number(key).or_else(|| question_number(key.strip_suffix("_other")?));
            index.and_then(|index| index.parse::<usize>().ok()).is_some_and(|index| index <= asked.len())
        })
    });
    let mut companions = HashMap::new();
    for (key, schema) in form {
        if required.contains(key) || !is_constrained_choice(schema) {
            continue;
        }
        let other_key = format!("{key}_other");
        let Some((_, other)) = form.iter().find(|(key, _)| *key == other_key) else { continue };
        let title = trim(schema.str_prop("title").unwrap_or_default());
        if required.contains(other_key.as_str()) || !is_plain_optional_other(other) || title.is_empty() {
            continue;
        }
        let description = trim(other.str_prop("description").unwrap_or_default());
        let targets_choice = || {
            let found = re!(r"^optional free-form answer to:\s*([\s\S]+)$", "i").exec(description);
            found.is_some_and(|found| trim(found.at(1)) == title)
        };
        // Tool-call correlation only applies when description is omitted; any independent
        // description (not explicitly targeting this choice title) must remain a separate question.
        let matches_tool = || {
            let index: usize = question_number(key).filter(|_| description.is_empty())?.parse().ok()?;
            let (question, is_multi_select) = asked.as_ref()?.get(index - 1)?;
            Some(question == title && *is_multi_select == (FieldKind::of(schema) == Some(FieldKind::Array)))
        };
        if targets_choice() || matches_tool() == Some(true) {
            companions.insert((*key).to_owned(), other_key);
        }
    }
    companions
}

fn titled_choices(choices: &[Value]) -> Vec<Choice> {
    let choice = |option: &Value| {
        let value = option.str_prop("const").unwrap_or_default().to_owned();
        let title = trim(option.str_prop("title").unwrap_or_default());
        let description = option.str_prop("description").map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
        Choice { label: if title.is_empty() { value.clone() } else { title.to_owned() }, value, description }
    };
    choices.iter().map(choice).collect()
}

fn plain_choices(choices: &[Value]) -> Vec<Choice> {
    let texts = choices.iter().filter_map(Value::as_str);
    texts.map(|text| Choice { label: text.to_owned(), value: text.to_owned(), description: None }).collect()
}

/// The form as questions. `None`: it cannot be shown.
fn read_form(request: &Value, locale: Option<Locale>, tracked: Option<&ToolState>) -> Option<(Vec<FormField>, Vec<Value>)> {
    let schema = request.prop("requestedSchema")?;
    let form = entries(schema.obj_prop("properties")?);
    if form.is_empty() || form.iter().any(|(_, schema)| FieldKind::of(schema).is_none()) {
        return None;
    }
    let required: HashSet<&str> = schema.arr_prop("required").into_iter().flatten().filter_map(Value::as_str).collect();
    let companions = companion_other_fields(&form, &required, tracked);
    let consumed: HashSet<&str> = companions.values().map(String::as_str).collect();
    let is_chinese = locale == Some(Locale::Zh);
    let text = |value: &Value, key: &str| value.str_prop(key).map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
    let mut answer_keys: HashSet<String> = HashSet::new();
    let mut rendered = 0;
    let (mut fields, mut questions): (Vec<FormField>, Vec<Value>) = Default::default();
    for (key, property) in &form {
        if consumed.contains(key) {
            continue;
        }
        let kind = FieldKind::of(property)?;
        let other_key = companions.get(*key).cloned();
        let number = questions.len() + 1;
        let header = text(property, "title").or_else(|| text(schema, "title")).unwrap_or_else(|| format!("Question {number}"));
        let message = || text(request, "message").filter(|_| other_key.is_none() && form.len() == 1);
        let base_question = text(property, "description").or_else(message).unwrap_or_else(|| header.clone());
        let mut answer_key = base_question.clone();
        if answer_keys.contains(&answer_key) {
            answer_key = format!("{base_question} ({number})");
        }
        while answer_keys.contains(&answer_key) {
            answer_key = format!("{answer_key} ({key})");
        }
        answer_keys.insert(answer_key.clone());
        let choices = |schema: &Value, titled: &str| {
            schema.arr_prop(titled).map(|choices| titled_choices(choices)).or_else(|| schema.arr_prop("enum").map(|choices| plain_choices(choices)))
        };
        let options = match kind {
            FieldKind::String => choices(property, "oneOf"),
            FieldKind::Boolean => {
                let labels = if is_chinese { ["是", "否"] } else { ["Yes", "No"] };
                let choice = |(label, value): (&str, &str)| Choice { label: label.to_owned(), value: value.to_owned(), description: None };
                Some(labels.into_iter().zip(["true", "false"]).map(choice).collect())
            }
            FieldKind::Number | FieldKind::Integer => None,
            FieldKind::Array => Some(choices(property.prop("items")?, "anyOf")?),
        };
        let bound = |key: &str, of: &[FieldKind]| property.f64_prop(key).filter(|bound| of.contains(&kind) && bound.is_finite());
        const NUMBERS: [FieldKind; 2] = [FieldKind::Number, FieldKind::Integer];
        let constrained = options.is_some();
        let options = options.unwrap_or_default();
        let allow_free_text = !constrained || other_key.is_some();
        // Mirror card-actions.ts normalizeAskUserQuestions: blank option labels are
        // dropped before rendering, and a constrained question with zero non-blank
        // options is omitted from the rendered card. Track the exact rendered option
        // list and rendered question index so structured selection indices stay aligned.
        let rendered_options: Vec<Choice> = options.iter().filter(|option| !trim(&option.label).is_empty()).cloned().collect();
        let is_rendered = !trim(&answer_key).is_empty() && (!rendered_options.is_empty() || allow_free_text);
        let field = FormField {
            key: (*key).to_owned(),
            other_key,
            answer_key,
            rendered_question_index: is_rendered.then_some(rendered),
            kind,
            required: required.contains(key),
            constrained,
            minimum: bound("minimum", &NUMBERS),
            maximum: bound("maximum", &NUMBERS),
            min_items: bound("minItems", &[FieldKind::Array]),
            max_items: bound("maxItems", &[FieldKind::Array]),
            options,
            rendered_options,
        };
        rendered += usize::from(is_rendered);
        let shown = field.rendered_options.iter().map(|option| obj! { "label": option.label.clone(), "description" ?: option.description.clone() });
        questions.push(obj! {
            "question": field.answer_key.clone(),
            "header": header,
            "multi_select": kind == FieldKind::Array,
            "required": field.required,
            "allowFreeText": allow_free_text,
            "min_selections" ?: field.min_items.map(number::to_value),
            "max_selections" ?: field.max_items.map(number::to_value),
            "options": shown.collect::<Vec<Value>>(),
        });
        fields.push(field);
    }
    Some((fields, questions))
}

/// The answers of the App: per question as text, and as positions of options.
struct Answers<'a> {
    answers: Option<&'a Value>,
    selections: Option<&'a [Value]>,
    by_question: HashMap<&'a str, &'a Value>,
    /// The questions as shown; an answer under one of these is that question's.
    shown: HashSet<&'a str>,
}

/// The answer to one question as positions of options and a text.
struct Picked {
    values: Vec<String>,
    text: String,
}

/// The answer does not fit the form.
struct Declined;

impl<'a> Answers<'a> {
    fn new(updated_input: Option<&'a Value>, fields: &'a [FormField]) -> Self {
        let updated_input = as_record(updated_input);
        let selections = updated_input.and_then(|input| input.arr_prop("selections")).map(Vec::as_slice);
        let mut by_question = HashMap::new();
        for entry in selections.unwrap_or_default() {
            if let Some(question) = entry.str_prop("question").filter(|question| !question.is_empty()) {
                by_question.entry(question).or_insert(entry);
            }
        }
        Self {
            answers: updated_input.and_then(|input| as_record(input.prop("answers"))),
            selections,
            by_question,
            shown: fields.iter().map(|field| field.answer_key.as_str()).collect(),
        }
    }

    fn raw(&self, field: &FormField) -> Option<&'a Value> {
        let answers = self.answers?;
        let by_key = || answers.prop(&field.key).filter(|_| !self.shown.contains(field.key.as_str()));
        let raw = answers.prop(&field.answer_key).or_else(by_key)?;
        let is_missing = raw.is_null() || raw.as_str().is_some_and(|text| trim(text).is_empty());
        (!is_missing).then_some(raw)
    }

    fn other(&self, other_key: &str) -> Option<String> {
        if self.shown.contains(other_key) {
            return None;
        }
        self.answers?.str_prop(other_key).map(trim).filter(|text| !text.is_empty()).map(str::to_owned)
    }

    fn picked(&self, field: &FormField) -> Result<Option<Picked>, Declined> {
        let entry = if self.by_question.is_empty() {
            as_record(self.selections.and_then(|selections| selections.get(field.rendered_question_index?)))
        } else {
            self.by_question.get(field.answer_key.as_str()).copied()
        };
        let Some(entry) = entry else { return Ok(None) };
        let Some(positions) = entry.arr_prop("options") else { return Ok(None) };
        let value = |position: &Value| {
            let option = safe_integer(position).and_then(|position| field.rendered_options.get(usize::try_from(position).ok()?));
            option.map(|option| option.value.clone()).ok_or(Declined)
        };
        let values = positions.iter().map(value).collect::<Result<_, _>>()?;
        Ok(Some(Picked { values, text: trim(entry.str_prop("text").unwrap_or_default()).to_owned() }))
    }
}

/// What the form gets for one field: under its own key and under its companion's.
fn fill_field(field: &FormField, answers: &Answers, content: &mut Map<String, Value>) -> Result<(), Declined> {
    let picked = answers.picked(field)?;
    if let Some(other_key) = &field.other_key {
        return fill_with_other(field, other_key, answers, picked, content);
    }
    let mut put = |value: Value| {
        content.insert(field.key.clone(), value);
        Ok(())
    };
    let nothing = || if field.required { Err(Declined) } else { Ok(()) };
    let bounded = |values: Vec<String>| {
        let count = values.len() as f64;
        let fits = field.min_items.is_none_or(|least| count >= least) && field.max_items.is_none_or(|most| count <= most);
        if fits { Ok(json!(values)) } else { Err(Declined) }
    };
    let is_number = matches!(field.kind, FieldKind::Number | FieldKind::Integer);
    if let Some(Picked { mut values, text }) = picked {
        if !field.constrained {
            return match text {
                text if text.is_empty() => nothing(),
                text if is_number => put(number::to_value(number_answer(&text.into(), field).ok_or(Declined)?)),
                text => put(text.into()),
            };
        }
        return match field.kind {
            _ if values.is_empty() => nothing(),
            FieldKind::Array => put(bounded(values)?),
            _ if values.len() > 1 => Err(Declined),
            FieldKind::Boolean => put(boolean_answer(&values.remove(0).into()).ok_or(Declined)?.into()),
            _ => put(values.remove(0).into()),
        };
    }
    let Some(raw) = answers.raw(field) else { return nothing() };
    match field.kind {
        FieldKind::Boolean => put(boolean_answer(raw).ok_or(Declined)?.into()),
        FieldKind::Number | FieldKind::Integer => put(number::to_value(number_answer(raw, field).ok_or(Declined)?)),
        FieldKind::Array => {
            let values = multi_select_answer(raw, &field.options).ok_or(Declined)?;
            if field.required && values.is_empty() { Err(Declined) } else { put(bounded(values)?) }
        }
        FieldKind::String => {
            let text = trim(raw.as_str().ok_or(Declined)?);
            if field.constrained { put(match_option(&field.options, text).ok_or(Declined)?.value.clone().into()) } else { put(text.into()) }
        }
    }
}

fn fill_with_other(field: &FormField, other_key: &str, answers: &Answers, picked: Option<Picked>, content: &mut Map<String, Value>) -> Result<(), Declined> {
    let is_array = field.kind == FieldKind::Array;
    let (chosen, other) = if let Some(Picked { mut values, text }) = picked {
        let other = Some(text).filter(|text| !text.is_empty());
        if is_array {
            ((!values.is_empty()).then(|| json!(values)), other)
        } else if values.len() > 1 {
            return Err(Declined);
        } else if let Some(value) = values.pop() {
            (Some(value.into()), None)
        } else {
            (None, other)
        }
    } else {
        let explicit = answers.other(other_key);
        match answers.raw(field) {
            None => (None, explicit),
            Some(raw) if is_array => {
                let (selected, other) = multi_select_with_other(raw, &field.options).ok_or(Declined)?;
                ((!selected.is_empty()).then(|| json!(selected)), other.or(explicit))
            }
            Some(raw) => {
                let text = trim(raw.as_str().ok_or(Declined)?);
                match match_option(&field.options, text) {
                    Some(option) => (Some(option.value.clone().into()), explicit),
                    None => (None, Some(text.to_owned())),
                }
            }
        }
    };
    content.extend(chosen.map(|chosen| (field.key.clone(), chosen)));
    content.extend(other.map(|other| (other_key.to_owned(), other.into())));
    Ok(())
}

impl Adapter {
    pub async fn handle_elicitation(self: &Rc<Self>, worker: &Rc<Worker>, request: &Value) -> Value {
        let action = |action: &str| json!({ "action": action });
        let Some(session_id) = worker.session_id.get().filter(|id| !worker.removed.get() && request.str_prop("sessionId") == Some(id.as_str())) else {
            return action("cancel");
        };
        let turn = worker.turn.get().filter(|turn| !turn.done.get());
        if let Some(turn) = &turn {
            turn.saw_activity.set(true);
        }
        // The connection lets a form through only with a schema that fits.
        if request.str_prop("mode") != Some("form") {
            return action("cancel");
        }
        // An elicitation request arriving while no turn owns this session has no
        // owner who could answer it: decline cleanly rather than borrowing a previous turn's handler.
        let Some(turn) = turn.filter(|turn| !turn.stop_requested.get()) else { return action("decline") };
        let Some(ask) = turn.on_approval_request.clone() else { return action("decline") };
        worker.last_activity_at.set(self.now());
        let worker_name = extract_worker_attribution(request.prop("_meta"), request.prop("toolCall"), None);
        let tracked = request.str_prop("toolCallId").filter(|id| !id.is_empty()).and_then(|id| worker.tool(id));
        let form = read_form(request, turn.locale, tracked.as_ref().map(|tool| tool.borrow()).as_deref());
        let Some((fields, questions)) = form else { return action("decline") };
        let approval = ApprovalRequest {
            engine: Engine::Antigravity,
            tool_name: "AskUserQuestion".to_owned(),
            tool_input: json!({ "questions": questions }),
            worker_name,
            cwd: Some(worker.workspace_path.clone()),
            session_id: Some(session_id),
            abort_signal: Some(turn.approvals.signal()),
            permission_suggestions: None,
            approval_scopes: None,
            supports_answer_progress: false,
        };
        let decision = self.ask_owner(worker, &turn, &ask, approval).await;
        if turn.done.get() || turn.stop_requested.get() || worker.removed.get() || worker.closing.is_some() {
            return action("cancel");
        }
        let ApprovalDecision::Allow { updated_input, .. } = decision else { return action("decline") };
        let answers = Answers::new(updated_input.as_ref(), &fields);
        let mut content = Map::new();
        for field in &fields {
            if fill_field(field, &answers, &mut content).is_err() {
                return action("decline");
            }
        }
        json!({ "action": "accept", "content": content })
    }
}

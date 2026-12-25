//! Which options a Pi question card answer picked, by position.
//!
//! The shared question card reports `answers` by label, and it trims question
//! text and labels. Equal labels, labels that differ only in surrounding
//! whitespace and labels containing commas are therefore indistinguishable
//! there. For Pi requests only, the card also reports `selections`: for each
//! question, the positions of the picked options and any free text. Pi maps
//! those positions back to the values it offered; other engines keep their
//! existing `answers` contract.
//!
//! Positions line up with what Pi sent only while the card keeps every
//! question and option, and it drops blank ones. `pi_question_text` keeps text
//! non-blank without changing text that is already visible.
use tb_js::Value;
use tb_js::json::ValueExt;
use tb_js::string::trim;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PiQuestionSelection {
    /// Positions in the options Pi sent, without duplicates.
    pub options: Vec<usize>,
    /// Free text exactly as submitted, when the question accepted it.
    pub text: Option<String>,
}

/// `value` unless it is blank, which the shared card would drop.
pub fn pi_question_text<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if trim(value).is_empty() { fallback } else { value }
}

/// The card's positional answer for one question, or `None` when the answer
/// carries none (an older surface): callers then use the label answer. When
/// `selections` is present at all, a malformed entry picks nothing.
pub fn pi_question_selection(updated_input: Option<&Value>, question_index: usize) -> Option<PiQuestionSelection> {
    let entry = updated_input?.arr_prop("selections")?.get(question_index);
    let mut options = Vec::new();
    for position in entry.and_then(|entry| entry.arr_prop("options")).into_iter().flatten() {
        // `Number.isInteger`: a position beyond any array is still a position.
        let Some(position) = position.as_f64().filter(|position| position.fract() == 0.0 && *position >= 0.0) else { continue };
        let position = position as usize;
        if !options.contains(&position) {
            options.push(position);
        }
    }
    Some(PiQuestionSelection { options, text: entry.and_then(|entry| entry.str_prop("text")).map(str::to_owned) })
}

/// The label answer, keyed by the question text as sent or as the card trimmed it.
pub fn pi_label_answer<'a>(updated_input: Option<&'a Value>, question: &str) -> Option<&'a Value> {
    let answers = updated_input?.obj_prop("answers")?;
    answers.get(question).or_else(|| answers.get(trim(question)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiLabelMatch<T> {
    Value(T),
    None,
    Ambiguous,
}

/// The single value a label-only answer names. The card shows labels trimmed,
/// so every option whose trimmed label equals the trimmed answer is a
/// candidate, even when one of them matches exactly: an exact match must not
/// hide a collision the owner could not see. Several candidates with one value
/// (the same option offered twice) still name that value.
pub fn pi_label_value<'a, T: PartialEq>(options: impl IntoIterator<Item = (&'a str, T)>, answer: &str) -> PiLabelMatch<T> {
    let wanted = trim(answer);
    let mut found = None;
    for (_, value) in options.into_iter().filter(|(label, _)| trim(label) == wanted) {
        match &found {
            Some(first) if *first != value => return PiLabelMatch::Ambiguous,
            Some(_) => {}
            None => found = Some(value),
        }
    }
    found.map_or(PiLabelMatch::None, PiLabelMatch::Value)
}

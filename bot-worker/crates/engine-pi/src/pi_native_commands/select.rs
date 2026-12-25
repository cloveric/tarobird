//! Questions with a list to choose from, and lists as text.
use tb_js::Res;
use tb_js::string::trim;

use super::{NARROW_ROUNDS, PI_COMMAND_CARD_LIMIT, PiCommandAnswer, PiCommandChoice, PiCommandQuestion, PiCommandText, Reply, Run};

pub(super) enum SingleAnswer {
    Cancelled,
    Value(String),
    Text(String),
}

async fn ask_any(run: &Run, question: PiCommandQuestion) -> Res<PiCommandAnswer> {
    // Callers check first that the surface can show a card.
    let Some(ask) = &run.context.ask else { return Ok(PiCommandAnswer::Cancelled) };
    run.live()?;
    let answer = ask(question).await?;
    run.live()?;
    Ok(answer)
}

/// A single-choice question. A surface that answers it with several values changes nothing.
pub(super) async fn ask(run: &Run, question: PiCommandQuestion) -> Res<SingleAnswer> {
    Ok(match ask_any(run, question).await? {
        PiCommandAnswer::Cancelled => SingleAnswer::Cancelled,
        PiCommandAnswer::Value(value) => SingleAnswer::Value(value),
        PiCommandAnswer::Text(text) => SingleAnswer::Text(text),
        PiCommandAnswer::Values(mut values) if values.len() == 1 => SingleAnswer::Value(values.remove(0)),
        PiCommandAnswer::Values(_) => SingleAnswer::Cancelled,
    })
}

#[derive(Clone)]
pub(super) struct ListItem<T> {
    pub choice: PiCommandChoice,
    pub search: String,
    pub item: T,
}

pub(super) struct PickInput<'a, T> {
    pub title: &'a str,
    pub message: &'a str,
    pub placeholder: &'a str,
    pub items: Vec<ListItem<T>>,
}

pub(super) enum Picked<T> {
    Item(T),
    Cancelled,
    Reply(String),
}

/// One card for short lists; longer ones show the first page and accept text to narrow, round by round.
pub(super) async fn choose<T: Clone>(run: &Run, input: PickInput<'_, T>, multiple: bool) -> Res<Picked<Vec<T>>> {
    let mut pool = input.items;
    let mut note = String::new();
    for _ in 0..NARROW_ROUNDS {
        let paged = pool.len() > PI_COMMAND_CARD_LIMIT;
        let shown = &pool[..pool.len().min(PI_COMMAND_CARD_LIMIT)];
        let hint = if paged { (run.t.narrow_hint)(shown.len() as f64, pool.len() as f64) } else { String::new() };
        let question = PiCommandQuestion {
            title: input.title.to_owned(),
            message: Some(run.sentences(&[&note, input.message, &hint])),
            options: shown.iter().map(|entry| entry.choice.clone()).collect(),
            multiple,
            text: paged.then(|| PiCommandText { placeholder: Some(input.placeholder.to_owned()), ..PiCommandText::default() }),
        };
        let values = match ask_any(run, question).await? {
            PiCommandAnswer::Cancelled => return Ok(Picked::Cancelled),
            PiCommandAnswer::Value(value) => vec![value],
            PiCommandAnswer::Values(values) => {
                let mut distinct: Vec<String> = Vec::with_capacity(values.len());
                for value in values {
                    if !distinct.contains(&value) {
                        distinct.push(value);
                    }
                }
                distinct
            }
            PiCommandAnswer::Text(text) => {
                let needle = trim(&text).to_lowercase();
                if needle.is_empty() {
                    return Ok(Picked::Cancelled);
                }
                let mut narrowed: Vec<_> = pool.iter().filter(|entry| entry.search.contains(&needle)).cloned().collect();
                match narrowed.len() {
                    0 => note = (run.t.narrow_none)(&text),
                    1 => return Ok(Picked::Item(vec![narrowed.remove(0).item])),
                    _ => {
                        pool = narrowed;
                        note.clear();
                    }
                }
                continue;
            }
        };
        if !multiple && values.len() != 1 {
            return Ok(Picked::Cancelled);
        }
        let mut hits = Vec::with_capacity(values.len());
        for value in values {
            // One value outside the list voids the whole answer: nothing is applied on a partial match.
            let Some(hit) = pool.iter().find(|entry| entry.choice.value == value) else {
                return Ok(Picked::Reply(run.t.invalid_choice.to_owned()));
            };
            hits.push(hit.item.clone());
        }
        return Ok(Picked::Item(hits));
    }
    Ok(Picked::Reply(run.t.too_many_rounds.to_owned()))
}

pub(super) async fn pick<T: Clone>(run: &Run, input: PickInput<'_, T>) -> Res<Picked<T>> {
    Ok(match choose(run, input, false).await? {
        Picked::Item(items) => items.into_iter().next().map_or(Picked::Cancelled, Picked::Item),
        Picked::Cancelled => Picked::Cancelled,
        Picked::Reply(text) => Picked::Reply(text),
    })
}

/// The chosen item, or the reply that ends the command.
pub(super) fn chosen<T>(run: &Run, picked: Picked<T>) -> Result<T, Reply> {
    match picked {
        Picked::Item(item) => Ok(item),
        Picked::Cancelled => Err(Reply::new(run.t.cancelled)),
        Picked::Reply(text) => Err(Reply::new(text)),
    }
}

/// Bounded text listing for surfaces without cards.
pub(super) fn listing(run: &Run, lines: impl IntoIterator<Item = String>) -> String {
    let mut lines = lines.into_iter();
    let mut shown: Vec<String> = lines.by_ref().take(PI_COMMAND_CARD_LIMIT).collect();
    let rest = lines.count();
    if rest > 0 {
        shown.push((run.t.more)(rest as f64));
    }
    shown.join("\n")
}

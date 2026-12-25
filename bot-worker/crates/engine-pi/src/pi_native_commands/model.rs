//! /model and /scoped-models
use std::collections::HashSet;
use std::rc::Rc;

use tb_js::string::{join_present, trim};
use tb_js::{Res, Value};

use super::select::{ListItem, PickInput, choose, chosen, listing, pick};
use super::{NARROW_ROUNDS, PI_COMMAND_CARD_LIMIT, PiCommandChoice, Reply, Run, one_line};
use crate::pi_native_types::{PiNativeModelScope, PiNativeState};
use crate::pi_rpc_protocol::PiModelRef;
use tb_config::pi_models::parse_pi_models;

struct ModelRow {
    id: String,
    provider: String,
    model_id: String,
    name: String,
    reference: String,
}

fn model_rows(raw: &[Value]) -> Vec<Rc<ModelRow>> {
    parse_pi_models(raw)
        .into_iter()
        .map(|choice| {
            let (provider, model_id, label) = (choice.provider.unwrap_or_default(), choice.model_id.unwrap_or_default(), choice.label.unwrap_or_default());
            let name = label.strip_suffix(&format!(" · {provider}")).unwrap_or(&label).to_owned();
            Rc::new(ModelRow { id: choice.id, reference: format!("{provider}/{model_id}"), provider, model_id, name })
        })
        .collect()
}

/// Pi's exact rules first (id or provider/id, case-insensitive: model-resolver.ts:236-266), then a substring over id and name. Never picks among several.
fn resolve_model(rows: &[Rc<ModelRow>], reference: &str) -> Vec<Rc<ModelRow>> {
    let lower = reference.to_lowercase();
    let rules: [&dyn Fn(&ModelRow) -> bool; 4] = [
        &|row| row.reference == reference || row.id == reference,
        &|row| row.reference.to_lowercase() == lower || row.id.to_lowercase() == lower,
        &|row| row.model_id == reference,
        &|row| row.model_id.to_lowercase() == lower,
    ];
    let matching = |rule: &dyn Fn(&ModelRow) -> bool| rows.iter().filter(|row| rule(row)).cloned().collect::<Vec<_>>();
    rules
        .into_iter()
        .map(matching)
        .find(|matches| !matches.is_empty())
        .unwrap_or_else(|| matching(&|row| [&row.model_id, &row.name, &row.reference].iter().any(|text| text.to_lowercase().contains(&lower))))
}

/// Never a model value: those are `provider/id` and always contain a slash.
const ALL_MODELS: &str = "all-models";
/// The scope's provider card prefixes its provider values, so this cannot be one of them.
const SAVE_SCOPE: &str = "save-scope";
const PROVIDER_VALUE: &str = "provider:";

fn ref_text(model: &PiModelRef) -> String {
    format!("{}/{}", model.provider, model.model_id)
}

/// Scoped models first, in scope order, as the terminal's selector shows them; then the rest in catalog order.
fn scoped_first(rows: &[Rc<ModelRow>], scope: &[PiModelRef]) -> (Vec<Rc<ModelRow>>, HashSet<String>) {
    let mut scoped = HashSet::new();
    let mut ordered = Vec::with_capacity(rows.len());
    for model in scope {
        let row = rows.iter().find(|row| row.provider == model.provider && row.model_id == model.model_id);
        if let Some(row) = row
            && scoped.insert(row.id.clone())
        {
            ordered.push(row.clone());
        }
    }
    ordered.extend(rows.iter().filter(|row| !scoped.contains(&row.id)).cloned());
    (ordered, scoped)
}

fn model_item(run: &Run, row: &Rc<ModelRow>, current: Option<&str>, scoped: &HashSet<String>) -> ListItem<Rc<ModelRow>> {
    let notes = [
        if row.name != row.model_id { row.name.clone() } else { String::new() },
        if scoped.contains(&row.id) { run.t.scope_in_scope.to_owned() } else { String::new() },
        if Some(row.reference.as_str()) == current { run.t.current.to_owned() } else { String::new() },
    ];
    let notes = join_present(&notes, " · ");
    ListItem {
        choice: PiCommandChoice::new(&row.reference, &row.id).described((!notes.is_empty()).then_some(notes)),
        search: format!("{}\n{}", row.reference, row.name).to_lowercase(),
        item: row.clone(),
    }
}

fn distinct_providers(rows: &[Rc<ModelRow>]) -> Vec<String> {
    let mut providers: Vec<String> = Vec::new();
    for row in rows {
        if !providers.contains(&row.provider) {
            providers.push(row.provider.clone());
        }
    }
    providers
}

fn count_of(rows: &[Rc<ModelRow>], provider: &str) -> f64 {
    rows.iter().filter(|row| row.provider == provider).count() as f64
}

async fn apply_model(run: &Run, row: &ModelRow, before: &PiNativeState) -> Res<Reply> {
    let state = run.call(run.controls().set_model(run.session_id(), Some(PiModelRef::new(&row.provider, &row.model_id)))).await?;
    let model = state.model.as_ref();
    let reference = model.map_or_else(|| row.reference.clone(), |model| format!("{}/{}", model.provider, model.model_id));
    let name = model.map(|model| model.name.as_str()).filter(|name| !name.is_empty()).unwrap_or(&row.name);
    Ok(Reply::new((run.t.model_set)(name, &reference, &state.thinking_level, Some(&before.thinking_level))))
}

pub(super) async fn model_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let loaded = async {
        let raw = run.start(|controls, id| Box::pin(async move { controls.list_models(&id).await }));
        let before = run.start(|controls, id| Box::pin(async move { controls.get_state(&id).await }));
        // The Bot's scope only orders and marks the list, so failing to read it must not block `/model`.
        let scope = run.start(|controls, id| Box::pin(async move { Ok(controls.get_model_scope(&id).await.map(|scope| scope.scope).unwrap_or_default()) }));
        futures_util::try_join!(raw, before, scope)
    };
    let (raw, before, scope) = run.call(loaded).await?;
    let (rows, scoped) = scoped_first(&model_rows(&raw), &scope);
    if rows.is_empty() {
        return Ok(Reply::new(t.no_models));
    }
    let current = before.model.as_ref().map(|model| format!("{}/{}", model.provider, model.model_id));
    let item = |row: &Rc<ModelRow>| model_item(run, row, current.as_deref(), &scoped);
    let text_list = |pool: &[Rc<ModelRow>], header: &str| {
        let lines = pool.iter().map(|row| {
            let name = if row.name != row.model_id { format!(" — {}", row.name) } else { String::new() };
            let in_scope = if scoped.contains(&row.id) { (t.mark)(t.scope_in_scope) } else { String::new() };
            let is_current = if Some(&row.reference) == current.as_ref() { (t.mark)(t.current) } else { String::new() };
            format!("- {}{name}{in_scope}{is_current}", row.reference)
        });
        Reply::new([header, &listing(run, lines), t.model_list_hint].join("\n"))
    };

    let mut pool = rows.clone();
    let mut message = t.model_message.to_owned();
    if !args.is_empty() {
        let matches = resolve_model(&rows, args);
        match &matches[..] {
            [] => return Ok(Reply::new((t.model_no_match)(args))),
            [only] => return apply_model(run, only, &before).await,
            _ => {}
        }
        pool = matches;
        message = (t.model_candidates)(args);
        if run.context.ask.is_none() {
            return Ok(text_list(&pool, &message));
        }
    } else if run.context.ask.is_none() {
        return Ok(text_list(&rows, &(t.model_list_header)(rows.len() as f64)));
    } else {
        if !scoped.is_empty() && scoped.len() < PI_COMMAND_CARD_LIMIT {
            // The scope and a way out to everything, like the terminal selector's scoped and all views.
            let mut items: Vec<ListItem<Option<Rc<ModelRow>>>> = rows[..scoped.len()]
                .iter()
                .map(|row| {
                    let ListItem { choice, search, item } = item(row);
                    ListItem { choice, search, item: Some(item) }
                })
                .collect();
            items.push(ListItem { choice: PiCommandChoice::new(t.model_all, ALL_MODELS), search: String::new(), item: None });
            let picked = pick(run, PickInput { title: t.model_title, message: t.model_scope_message, placeholder: t.model_placeholder, items }).await?;
            match chosen(run, picked) {
                Ok(Some(row)) => return apply_model(run, &row, &before).await,
                Ok(None) => {}
                Err(reply) => return Ok(reply),
            }
        }
        let providers = distinct_providers(&rows);
        if providers.len() > 1 {
            let running = before.model.as_ref().map(|model| model.provider.as_str());
            let items = providers
                .into_iter()
                .map(|provider| {
                    let is_current = if running == Some(&provider) { t.current } else { "" };
                    let description = join_present(&[(t.model_provider_count)(count_of(&rows, &provider)), is_current.to_owned()], " · ");
                    ListItem {
                        choice: PiCommandChoice::new(&provider, &provider).described(Some(description)),
                        search: provider.to_lowercase(),
                        item: provider,
                    }
                })
                .collect();
            let picked =
                pick(run, PickInput { title: t.model_provider_title, message: t.model_provider_message, placeholder: t.model_placeholder, items }).await?;
            match chosen(run, picked) {
                Ok(provider) => pool = rows.iter().filter(|row| row.provider == provider).cloned().collect(),
                Err(reply) => return Ok(reply),
            }
        }
    }
    let items = pool.iter().map(item).collect();
    let picked = pick(run, PickInput { title: t.model_title, message: &message, placeholder: t.model_placeholder, items }).await?;
    match chosen(run, picked) {
        Ok(row) => apply_model(run, &row, &before).await,
        Err(reply) => Ok(reply),
    }
}

fn scope_summary(run: &Run, scope: &PiNativeModelScope) -> [String; 3] {
    let t = run.t;
    let own: Vec<String> = scope.scope.iter().map(ref_text).collect();
    let native: Vec<String> = scope.native_patterns.iter().map(|pattern| one_line(pattern, 60)).collect();
    [
        if own.is_empty() { t.scope_none.to_owned() } else { (t.scope_current)(&(t.list)(&own)) },
        if native.is_empty() { t.scope_native_none.to_owned() } else { (t.scope_native)(&(t.list)(&native)) },
        t.scope_effect.to_owned(),
    ]
}

async fn apply_scope(run: &Run, rows: &[Rc<ModelRow>]) -> Res<Reply> {
    let mut refs: Vec<PiModelRef> = Vec::with_capacity(rows.len());
    for row in rows {
        let model = PiModelRef::new(&row.provider, &row.model_id);
        if !refs.contains(&model) {
            refs.push(model);
        }
    }
    let next = run.call(run.controls().set_model_scope(run.session_id(), refs.clone())).await?;
    let now = if next.scope.is_empty() { &refs } else { &next.scope };
    let list = (run.t.list)(&now.iter().map(ref_text).collect::<Vec<_>>());
    Ok(Reply::new(run.sentences(&[&(run.t.scope_set)(&list), run.t.scope_effect])))
}

/// The terminal edits the list in a selector and can save it to the owner's
/// global `enabledModels` (interactive-mode.ts:5570-5690). Here the command
/// manages this Bot's own scope, which reaches Pi as `--models`
/// (main.ts:872-876). The global list is shown, never written.
pub(super) async fn scoped_models_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let current = run.call(run.controls().get_model_scope(run.session_id())).await?;
    if args.to_lowercase() == "clear" {
        if current.scope.is_empty() {
            return Ok(Reply::new(t.scope_already_clear));
        }
        let next = run.call(run.controls().set_model_scope(run.session_id(), Vec::new())).await?;
        return Ok(Reply::new((t.scope_cleared)(!next.native_patterns.is_empty())));
    }
    let rows = model_rows(&run.call(run.controls().list_models(run.session_id())).await?);

    if !args.is_empty() {
        // Each comma-separated reference resolves exactly as `/model` does; one that does not voids the whole change.
        let (mut resolved, mut unknown, mut ambiguous) = (Vec::new(), Vec::new(), Vec::new());
        for reference in args.split(',').map(trim).filter(|part| !part.is_empty()) {
            let mut matches = resolve_model(&rows, reference);
            if matches.len() == 1 {
                resolved.push(matches.remove(0));
            } else {
                let list = if matches.is_empty() { &mut unknown } else { &mut ambiguous };
                list.push((t.quote)(&one_line(reference, 60)));
            }
        }
        if !unknown.is_empty() || !ambiguous.is_empty() || resolved.is_empty() {
            let unknown = if unknown.is_empty() { String::new() } else { (t.scope_unknown)(&(t.list)(&unknown)) };
            let ambiguous = if ambiguous.is_empty() { String::new() } else { (t.scope_ambiguous)(&(t.list)(&ambiguous)) };
            return Ok(Reply::new(run.sentences(&[&unknown, &ambiguous, t.unchanged])));
        }
        return apply_scope(run, &resolved).await;
    }

    let summary = scope_summary(run, &current);
    if rows.is_empty() {
        return Ok(Reply::new([&summary.join("\n"), t.no_models].join("\n")));
    }
    if run.context.ask.is_none() {
        return Ok(Reply::new([&summary.join("\n"), t.scope_hint].join("\n")));
    }

    let (_, in_scope) = scoped_first(&rows, &current.scope);
    let item = |row: &Rc<ModelRow>| model_item(run, row, None, &in_scope);
    let message = run.sentences(&[&summary[0], &summary[1], &summary[2], t.scope_card_message]);
    if rows.len() <= PI_COMMAND_CARD_LIMIT {
        let items = rows.iter().map(item).collect();
        let picked = choose(run, PickInput { title: t.scope_title, message: &message, placeholder: t.model_placeholder, items }, true).await?;
        return match chosen(run, picked) {
            Ok(rows) if rows.is_empty() => Ok(Reply::new(t.scope_nothing)),
            Ok(rows) => apply_scope(run, &rows).await,
            Err(reply) => Ok(reply),
        };
    }

    // Too many for one card: provider by provider, as `/model` pages, until the owner saves.
    let providers = distinct_providers(&rows);
    let mut selected: Vec<Rc<ModelRow>> = Vec::new();
    for round in 0..NARROW_ROUNDS * 2 {
        let mut items = Vec::with_capacity(providers.len() + 1);
        if !selected.is_empty() {
            items.push(ListItem { choice: PiCommandChoice::new((t.scope_save)(selected.len() as f64), SAVE_SCOPE), search: String::new(), item: None });
        }
        items.extend(providers.iter().map(|provider| {
            let description = (t.scope_provider_count)(count_of(&rows, provider), count_of(&selected, provider));
            ListItem {
                choice: PiCommandChoice::new(provider, format!("{PROVIDER_VALUE}{provider}")).described(Some(description)),
                search: provider.to_lowercase(),
                item: Some(provider.clone()),
            }
        }));
        let message = if round == 0 { run.sentences(&[&message, t.scope_provider_message]) } else { t.scope_provider_message.to_owned() };
        let step = pick(run, PickInput { title: t.scope_title, message: &message, placeholder: t.model_placeholder, items }).await?;
        let provider = match chosen(run, step) {
            Ok(Some(provider)) => provider,
            Ok(None) => return apply_scope(run, &selected).await,
            Err(reply) => return Ok(reply),
        };
        let items = rows.iter().filter(|row| row.provider == provider).map(item).collect();
        let picked = choose(run, PickInput { title: &provider, message: t.scope_models_message, placeholder: t.model_placeholder, items }, true).await?;
        match chosen(run, picked) {
            Ok(rows) => {
                for row in rows {
                    if !selected.iter().any(|known| Rc::ptr_eq(known, &row)) {
                        selected.push(row);
                    }
                }
            }
            Err(reply) => return Ok(reply),
        }
    }
    // The rounds ran out without Save. A selection the owner never confirmed is not a change.
    Ok(Reply::new(if selected.is_empty() { t.too_many_rounds } else { t.scope_not_saved }))
}

//! Cards that an engine asks for: `send.card` and `send.choice`.
use tb_cards::command_cards::option_marker;
use tb_engine_api::Locale;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::trim;
use tb_js::{Map, Res, Value, bail, obj};
use tb_locale::host_t;

/// What every choice button of the delivering conversation carries.
pub(super) struct ChoiceBinding<'a> {
    pub conversation_key: Option<&'a str>,
    pub chat_type: Option<&'static str>,
    pub reply_in_thread: bool,
}

impl ChoiceBinding<'_> {
    fn choice(&self, label: &str, value: Option<&Value>) -> Value {
        obj! {
            "cctb_lark": "choice",
            "conversationKey" ?: self.conversation_key,
            "bridgeChatType" ?: self.chat_type,
            "replyInThread" ?: self.reply_in_thread.then_some(true),
            "label": label,
            "value": value.filter(|value| !value.is_null()).cloned().unwrap_or_else(|| label.into()),
        }
    }

    /// Rebuilds an engine-authored cctb_lark button callback as a plain "choice"
    /// callback bound to the delivering conversation. Only label/value survive;
    /// privileged fields (action, command, decision, requestId, …) and any
    /// engine-chosen conversationKey are dropped.
    fn sanitized(&self, raw: &Value, button: &Value) -> Value {
        let label = text(raw, "label").unwrap_or_else(|| button_label(button));
        self.choice(label, raw.prop("value"))
    }
}

fn callback(value: Value) -> Value {
    obj! { "type": "callback", "value": value }
}

/// `stringValue(value.key)`
fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.str_prop(key).map(trim).filter(|text| !text.is_empty())
}

fn first_text<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| text(value, key))
}

fn button_label(button: &Value) -> &str {
    button.prop("text").and_then(|label| text(label, "content")).unwrap_or("choice")
}

fn default_title(locale: Locale) -> String {
    host_t!(locale, "请选择")
}

fn default_action_label(locale: Locale) -> String {
    host_t!(locale, "选择")
}

fn actions(payload: &Value) -> impl Iterator<Item = &Value> {
    payload.arr_prop("actions").into_iter().flatten().filter(|action| action.is_object())
}

pub(super) fn build_core_tool_card(payload: Option<&Value>, binding: &ChoiceBinding, locale: Locale) -> Res<Value> {
    let Some(payload) = payload else { bail!("send.card requires an object payload") };
    if let Some(card) = payload.prop("card").filter(|card| card.is_object()) {
        return Ok(decorate_raw_core_card(card.clone(), binding));
    }
    let title = payload.str_prop("title").map_or_else(|| default_title(locale), str::to_owned);
    let body = payload.str_prop("body").filter(|body| !body.is_empty()).unwrap_or(&title);
    let mut elements = vec![obj! { "tag": "markdown", "content": body }];
    for (index, action) in actions(payload).enumerate() {
        if index > 0 {
            elements.push(obj! { "tag": "hr" });
        }
        elements.push(option_section(action, index, binding, locale));
    }
    Ok(obj! {
        "schema": "2.0",
        "config": obj! { "update_multi": true, "summary": obj! { "content": title.as_str() } },
        "header": obj! { "title": obj! { "tag": "plain_text", "content": title.as_str() } },
        "body": obj! { "direction": "vertical", "elements": elements },
    })
}

pub(super) fn render_core_tool_card_fallback(payload: Option<&Value>, locale: Locale) -> String {
    let Some(payload) = payload else { return host_t!(locale, "交互卡片无法显示。") };
    let title = text(payload, "title").map_or_else(|| default_title(locale), str::to_owned);
    let mut lines = vec![format!("**{title}**")];
    lines.extend(text(payload, "body").map(str::to_owned));
    for (index, action) in actions(payload).enumerate() {
        let label = first_text(action, &["label", "title"]).map_or_else(|| default_action_label(locale), str::to_owned);
        let description = first_text(action, &["description", "text"]).filter(|description| *description != label);
        let description = description.map(|description| format!(" — {description}")).unwrap_or_default();
        lines.push(format!("{}. {label}{description}", option_marker(index)));
    }
    lines.join("\n")
}

fn option_section(action: &Value, index: usize, binding: &ChoiceBinding, locale: Locale) -> Value {
    let select = default_action_label(locale);
    let label = text(action, "label").unwrap_or(&select);
    let title = text(action, "title").unwrap_or(label);
    let description = first_text(action, &["description", "body", "detail", "text"]).filter(|description| *description != title);
    let button_label = first_text(action, &["buttonLabel", "cta"]).unwrap_or(&select);
    let kind = action.str_prop("type").filter(|kind| matches!(*kind, "danger" | "primary" | "default")).unwrap_or("primary");
    let content = description.map_or_else(|| host_t!(locale, "_点击下方按钮选择此项。_"), str::to_owned);
    obj! {
        "tag": "collapsible_panel",
        "expanded": index == 0,
        "header": obj! {
            "title": obj! { "tag": "markdown", "content": format!("**{}. {title}**", option_marker(index)) },
            "vertical_align": "center",
            "icon": obj! { "tag": "standard_icon", "token": "down-small-ccm_outlined", "size": "16px 16px" },
            "icon_position": "follow_text",
            "icon_expanded_angle": -180,
        },
        "border": obj! { "color": if index == 0 { "blue" } else { "grey" }, "corner_radius": "5px" },
        "vertical_spacing": "8px",
        "padding": "8px 8px 8px 8px",
        "elements": vec![
            obj! { "tag": "markdown", "content": content, "text_size": "notation" },
            obj! {
                "tag": "button",
                "text": obj! { "tag": "plain_text", "content": button_label },
                "width": "fill",
                "type": kind,
                "behaviors": vec![callback(binding.choice(label, action.prop("value")))],
            },
        ],
    }
}

/// `{ title, body, actions }` of a choice, whatever names the engine used.
pub(super) fn normalize_core_choice_payload(payload: Option<&Value>, locale: Locale) -> Res<Value> {
    let Some(payload) = payload else { bail!("send.choice requires an object payload") };
    let options = payload.arr_prop("options").or_else(|| payload.arr_prop("actions"));
    let actions: Vec<Value> = options
        .into_iter()
        .flatten()
        .filter_map(|option| match option {
            Value::String(option) => Some(obj! { "label": option.as_str(), "value": option.as_str() }),
            Value::Object(entry) => {
                let label = first_text(option, &["label", "text", "value"]).map_or_else(|| default_action_label(locale), str::to_owned);
                let mut entry = entry.clone();
                if entry.get("value").is_none_or(Value::is_null) {
                    entry.insert("value".to_owned(), label.as_str().into());
                }
                entry.insert("label".to_owned(), label.into());
                Some(Value::Object(entry))
            }
            _ => None,
        })
        .collect();
    Ok(obj! {
        "title": text(payload, "title").map_or_else(|| default_title(locale), str::to_owned),
        "body": first_text(payload, &["prompt", "body", "question"]).unwrap_or(""),
        "actions": actions,
    })
}

/// Runs even without a conversation key: the decoration also SANITIZES
/// engine-authored cctb_lark callbacks, and skipping it would ship them
/// verbatim.
///
/// SECURITY (confused deputy, part 2): `decorate_node` only sanitizes
/// `tag: "button"` nodes, but a callback payload can ride on ANY interactive
/// element — select_static / multi_select_static / checker /
/// interactive_container / img `behaviors[].value`, action-module overflow and
/// select_static `options[].value`, and arbitrarily nested containers. So one
/// operator tap on an engine-authored "interactive_container" could run a
/// privileged bridge action (config / board / resume …) against any
/// conversation. Walk the WHOLE decorated tree and rewrite every object carrying
/// a cctb_lark key, wherever it sits. Idempotent over the button path above.
/// Only engine-supplied raw cards reach here; bridge-authored cards are built by
/// our own renderers and keep their privileged callbacks untouched.
pub(super) fn decorate_raw_core_card(card: Value, binding: &ChoiceBinding) -> Value {
    sanitize_node(&decorate_node(card, binding), None, binding, false)
}

/// Assigning `__proto__` sets the prototype of a JavaScript object and leaves no
/// field of that name.
fn is_field(key: &str) -> bool {
    key != "__proto__"
}

/// Recursively rewrites every object that carries a `cctb_lark` key. `owner` is
/// the nearest labelled ancestor, used only to recover a human label (a
/// button/option's `text.content`) when the engine's payload has none.
fn sanitize_node(value: &Value, owner: Option<&Value>, binding: &ChoiceBinding, in_callback_value: bool) -> Value {
    match value {
        Value::Array(items) => items.iter().map(|item| sanitize_node(item, owner, binding, in_callback_value)).collect(),
        // Only a string sitting in a CALLBACK-VALUE position is re-parsed. The click
        // handler parses such a string into the callback object, so passing it
        // through verbatim was a complete bypass of the object-only sanitizer.
        // Restricting it to that position keeps ordinary prose/markdown/code
        // containing JSON (or the literal `cctb_lark`) untouched.
        //
        // NOTE: no plaintext `cctb_lark` precheck. JSON escapes mean the raw text
        // need not contain the literal key — `{"cctb\u005flark":"stop"}` parses to
        // exactly that key. The only sound test is on the PARSED object, which is
        // what the click handler sees.
        Value::String(text) if in_callback_value && trim(text).starts_with('{') => match parse(trim(text)) {
            Ok(parsed) if parsed.is_object() => stringify(&sanitize_node(&parsed, owner, binding, false)).into(),
            _ => value.clone(),
        },
        Value::Object(node) if node.contains_key("cctb_lark") => binding.sanitized(value, owner.unwrap_or(value)),
        Value::Object(node) => {
            // Carry the nearest LABELLED ancestor down (a button/option carries `text`,
            // the `behaviors[]` wrapper in between does not), so the recovered label is
            // the one the operator actually sees on the control.
            let owner = if node.contains_key("text") { Some(value) } else { owner };
            let fields = node.iter().filter(|(key, _)| is_field(key)).map(|(key, item)| {
                // `value` (button/option) and `behaviors[].value` are the only places a
                // callback payload can sit; a string anywhere else is display content.
                let callback_value = key == "value" || key == "behaviors" || in_callback_value && item.is_array();
                (key.clone(), sanitize_node(item, owner, binding, callback_value))
            });
            Value::Object(fields.collect())
        }
        value => value.clone(),
    }
}

fn is_bound(value: Option<&Value>) -> bool {
    value.and_then(|value| value.prop("cctb_lark")).is_some_and(ValueExt::truthy)
}

fn callback_object(behavior: &Value) -> Option<&Value> {
    behavior.prop("value").filter(|value| value.is_object())
}

fn is_callback(behavior: &Value) -> bool {
    behavior.is_object() && behavior.str_prop("type") == Some("callback")
}

fn decorate_node(value: Value, binding: &ChoiceBinding) -> Value {
    let node = match value {
        Value::Array(items) => return items.into_iter().map(|item| decorate_node(item, binding)).collect(),
        Value::Object(node) => node,
        value => return value,
    };
    let node: Map<String, Value> = node.into_iter().filter(|(key, _)| is_field(key)).map(|(key, item)| (key, decorate_node(item, binding))).collect();
    let mut button = Value::Object(node);
    if button.str_prop("tag") != Some("button") {
        return button;
    }
    let current = button.prop("value").filter(|value| value.is_object()).cloned();
    let behaviors = button.arr_prop("behaviors").cloned().unwrap_or_default();
    let existing_bound = is_bound(behaviors.iter().find(|behavior| is_callback(behavior)).and_then(callback_object));
    let current_bound = is_bound(current.as_ref());
    let (behaviors, drop_value) = if !current_bound && !existing_bound {
        if !behaviors.is_empty() {
            return button;
        }
        (vec![callback(binding.choice(button_label(&button), current.as_ref()))], true)
    } else {
        // SECURITY (confused deputy): this card came from ENGINE output, so any
        // cctb_lark callback in it is engine-authored. Honoring it verbatim would
        // let a prompt-injected engine ship an innocuous-looking button that runs
        // a privileged bridge action (config / board / resume / …) — or targets
        // another conversation — on one operator tap. Rewrite EVERY cctb_lark
        // callback to the harmless "choice" shape and pin conversationKey to the
        // delivering conversation.
        let rewrite = |mut behavior: Value| {
            if is_callback(&behavior) && is_bound(callback_object(&behavior)) {
                behavior["value"] = binding.sanitized(&behavior["value"], &button);
            }
            behavior
        };
        let mut rewritten: Vec<Value> = behaviors.into_iter().map(rewrite).collect();
        if let Some(current) = current.as_ref().filter(|_| current_bound && !existing_bound) {
            rewritten.push(callback(binding.sanitized(current, &button)));
        }
        (rewritten, current_bound)
    };
    if let Value::Object(node) = &mut button {
        node.insert("behaviors".to_owned(), Value::Array(behaviors));
        if drop_value {
            node.shift_remove("value");
        }
    }
    button
}

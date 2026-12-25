//! What the ACP client library makes of the parameters the agent sends:
//! checked, and cut down to the fields the protocol knows. From
//! `@agentclientprotocol/sdk`, `v1/unstable/schema/zod.gen.js`.
use tb_js::json::Map;
use tb_js::z::{self, Issue, Key, Schema};
use tb_js::{Value, json, schema};

use tb_js::object_order::entries;

/// What a request of the agent is checked against. The parameters of a method
/// the protocol does not know are passed on as they came.
pub fn client_request(method: &str) -> Schema {
    match method {
        "session/request_permission" => request_permission_request(),
        "elicitation/create" => create_elicitation_request(),
        "terminal/create" => create_terminal_request(),
        "terminal/output" | "terminal/wait_for_exit" | "terminal/kill" | "terminal/release" => terminal_request(),
        _ => z::unknown(),
    }
}

/// `defaultOnError(schema.nullish(), () => undefined)`
fn lenient(schema: Schema) -> Schema {
    schema.nullish().catch_undefined()
}

/// `defaultOnError(schema.optional(), () => undefined)`
fn lenient_optional(schema: Schema) -> Schema {
    schema.optional().catch_undefined()
}

/// `vecSkipError(item)`
fn vec_skip_error(item: Schema) -> Schema {
    z::array(z::unknown()).transform(move |items| match items {
        Value::Array(items) => items.iter().filter_map(|value| item.ok(value)).collect(),
        other => other,
    })
}

/// `requiredDefaultOnError(vecSkipError(item), () => [])`
fn required_list(item: Schema) -> Schema {
    let list = vec_skip_error(item);
    z::json().transform(move |value| list.ok(&value).unwrap_or_else(|| json!([])))
}

/// `defaultOnError(vecSkipError(item).optional(), () => [])`
fn default_list(item: Schema) -> Schema {
    vec_skip_error(item).optional().catch(json!([]))
}

/// `wideInt()`: no safe-integer bound.
fn wide_int() -> Schema {
    z::number().refine_with(&[], "Invalid input: expected int, received number", |value| value.as_f64().is_some_and(|number| number.fract() == 0.0))
}

fn uint32() -> Schema {
    z::number().int().min(0).max(4_294_967_295_u32)
}

fn one_of(values: &[&str]) -> Schema {
    z::union(values.iter().map(|value| z::literal(*value)))
}

fn text() -> Schema {
    z::string()
}

fn lenient_text() -> Schema {
    lenient(text())
}

fn meta() -> Schema {
    lenient(z::record(text(), z::unknown()))
}

fn literal_tag(key: &str, tag: &str, shape: Schema) -> Schema {
    shape.extend([(key, z::literal(tag))])
}

/// The catch-all of an extensible union: any other tag, with its payload as it came.
fn custom_variant(key: &'static str, known: &'static [&'static str]) -> Schema {
    let shape = z::object([(key, text())]).passthrough();
    shape.super_refine(move |value, context| {
        if let Some(tag) = value.get(key).and_then(Value::as_str).filter(|tag| known.contains(tag)) {
            let message = format!(
                "{key} {} is reserved by a known variant, but the value does not match that variant's schema",
                tb_js::json::stringify(&Value::from(tag))
            );
            context.add(&[Key::Name(key.to_owned())], message);
        }
    })
}

fn annotations() -> Schema {
    lenient(z::object([
        ("audience", lenient(vec_skip_error(one_of(&["assistant", "user"])))),
        ("lastModified", lenient_text()),
        ("priority", lenient(z::number())),
        ("_meta", meta()),
    ]))
}

schema! {
    fn content_block() = z::tagged("type", [
        literal_tag("type", "text", z::object([("annotations", annotations()), ("text", text()), ("_meta", meta())])),
        literal_tag("type", "image", z::object([
            ("annotations", annotations()), ("data", text()), ("mimeType", text()), ("uri", lenient_text()), ("_meta", meta()),
        ])),
        literal_tag("type", "audio", z::object([("annotations", annotations()), ("data", text()), ("mimeType", text()), ("_meta", meta())])),
        literal_tag("type", "resource_link", z::object([
            ("annotations", annotations()), ("description", lenient_text()), ("mimeType", lenient_text()), ("name", text()),
            ("size", lenient(wide_int())), ("title", lenient_text()), ("uri", text()), ("_meta", meta()),
        ])),
        literal_tag("type", "resource", z::object([
            ("annotations", annotations()),
            ("resource", z::union([
                z::object([("mimeType", lenient_text()), ("text", text()), ("uri", text()), ("_meta", meta())]),
                z::object([("blob", text()), ("mimeType", lenient_text()), ("uri", text()), ("_meta", meta())]),
            ])),
            ("_meta", meta()),
        ])),
    ]);

    fn tool_call_content() = z::tagged("type", [
        literal_tag("type", "content", z::object([("content", content_block()), ("_meta", meta())])),
        literal_tag("type", "diff", z::object([("path", text()), ("oldText", lenient_text()), ("newText", text()), ("_meta", meta())])),
        literal_tag("type", "terminal", z::object([("terminalId", text()), ("_meta", meta())])),
        literal_tag("type", "session", z::object([("sessionId", text()), ("_meta", meta())])),
    ]);

    fn tool_call_location() = z::object([("path", text()), ("line", lenient(uint32())), ("_meta", meta())]);

    fn tool_kind() = one_of(&["read", "edit", "delete", "move", "search", "execute", "think", "fetch", "switch_mode", "other"]);
    fn tool_status() = one_of(&["pending", "in_progress", "completed", "failed"]);

    fn tool_call() = z::object([
        ("toolCallId", text()),
        ("title", text()),
        ("name", lenient_text()),
        ("kind", lenient_optional(tool_kind())),
        ("status", lenient_optional(tool_status())),
        ("content", default_list(tool_call_content())),
        ("locations", default_list(tool_call_location())),
        ("rawInput", lenient_optional(z::unknown())),
        ("rawOutput", lenient_optional(z::unknown())),
        ("_meta", meta()),
    ]);

    fn tool_call_update() = z::object([
        ("toolCallId", text()),
        ("kind", lenient(tool_kind())),
        ("status", lenient(tool_status())),
        ("title", lenient_text()),
        ("name", lenient_text()),
        ("content", lenient(vec_skip_error(tool_call_content()))),
        ("locations", lenient(vec_skip_error(tool_call_location()))),
        ("rawInput", lenient_optional(z::unknown())),
        ("rawOutput", lenient_optional(z::unknown())),
        ("_meta", meta()),
    ]);

    fn plan_entry() = z::object([
        ("content", text()),
        ("priority", one_of(&["high", "medium", "low"])),
        ("status", one_of(&["pending", "in_progress", "completed"])),
        ("_meta", meta()),
    ]);

    fn plan_update_content() = z::tagged("type", [
        literal_tag("type", "items", z::object([("planId", text()), ("entries", required_list(plan_entry())), ("_meta", meta())])),
        literal_tag("type", "file", z::object([("planId", text()), ("uri", text()), ("_meta", meta())])),
        literal_tag("type", "markdown", z::object([("planId", text()), ("content", text()), ("_meta", meta())])),
    ]);

    fn available_command() = z::object([
        ("name", text()),
        ("description", text()),
        ("input", lenient(z::object([("hint", text()), ("_meta", meta())]))),
        ("_meta", meta()),
    ]);

    fn config_option() = {
        let select_option = z::object([("value", text()), ("name", text()), ("description", lenient_text()), ("_meta", meta())]);
        let select_group =
            z::object([("group", text()), ("name", text()), ("options", required_list(select_option.clone())), ("_meta", meta())]);
        let common = |shape: Schema| shape.extend([
            ("id", text()), ("name", text()), ("description", lenient_text()), ("category", lenient_text()), ("_meta", meta()),
        ]);
        z::tagged("type", [
            common(literal_tag("type", "select", z::object([
                ("currentValue", text()), ("options", z::union([z::array(select_option), z::array(select_group)])),
            ]))),
            common(literal_tag("type", "boolean", z::object([("currentValue", z::boolean())]))),
        ])
    };

    fn usage() = z::object([
        ("totalTokens", wide_int().min(0)),
        ("inputTokens", wide_int().min(0)),
        ("outputTokens", wide_int().min(0)),
        ("thoughtTokens", lenient(wide_int().min(0))),
        ("cachedReadTokens", lenient(wide_int().min(0))),
        ("cachedWriteTokens", lenient(wide_int().min(0))),
        ("_meta", meta()),
    ]);

    fn session_update() = {
        let chunk = |kind| literal_tag("sessionUpdate", kind, z::object([
            ("content", content_block()), ("messageId", lenient_text()), ("_meta", meta()),
        ]));
        let update = |kind, shape| literal_tag("sessionUpdate", kind, shape);
        z::tagged("sessionUpdate", [
            chunk("agent_message_chunk"),
            chunk("agent_thought_chunk"),
            chunk("user_message_chunk"),
            update("tool_call_update", tool_call_update()),
            update("tool_call", tool_call()),
            update("plan", z::object([("entries", required_list(plan_entry())), ("_meta", meta())])),
            update("plan_update", z::object([("plan", plan_update_content()), ("_meta", meta())])),
            update("plan_removed", z::object([("planId", text()), ("_meta", meta())])),
            update("available_commands_update", z::object([("availableCommands", required_list(available_command())), ("_meta", meta())])),
            update("current_mode_update", z::object([("currentModeId", text()), ("_meta", meta())])),
            update("config_option_update", z::object([("configOptions", required_list(config_option())), ("_meta", meta())])),
            update("session_info_update", z::object([("title", lenient_text()), ("updatedAt", lenient_text()), ("_meta", meta())])),
            update("usage_update", z::object([
                ("used", wide_int().min(0)),
                ("size", wide_int().min(0)),
                ("cost", lenient(z::object([("amount", z::number()), ("currency", text()), ("_meta", meta())]))),
                ("_meta", meta()),
            ])),
            update("notice", z::object([("severity", text()), ("title", text().min(1)), ("description", lenient_text()), ("_meta", meta())])),
            update("compaction_update", z::object([
                ("compactionId", text()), ("status", text()), ("summary", lenient(vec_skip_error(content_block()))), ("error", lenient_text()),
                ("_meta", meta()),
            ])),
            update("compaction_summary_chunk", z::object([("compactionId", text()), ("content", content_block()), ("_meta", meta())])),
            update("subagent_update", z::object([
                ("sessionId", text()),
                ("title", lenient_text()),
                ("description", lenient_text()),
                ("capabilities", lenient(z::object([("cancel", lenient(z::object([("_meta", meta())]))), ("_meta", meta())]))),
                ("state", lenient(state_update())),
                ("cwd", text().nullish()),
                ("additionalDirectories", z::array(text()).nullish()),
                ("_meta", meta()),
            ])),
            update("session_message", z::object([
                ("messageId", text()),
                ("senderSessionId", lenient_text()),
                ("recipientSessionId", lenient_text()),
                ("senderMessageId", lenient_text()),
                ("recipientMessageId", lenient_text()),
                ("content", lenient(vec_skip_error(content_block()))),
                ("_meta", meta()),
            ])),
            update("session_message_chunk", z::object([("messageId", text()), ("content", content_block()), ("_meta", meta())])),
        ])
    };

    fn state_update() = {
        let state = |kind, shape| literal_tag("state", kind, shape);
        let error = lenient(z::object([("code", z::number().int().min(-2_147_483_648.0).max(2_147_483_647.0)), ("message", text()), ("data", lenient_optional(z::unknown()))]));
        let known_reason = one_of(&["end_turn", "max_tokens", "max_turn_requests", "refusal", "cancelled"]);
        let shared = [("usage", lenient(usage())), ("_meta", meta())];
        let failed = state("idle", z::object([("error", error), ("stopReason", z::literal("error"))]).extend(shared.clone()));
        let known = state("idle", z::object([("stopReason", known_reason)]).extend(shared.clone()));
        let none = state("idle", z::object([("stopReason", z::null().optional())]).extend(shared.clone()));
        let reasons = &["cancelled", "end_turn", "error", "max_tokens", "max_turn_requests", "refusal"];
        let other = state("idle", custom_variant("stopReason", reasons).extend(shared));
        let idle = z::preprocess(|value| {
            // A malformed tag is left out before a branch is chosen.
            let mut value = value?.clone();
            if let Value::Object(fields) = &mut value
                && fields.get("stopReason").is_some_and(|tag| !tag.is_null() && !tag.is_string())
            {
                fields.shift_remove("stopReason");
            }
            Some(value)
        }, z::union([known, failed, other, none]));
        z::union([
            state("running", z::object([("_meta", meta())])),
            idle,
            state("requires_action", z::object([("_meta", meta())])),
            state("unknown", z::object([("_meta", meta())])),
            custom_variant("state", &["idle", "requires_action", "running", "unknown"]),
        ])
    };

    /// `zSessionNotification`
    pub fn session_notification() = z::object([("sessionId", text()), ("update", session_update()), ("_meta", meta())]);

    /// `zRequestPermissionRequest`
    pub fn request_permission_request() = z::object([
        ("sessionId", text()),
        ("toolCall", tool_call_update()),
        ("options", z::array(z::object([
            ("optionId", text()),
            ("name", text()),
            ("kind", one_of(&["allow_once", "allow_always", "reject_once", "reject_always"])),
            ("_meta", meta()),
        ]))),
        ("_meta", meta()),
    ]);

    /// `zCreateTerminalRequest`
    pub fn create_terminal_request() = z::object([
        ("sessionId", text()),
        ("command", text()),
        ("args", default_on_null(z::array(text())).optional()),
        ("env", default_on_null(z::array(z::object([("name", text()), ("value", text()), ("_meta", meta())]))).optional()),
        ("cwd", text().nullish()),
        ("outputByteLimit", wide_int().min(0).nullish()),
        ("_meta", meta()),
    ]);

    /// `zTerminalOutputRequest` and the other requests about one terminal.
    pub fn terminal_request() = z::object([("sessionId", text()), ("terminalId", text()), ("_meta", meta())]);

    fn enum_option() = z::object([("const", text()), ("title", text()), ("description", lenient_text()), ("_meta", meta())]);

    fn elicitation_property() = {
        let kind = |kind, shape| literal_tag("type", kind, shape);
        let common = || [("title", lenient_text()), ("description", lenient_text())];
        let items = z::union([
            kind("string", z::object([("enum", z::array(text())), ("_meta", meta())])),
            custom_variant("type", &["string"]),
            z::object([("anyOf", z::array(enum_option())), ("_meta", meta())]),
        ]);
        z::union([
            kind("string", z::object(common()).extend([
                ("minLength", uint32().nullish()),
                ("maxLength", uint32().nullish()),
                ("pattern", text().nullish()),
                ("format", one_of(&["email", "uri", "date", "date-time"]).nullish()),
                ("default", lenient_text()),
                ("enum", z::array(text()).nullish()),
                ("oneOf", z::array(enum_option()).nullish()),
                ("_meta", meta()),
            ])),
            kind("number", z::object(common()).extend([
                ("minimum", z::number().nullish()), ("maximum", z::number().nullish()), ("default", lenient(z::number())), ("_meta", meta()),
            ])),
            kind("integer", z::object(common()).extend([
                ("minimum", wide_int().nullish()), ("maximum", wide_int().nullish()), ("default", lenient(wide_int())), ("_meta", meta()),
            ])),
            kind("boolean", z::object(common()).extend([("default", lenient(z::boolean())), ("_meta", meta())])),
            kind("array", z::object(common()).extend([
                ("minItems", wide_int().min(0).nullish()),
                ("maxItems", wide_int().min(0).nullish()),
                ("items", items),
                ("default", lenient(vec_skip_error(text()))),
                ("_meta", meta()),
            ])),
            custom_variant("type", &["array", "boolean", "integer", "number", "string"]),
        ])
    };

    /// `zCreateElicitationRequest`
    pub fn create_elicitation_request() = {
        let form = z::object([
            ("type", z::literal("object").default("object").catch("object")),
            ("title", lenient_text()),
            ("properties", z::record(text(), elicitation_property()).default(json!({}))),
            ("required", z::array(text()).nullish()),
            ("description", lenient_text()),
            ("_meta", meta()),
        ]);
        let in_session = || z::object([("sessionId", text()), ("toolCallId", lenient_text())]);
        let for_request = || z::object([("requestId", z::union([wide_int(), text()]).nullable())]);
        let form_mode = |scope: Schema| scope.extend([("requestedSchema", form.clone()), ("mode", z::literal("form"))]);
        let url_mode = |scope: Schema| scope.extend([("elicitationId", text()), ("url", text().url()), ("mode", z::literal("url"))]);
        let custom_mode = |scope: Schema| {
            let mode = text().super_refine(|value, context| {
                if value.as_str().is_some_and(|mode| matches!(mode, "form" | "url")) {
                    context.add(&[], format!(
                        "mode {} is reserved by a known variant, but the value does not match that variant's schema", tb_js::json::stringify(value)
                    ));
                }
            });
            scope.extend([("mode", mode)]).passthrough()
        };
        let request = |schema: Schema| schema.extend([("message", text()), ("_meta", meta())]);
        z::union([
            form_mode(in_session()), form_mode(for_request()),
            url_mode(in_session()), url_mode(for_request()),
            custom_mode(in_session()), custom_mode(for_request()),
        ].map(request))
    };
}

/// `defaultOnNull(schema, () => [])`
fn default_on_null(schema: Schema) -> Schema {
    z::preprocess(|value| value.map(|value| if value.is_null() { json!([]) } else { value.clone() }), schema)
}

/// `error.format()`: the messages as a tree that follows the value.
pub fn format_issues(issues: &[Issue]) -> Value {
    let mut tree = json!({ "_errors": [] });
    for issue in issues {
        let mut fields = issue.detail.clone();
        let path: Vec<Value> = issue
            .path
            .iter()
            .map(|key| match key {
                Key::Name(name) => name.as_str().into(),
                Key::Index(index) => (*index).into(),
            })
            .collect();
        fields.insert("path".to_owned(), path.into());
        fields.insert("message".to_owned(), issue.message.as_str().into());
        fields.insert("code".to_owned(), issue.code.into());
        add_issue(&mut tree, &fields, &[]);
    }
    in_property_order(tree)
}

/// JavaScript puts the indices of an array before the other names.
fn in_property_order(node: Value) -> Value {
    match node {
        Value::Object(fields) => Value::Object(entries(&fields).into_iter().map(|(key, value)| (key.to_owned(), in_property_order(value.clone()))).collect()),
        other => other,
    }
}

fn add_issue(tree: &mut Value, issue: &Map<String, Value>, above: &[String]) {
    let steps = issue.get("path").and_then(Value::as_array).into_iter().flatten();
    let path: Vec<String> = above.iter().cloned().chain(steps.map(|step| step.as_str().map_or_else(|| step.to_string(), str::to_owned))).collect();
    let nested = |key: &str| issue.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    match issue.get("code").and_then(Value::as_str) {
        Some("invalid_union") if !nested("errors").is_empty() => {
            for inner in nested("errors").iter().filter_map(Value::as_array).flatten().filter_map(Value::as_object) {
                add_issue(tree, inner, &path);
            }
        }
        Some("invalid_key") => {
            for inner in nested("issues").iter().filter_map(Value::as_object) {
                add_issue(tree, inner, &path);
            }
        }
        _ => {
            let mut node = tree;
            for step in path.iter().filter(|step| *step != "_errors") {
                let Value::Object(fields) = node else { return };
                node = fields.entry(step.clone()).or_insert_with(|| json!({ "_errors": [] }));
            }
            if let Some(Value::Array(errors)) = node.get_mut("_errors") {
                errors.push(issue.get("message").cloned().unwrap_or(Value::Null));
            }
        }
    }
}

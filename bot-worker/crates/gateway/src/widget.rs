//! `src/runtime/widget.ts`: what a widget may contain, and whether its scripts
//! would compile. Nothing in a widget is ever executed here.
use oxc_allocator::Allocator;
use oxc_ast::ast::Decorator;
use oxc_ast_visit::Visit;
use oxc_parser::{ParseOptions, Parser};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use tb_js::html::{Event, parse};
use tb_js::string::{head16, trim};
use tb_js::{JsError, Res, Value, bail, re};
use tb_protocol::widget::widget_input_schema;
use tb_state::service_lifecycle_log::contain_panic;

/// Stack per byte of script. The parser goes a few calls deeper for every
/// nested bracket or operator, and one byte is enough to open a level. Only
/// touched pages take memory, and they are returned with the thread.
const STACK_PER_BYTE: usize = 8 * 1024;

struct Problem {
    message: String,
    /// Byte offset in the checked source.
    at: usize,
}

/// Decorators parse, but no browser runs them yet.
#[derive(Default)]
struct FirstDecorator(Option<usize>);

impl<'a> Visit<'a> for FirstDecorator {
    fn visit_decorator(&mut self, decorator: &Decorator<'a>) {
        self.0.get_or_insert(decorator.span.start as usize);
    }
}

/// The first early error of a classic script.
fn syntax_error(source: &str) -> Option<Problem> {
    let allocator = Allocator::default();
    let parsed =
        Parser::new(&allocator, source, SourceType::script()).with_options(ParseOptions { parse_regular_expression: true, ..ParseOptions::default() }).parse();
    let mut errors = parsed.diagnostics;
    if errors.is_empty() {
        errors = SemanticBuilder::new().with_check_syntax_error(true).build(&parsed.program).diagnostics;
    }
    let Some(first) = errors.into_iter().next() else {
        let mut decorators = FirstDecorator::default();
        decorators.visit_program(&parsed.program);
        return decorators.0.map(|at| Problem { message: "Invalid or unexpected token".into(), at });
    };
    let at = first.labels.first().map_or(source.len(), |label| label.offset() as usize);
    Some(Problem { message: first.message.to_string(), at })
}

fn check_script(source: &str, label: &str, handler: bool) -> Res<()> {
    let checked = if handler { format!("(function(event){{\n{source}\n}})") } else { source.to_string() };
    let stack = (checked.len() + 256) * STACK_PER_BYTE;
    let problem = std::thread::Builder::new()
        .name("widget-check".into())
        .stack_size(stack)
        .spawn({
            let checked = checked.clone();
            // A panic of the parser must not end the worker.
            move || contain_panic(|| syntax_error(&checked))
        })
        .map_err(|error| JsError::new(format!("Widget scripts could not be checked: {error}")))?
        .join()
        .ok()
        .flatten()
        .ok_or_else(|| JsError::new("Widget scripts could not be checked"))?;
    let Some(Problem { message, at }) = problem else { return Ok(()) };
    let breaks = re!(r"\r\n|\r|\n");
    let before = breaks.find_iter(&checked[..checked.floor_char_boundary(at)]).count() + 1;
    let line = before.saturating_sub(usize::from(handler)).max(1);
    let snippet = breaks.split(source).get(line - 1).map(|text| head16(trim(text), 160).to_string()).unwrap_or_default();
    let snippet = if snippet.is_empty() { snippet } else { format!("\n{snippet}") };
    Err(JsError::syntax(format!("{label}, line {line}: {}{snippet}", head16(&message, 300))))
}

/// Parse classic scripts without executing model code. Widgets are deliberately
/// self-contained: the renderer enforces the real resource/authority boundary.
pub fn validate_widget(raw: &Value) -> Res<Value> {
    let widget = widget_input_schema().parse(raw)?;
    let Some(html) = widget.get("html").and_then(Value::as_str) else { return Ok(widget) };
    let mut script: Option<String> = None;
    let mut number = 0;
    parse(html, &mut |event| {
        match event {
            Event::Open(name, attributes) => {
                if matches!(name, "iframe" | "frame" | "object" | "embed" | "base" | "meta" | "link") {
                    bail!("Widget does not support <{name}>; use a self-contained HTML fragment");
                }
                for (attribute, value) in attributes {
                    if re!("^on[a-z]+$", "i").test(attribute) && !trim(value).is_empty() {
                        check_script(value, &format!("<{name}> {attribute} handler"), true)?;
                    }
                }
                if name == "script" {
                    let of = |key: &str| attributes.get(key).filter(|value| !value.is_empty());
                    if of("src").is_some()
                        || of("type").is_some_and(|kind| !["text/javascript", "application/javascript"].contains(&kind.to_lowercase().as_str()))
                    {
                        bail!("Use inline classic JavaScript; external scripts and modules are unavailable");
                    }
                    script = Some(String::new());
                    number += 1;
                }
            }
            Event::Text(text) => {
                if let Some(script) = &mut script {
                    script.push_str(text);
                }
            }
            Event::Close(name) => {
                if name == "script"
                    && let Some(script) = script.take()
                {
                    check_script(&script, &format!("Widget script {number}"), false)?;
                }
            }
        }
        Ok(())
    })?;
    Ok(widget)
}

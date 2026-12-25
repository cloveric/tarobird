//! Schema validation with the semantics of Zod 4: the same values pass, the
//! parsed copy has the same keys in the same order, and errors read the same.
//!
//! `undefined` is `None`. Object output lists shape keys first, in shape
//! order, then passed-through keys in input order.
use std::fmt::Write as _;
use std::rc::Rc;

use crate::error::{JsError, Res};
use crate::json::{Map, Value, number_text, safe_integer, stringify, stringify_pretty};
use crate::number;
use crate::object_order::order_map;
use crate::regex::Regex;
use crate::string::trim;

#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Name(String),
    Index(usize),
}

#[derive(Clone, Debug)]
pub struct Issue {
    pub code: &'static str,
    pub path: Vec<Key>,
    pub message: String,
    /// Fields besides `path` and `message`, in the order Zod reports them.
    pub detail: Map<String, Value>,
    /// Later checks on the same value may still run.
    proceed: bool,
    /// Not even a size check may follow.
    last: bool,
}

impl Issue {
    fn new(code: &'static str, message: impl Into<String>, detail: Map<String, Value>) -> Self {
        Self { code, path: Vec::new(), message: message.into(), detail, proceed: false, last: false }
    }

    fn json(&self) -> Value {
        let mut out = self.detail.clone();
        if !out.contains_key("code") {
            out.insert("code".into(), self.code.into());
        }
        let path = self.path.iter().map(|key| match key {
            Key::Name(name) => Value::from(name.as_str()),
            Key::Index(index) => Value::from(*index),
        });
        out.insert("path".into(), path.collect());
        out.insert("message".into(), self.message.as_str().into());
        Value::Object(out)
    }

    /// `issue.path.join(".")`
    pub fn path_text(&self) -> String {
        let parts: Vec<String> = self
            .path
            .iter()
            .map(|key| match key {
                Key::Name(name) => name.clone(),
                Key::Index(index) => index.to_string(),
            })
            .collect();
        parts.join(".")
    }
}

/// Collects issues inside `super_refine`.
pub struct Context<'a> {
    issues: &'a mut Vec<Issue>,
}

impl Context<'_> {
    /// `ctx.addIssue({ code: "custom", path, message })`
    pub fn add(&mut self, path: &[Key], message: impl Into<String>) {
        let mut issue = Issue::new("custom", message, Map::new());
        issue.path = path.to_vec();
        issue.proceed = true;
        self.issues.push(issue);
    }
}

type Test = Rc<dyn Fn(&Value) -> bool>;
type Review = Rc<dyn Fn(&Value, &mut Context)>;
type Change = Rc<dyn Fn(Value) -> Res<Value>>;
type Prepare = Rc<dyn Fn(Option<&Value>) -> Option<Value>>;
type Format = (fn(&str) -> bool, fn() -> String);

#[derive(Clone)]
enum Check {
    Min(f64),
    Max(f64),
    Above(f64),
    Below(f64),
    Length(f64),
    Pattern(Regex, String),
    Starts(String),
    Integer,
    Trim,
    Lower,
    Url,
    Format(&'static str, &'static str, fn(&str) -> bool, Option<fn() -> String>),
    Refine(Test, Vec<Key>, String),
    Review(Review),
}

#[derive(Clone, Copy, PartialEq)]
enum Extra {
    Strip,
    Reject,
    Keep,
}

#[derive(Clone)]
enum Kind {
    String,
    Number { coerce: bool },
    Boolean,
    Null,
    Any,
    Never,
    Literal(Vec<Value>),
    Enum(Vec<String>),
    Array(Schema),
    Tuple(Vec<Schema>),
    Object(Vec<(String, Schema)>, Extra),
    Record(Schema, Schema),
    Union(Vec<Schema>),
    Tagged(String, Vec<Schema>),
    Optional(Schema),
    Nullable(Schema),
    Default(Schema, Value),
    Catch(Schema, Option<Value>),
    Map(Schema, Change),
    Pipe(Schema, Schema),
    Prepare(Prepare, Schema),
    Lazy(Rc<dyn Fn() -> Schema>),
}

struct Node {
    kind: Kind,
    checks: Vec<Check>,
}

#[derive(Clone)]
pub struct Schema(Rc<Node>);

fn make(kind: Kind) -> Schema {
    Schema(Rc::new(Node { kind, checks: Vec::new() }))
}

pub fn string() -> Schema {
    make(Kind::String)
}
pub fn number() -> Schema {
    make(Kind::Number { coerce: false })
}
/// `z.coerce.number()`
pub fn coerce_number() -> Schema {
    make(Kind::Number { coerce: true })
}
pub fn boolean() -> Schema {
    make(Kind::Boolean)
}
pub fn null() -> Schema {
    make(Kind::Null)
}
/// `z.unknown()` and `z.any()`
pub fn unknown() -> Schema {
    make(Kind::Any)
}
/// `z.json()`: every value this program can hold is JSON, but not `undefined`.
pub fn json() -> Schema {
    make(Kind::Union(vec![string(), number(), boolean(), null(), array(unknown()), record(string(), unknown())]))
}
pub fn never() -> Schema {
    make(Kind::Never)
}
pub fn literal(value: impl Into<Value>) -> Schema {
    make(Kind::Literal(vec![value.into()]))
}
/// `z.literal([a, b])`
pub fn literals(values: impl IntoIterator<Item = Value>) -> Schema {
    make(Kind::Literal(values.into_iter().collect()))
}
pub fn choice<S: Into<String>>(values: impl IntoIterator<Item = S>) -> Schema {
    make(Kind::Enum(values.into_iter().map(Into::into).collect()))
}
pub fn array(item: Schema) -> Schema {
    make(Kind::Array(item))
}
pub fn tuple(items: impl IntoIterator<Item = Schema>) -> Schema {
    make(Kind::Tuple(items.into_iter().collect()))
}
pub fn object<const N: usize>(shape: [(&str, Schema); N]) -> Schema {
    make(Kind::Object(shape.into_iter().map(|(key, schema)| (key.to_owned(), schema)).collect(), Extra::Strip))
}
/// `z.strictObject`
pub fn strict<const N: usize>(shape: [(&str, Schema); N]) -> Schema {
    object(shape).strict()
}
pub fn record(key: Schema, value: Schema) -> Schema {
    make(Kind::Record(key, value))
}
pub fn union(options: impl IntoIterator<Item = Schema>) -> Schema {
    make(Kind::Union(options.into_iter().collect()))
}
/// `z.discriminatedUnion(key, options)`
pub fn tagged(key: &str, options: impl IntoIterator<Item = Schema>) -> Schema {
    make(Kind::Tagged(key.to_owned(), options.into_iter().collect()))
}
pub fn lazy(build: impl Fn() -> Schema + 'static) -> Schema {
    make(Kind::Lazy(Rc::new(build)))
}
pub fn preprocess(change: impl Fn(Option<&Value>) -> Option<Value> + 'static, schema: Schema) -> Schema {
    make(Kind::Prepare(Rc::new(change), schema))
}
/// `z.uuid()` / `z.string().uuid()`
pub fn uuid() -> Schema {
    string().uuid()
}
/// `z.iso.datetime()`
pub fn iso_datetime() -> Schema {
    string().datetime(false)
}

/// The value received, as Zod names it in messages.
fn type_name(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn details<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

fn wrong_type(expected: &str, value: Option<&Value>) -> Issue {
    Issue::new(
        "invalid_type",
        format!("Invalid input: expected {expected}, received {}", type_name(value)),
        details([("expected", expected.into()), ("code", "invalid_type".into())]),
    )
}

fn too_small(origin: &str, unit: Option<&str>, bound: f64, inclusive: bool) -> Issue {
    size_issue("too_small", "Too small", if inclusive { ">=" } else { ">" }, "minimum", origin, unit, bound, inclusive)
}

fn too_big(origin: &str, unit: Option<&str>, bound: f64, inclusive: bool) -> Issue {
    size_issue("too_big", "Too big", if inclusive { "<=" } else { "<" }, "maximum", origin, unit, bound, inclusive)
}

#[allow(clippy::too_many_arguments, reason = "the two callers above differ in every one of them")]
fn size_issue(code: &'static str, title: &str, sign: &str, field: &str, origin: &str, unit: Option<&str>, bound: f64, inclusive: bool) -> Issue {
    let amount = number_text(bound);
    let message = match unit {
        Some(unit) => format!("{title}: expected {origin} to have {sign}{amount} {unit}"),
        None => format!("{title}: expected {origin} to be {sign}{amount}"),
    };
    let mut issue = Issue::new(
        code,
        message,
        details([("origin", origin.into()), ("code", code.into()), (field, number::to_value(bound)), ("inclusive", inclusive.into())]),
    );
    issue.proceed = true;
    issue
}

fn quoted(values: &[Value], separator: &str) -> String {
    values.iter().map(stringify).collect::<Vec<_>>().join(separator)
}

fn below(key: Key, issues: Vec<Issue>) -> impl Iterator<Item = Issue> {
    issues.into_iter().map(move |mut issue| {
        issue.path.insert(0, key.clone());
        issue
    })
}

fn is_uuid(text: &str) -> bool {
    crate::re!(UUID).test(text)
}

const UUID: &str = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$";

const DATE: &str = r"(?:(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|(?:02)-(?:0[1-9]|1\d|2[0-8])))";
const CLOCK: &str = r"(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?";

fn is_datetime(text: &str) -> bool {
    crate::re!(&utc_pattern()).test(text)
}
fn utc_pattern() -> String {
    format!("^{DATE}T(?:{CLOCK}(?:Z))$")
}
fn offset_pattern() -> String {
    format!(r"^{DATE}T(?:{CLOCK}(?:Z|([+-](?:[01]\d|2[0-3]):[0-5]\d)))$")
}
fn is_datetime_offset(text: &str) -> bool {
    crate::re!(&offset_pattern()).test(text)
}
fn is_email(text: &str) -> bool {
    crate::re!(r"^(?!\.)(?!.*\.\.)([A-Za-z0-9_'+\-\.]*)[A-Za-z0-9_+-]@([A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$").test(text)
}

impl Schema {
    fn check(&self, check: Check) -> Schema {
        // Checks sit on the innermost value they were written for: adding one
        // after `.optional()` keeps the wrapper outside, as Zod does.
        let mut checks = self.0.checks.clone();
        checks.push(check);
        Schema(Rc::new(Node { kind: self.0.kind.clone(), checks }))
    }

    pub fn min(&self, bound: impl Into<f64>) -> Schema {
        self.check(Check::Min(bound.into()))
    }
    pub fn max(&self, bound: impl Into<f64>) -> Schema {
        self.check(Check::Max(bound.into()))
    }
    pub fn length(&self, count: impl Into<f64>) -> Schema {
        self.check(Check::Length(count.into()))
    }
    pub fn positive(&self) -> Schema {
        self.check(Check::Above(0.0))
    }
    pub fn above(&self, bound: impl Into<f64>) -> Schema {
        self.check(Check::Above(bound.into()))
    }
    pub fn below(&self, bound: impl Into<f64>) -> Schema {
        self.check(Check::Below(bound.into()))
    }
    pub fn nonnegative(&self) -> Schema {
        self.min(0)
    }
    /// `.int()`; in Zod 4 `.safe()` means the same.
    pub fn int(&self) -> Schema {
        self.check(Check::Integer)
    }
    pub fn regex(&self, pattern: &str, flags: &str) -> Schema {
        self.check(Check::Pattern(Regex::new(pattern, flags), format!("/{pattern}/{flags}")))
    }
    pub fn starts_with(&self, prefix: &str) -> Schema {
        self.check(Check::Starts(prefix.to_owned()))
    }
    pub fn trim(&self) -> Schema {
        self.check(Check::Trim)
    }
    pub fn lower(&self) -> Schema {
        self.check(Check::Lower)
    }
    pub fn uuid(&self) -> Schema {
        self.check(Check::Format("uuid", "Invalid UUID", is_uuid, Some(|| UUID.to_owned())))
    }
    pub fn url(&self) -> Schema {
        self.check(Check::Url)
    }
    pub fn email(&self) -> Schema {
        self.check(Check::Format("email", "Invalid email address", is_email, None))
    }
    /// `.datetime({ offset })`
    pub fn datetime(&self, offset: bool) -> Schema {
        let (test, pattern): Format = if offset { (is_datetime_offset, offset_pattern) } else { (is_datetime, utc_pattern) };
        self.check(Check::Format("datetime", "Invalid ISO datetime", test, Some(pattern)))
    }
    pub fn refine(&self, test: impl Fn(&Value) -> bool + 'static) -> Schema {
        self.refine_with(&[], "Invalid input", test)
    }
    /// `.refine(test, { path, message })`
    pub fn refine_with(&self, path: &[&str], message: &str, test: impl Fn(&Value) -> bool + 'static) -> Schema {
        let path = path.iter().map(|name| Key::Name((*name).to_owned())).collect();
        self.check(Check::Refine(Rc::new(test), path, message.to_owned()))
    }
    pub fn super_refine(&self, review: impl Fn(&Value, &mut Context) + 'static) -> Schema {
        self.check(Check::Review(Rc::new(review)))
    }

    pub fn optional(&self) -> Schema {
        make(Kind::Optional(self.clone()))
    }
    pub fn nullable(&self) -> Schema {
        make(Kind::Nullable(self.clone()))
    }
    pub fn nullish(&self) -> Schema {
        self.nullable().optional()
    }
    pub fn default(&self, value: impl Into<Value>) -> Schema {
        make(Kind::Default(self.clone(), value.into()))
    }
    pub fn catch(&self, value: impl Into<Value>) -> Schema {
        make(Kind::Catch(self.clone(), Some(value.into())))
    }
    /// `.catch(undefined)`
    pub fn catch_undefined(&self) -> Schema {
        make(Kind::Catch(self.clone(), None))
    }
    pub fn transform(&self, change: impl Fn(Value) -> Value + 'static) -> Schema {
        make(Kind::Map(self.clone(), Rc::new(move |value| Ok(change(value)))))
    }
    pub fn pipe(&self, next: Schema) -> Schema {
        make(Kind::Pipe(self.clone(), next))
    }

    fn with_extra(&self, extra: Extra) -> Schema {
        let Kind::Object(shape, _) = &self.0.kind else { panic!("not an object schema") };
        Schema(Rc::new(Node { kind: Kind::Object(shape.clone(), extra), checks: self.0.checks.clone() }))
    }
    pub fn strict(&self) -> Schema {
        self.with_extra(Extra::Reject)
    }
    /// `.passthrough()` / `.loose()`
    pub fn passthrough(&self) -> Schema {
        self.with_extra(Extra::Keep)
    }
    pub fn strip(&self) -> Schema {
        self.with_extra(Extra::Strip)
    }

    fn shape(&self) -> (&Vec<(String, Schema)>, Extra) {
        match &self.0.kind {
            Kind::Object(shape, extra) => (shape, *extra),
            _ => panic!("not an object schema"),
        }
    }
    /// `.extend({...})` and `.merge(z.object({...}))`: refinements of the
    /// original object are dropped, a repeated key keeps its position.
    pub fn extend<const N: usize>(&self, more: [(&str, Schema); N]) -> Schema {
        let (shape, extra) = self.shape();
        let mut shape = shape.clone();
        for (key, schema) in more {
            match shape.iter_mut().find(|(name, _)| name == key) {
                Some(entry) => entry.1 = schema,
                None => shape.push((key.to_owned(), schema)),
            }
        }
        make(Kind::Object(shape, extra))
    }
    pub fn merge(&self, other: &Schema) -> Schema {
        let (_, extra) = other.shape();
        let mut merged = self.extend([]);
        for (key, schema) in other.shape().0 {
            merged = merged.extend([(key.as_str(), schema.clone())]);
        }
        merged.with_extra(extra)
    }
    pub fn omit(&self, keys: &[&str]) -> Schema {
        let (shape, extra) = self.shape();
        make(Kind::Object(shape.iter().filter(|(key, _)| !keys.contains(&key.as_str())).cloned().collect(), extra))
    }
    pub fn pick(&self, keys: &[&str]) -> Schema {
        let (shape, extra) = self.shape();
        make(Kind::Object(shape.iter().filter(|(key, _)| keys.contains(&key.as_str())).cloned().collect(), extra))
    }
    pub fn partial(&self) -> Schema {
        let (shape, extra) = self.shape();
        make(Kind::Object(shape.iter().map(|(key, schema)| (key.clone(), schema.optional())).collect(), extra))
    }
    /// `schema.shape[key]`
    pub fn field(&self, key: &str) -> Option<Schema> {
        self.shape().0.iter().find(|(name, _)| name == key).map(|(_, schema)| schema.clone())
    }
    pub fn keys(&self) -> Vec<String> {
        self.shape().0.iter().map(|(key, _)| key.clone()).collect()
    }

    /// `schema.parse(value)`
    pub fn parse(&self, value: &Value) -> Res<Value> {
        self.parse_opt(Some(value)).map(|parsed| parsed.unwrap_or(Value::Null))
    }
    /// `schema.parse(value)` where the value or the result may be `undefined`.
    pub fn parse_opt(&self, value: Option<&Value>) -> Res<Option<Value>> {
        self.safe_parse(value).map_err(|issues| zod_error(&issues))
    }
    pub fn safe_parse(&self, value: Option<&Value>) -> Result<Option<Value>, Vec<Issue>> {
        let out = self.run(value);
        if out.issues.is_empty() { Ok(out.value) } else { Err(out.issues) }
    }
    /// `schema.safeParse(value).data`
    pub fn ok(&self, value: &Value) -> Option<Value> {
        self.safe_parse(Some(value)).ok().flatten()
    }
    pub fn accepts(&self, value: &Value) -> bool {
        self.run(Some(value)).issues.is_empty()
    }

    fn run(&self, input: Option<&Value>) -> Outcome {
        // Zod measures anything that has a length, even after the type was
        // already wrong; every other check needs a value of the right type.
        let measured = matches!(self.0.kind, Kind::String | Kind::Array(_));
        let mut out = self.capped(input).unwrap_or_else(|| self.0.kind.run(input));
        for check in &self.0.checks {
            let size = measured && matches!(check, Check::Min(_) | Check::Max(_) | Check::Length(_));
            let skip = if size { out.issues.iter().any(|issue| issue.last) } else { out.aborted() };
            if !skip
                && let Some(value) = out.value.as_mut()
                && (!size || value.is_string() || value.is_array())
            {
                check.run(value, &mut out.issues);
            }
        }
        out
    }

    /// Whether an object may leave the key out (`optin` in Zod). `unknown()`
    /// accepts `undefined`, but only as the value of a key that is there.
    fn allows_absence(&self) -> bool {
        match &self.0.kind {
            Kind::Optional(_) | Kind::Default(..) | Kind::Catch(..) | Kind::Prepare(..) => true,
            Kind::Nullable(inner) | Kind::Map(inner, _) | Kind::Pipe(inner, _) => inner.allows_absence(),
            Kind::Union(options) => options.iter().any(Schema::allows_absence),
            Kind::Lazy(build) => build().allows_absence(),
            _ => false,
        }
    }

    /// A list longer than the size checks at the start allow is not looked at.
    fn capped(&self, input: Option<&Value>) -> Option<Outcome> {
        let (Kind::Array(_), Some(value @ Value::Array(items))) = (&self.0.kind, input) else { return None };
        let sizes = self.0.checks.iter().take_while(|check| matches!(check, Check::Min(_) | Check::Max(_) | Check::Length(_)));
        let over = sizes.into_iter().find(|check| matches!(check, Check::Max(most) | Check::Length(most) if items.len() as f64 > *most))?;
        let (mut value, mut issues) = (value.clone(), Vec::new());
        over.run(&mut value, &mut issues);
        for issue in &mut issues {
            (issue.proceed, issue.last) = (false, true);
        }
        Some(Outcome { value: Some(value), issues, stopped: false })
    }
}

/// What a schema made of a value. A value with issues is still given to the
/// refinements of the object around it.
struct Outcome {
    value: Option<Value>,
    issues: Vec<Issue>,
    /// A failed pipe: no check may follow, whatever its issues allow.
    stopped: bool,
}

impl Outcome {
    fn new(value: Option<Value>, issues: Vec<Issue>) -> Self {
        Self { value, issues, stopped: false }
    }
    fn aborted(&self) -> bool {
        self.stopped || self.issues.iter().any(|issue| !issue.proceed)
    }
}

/// `new ZodError(issues)`
pub fn zod_error(issues: &[Issue]) -> JsError {
    let list = Value::Array(issues.iter().map(Issue::json).collect());
    JsError::class(&["ZodError"], stringify_pretty(&list)).with_data(issues.to_vec())
}

fn done(value: Value) -> Outcome {
    Outcome::new(Some(value), Vec::new())
}

impl Kind {
    fn run(&self, input: Option<&Value>) -> Outcome {
        // The value stays as it was when it is not even of the right type.
        let fail = |issue: Issue| Outcome::new(input.cloned(), vec![issue]);
        match self {
            Kind::String => match input {
                Some(value @ Value::String(_)) => done(value.clone()),
                other => fail(wrong_type("string", other)),
            },
            Kind::Number { coerce } => match input {
                Some(value @ Value::Number(_)) => done(value.clone()),
                other if *coerce => match coerce_to_number(other) {
                    Some(number) if number.is_finite() => done(number::to_value(number)),
                    number => {
                        let received = number_text(number.unwrap_or(f64::NAN));
                        fail(Issue::new(
                            "invalid_type",
                            format!("Invalid input: expected number, received {received}"),
                            details([("expected", "number".into()), ("code", "invalid_type".into()), ("received", received.into())]),
                        ))
                    }
                },
                other => fail(wrong_type("number", other)),
            },
            Kind::Boolean => match input {
                Some(value @ Value::Bool(_)) => done(value.clone()),
                other => fail(wrong_type("boolean", other)),
            },
            Kind::Null => match input {
                Some(Value::Null) => done(Value::Null),
                other => fail(wrong_type("null", other)),
            },
            Kind::Any => Outcome::new(input.cloned(), Vec::new()),
            Kind::Never => fail(wrong_type("never", input)),
            Kind::Literal(values) => match input {
                Some(value) if values.iter().any(|literal| same_literal(literal, value)) => done(value.clone()),
                _ => {
                    let message = if values.len() == 1 {
                        format!("Invalid input: expected {}", quoted(values, "|"))
                    } else {
                        format!("Invalid option: expected one of {}", quoted(values, "|"))
                    };
                    fail(Issue::new("invalid_value", message, details([("code", "invalid_value".into()), ("values", values.clone().into())])))
                }
            },
            Kind::Enum(values) => match input {
                Some(Value::String(text)) if values.contains(text) => done(Value::String(text.clone())),
                _ => {
                    let values: Vec<Value> = values.iter().map(|value| value.as_str().into()).collect();
                    let message = if values.len() == 1 {
                        format!("Invalid input: expected {}", quoted(&values, "|"))
                    } else {
                        format!("Invalid option: expected one of {}", quoted(&values, "|"))
                    };
                    fail(Issue::new("invalid_value", message, details([("code", "invalid_value".into()), ("values", values.into())])))
                }
            },
            Kind::Array(item) => {
                let Some(Value::Array(items)) = input else { return fail(wrong_type("array", input)) };
                let (mut out, mut issues) = (Vec::with_capacity(items.len()), Vec::new());
                for (index, value) in items.iter().enumerate() {
                    let found = item.run(Some(value));
                    issues.extend(below(Key::Index(index), found.issues));
                    out.push(found.value.unwrap_or(Value::Null));
                }
                Outcome::new(Some(Value::Array(out)), issues)
            }
            Kind::Tuple(items) => {
                let Some(Value::Array(values)) = input else { return fail(wrong_type("tuple", input)) };
                if values.len() != items.len() {
                    let (count, bound) = (items.len() as f64, values.len() < items.len());
                    let mut issue = if bound { too_small("array", Some("items"), count, true) } else { too_big("array", Some("items"), count, true) };
                    issue.proceed = false;
                    return fail(issue);
                }
                let (mut out, mut issues) = (Vec::new(), Vec::new());
                for (index, (schema, value)) in items.iter().zip(values).enumerate() {
                    let found = schema.run(Some(value));
                    issues.extend(below(Key::Index(index), found.issues));
                    out.push(found.value.unwrap_or(Value::Null));
                }
                Outcome::new(Some(Value::Array(out)), issues)
            }
            Kind::Object(shape, extra) => {
                let Some(Value::Object(source)) = input else { return fail(wrong_type("object", input)) };
                let (mut out, mut issues) = (Map::new(), Vec::new());
                for (key, schema) in shape {
                    let given = source.get(key);
                    let mut found = schema.run(given);
                    if given.is_none() && found.issues.is_empty() && !schema.allows_absence() {
                        found = Outcome::new(
                            None,
                            vec![Issue::new(
                                "invalid_type",
                                "Invalid input: expected nonoptional, received undefined",
                                details([("code", "invalid_type".into()), ("expected", "nonoptional".into())]),
                            )],
                        );
                    }
                    issues.extend(below(Key::Name(key.clone()), found.issues));
                    if let Some(value) = found.value {
                        out.insert(key.clone(), value);
                    }
                }
                if *extra != Extra::Strip {
                    let unknown = source.iter().filter(|(key, _)| !shape.iter().any(|(name, _)| name == *key));
                    if *extra == Extra::Keep {
                        out.extend(unknown.filter(|(key, _)| *key != "__proto__").map(|(key, value)| (key.clone(), value.clone())));
                        order_map(&mut out);
                    } else {
                        let keys: Vec<Value> = unknown.map(|(key, _)| key.as_str().into()).collect();
                        if !keys.is_empty() {
                            let plural = if keys.len() > 1 { "s" } else { "" };
                            let message = format!("Unrecognized key{plural}: {}", quoted(&keys, ", "));
                            let mut issue = Issue::new("unrecognized_keys", message, details([("code", "unrecognized_keys".into()), ("keys", keys.into())]));
                            issue.proceed = true;
                            issues.push(issue);
                        }
                    }
                }
                Outcome::new(Some(Value::Object(out)), issues)
            }
            Kind::Record(key_schema, value_schema) => {
                let Some(Value::Object(source)) = input else { return fail(wrong_type("record", input)) };
                let (mut out, mut issues) = (Map::new(), Vec::new());
                for (key, value) in source.iter().filter(|(key, _)| *key != "__proto__") {
                    let name = match key_schema.safe_parse(Some(&Value::String(key.clone()))) {
                        Ok(Some(Value::String(name))) => name,
                        Ok(_) => key.clone(),
                        Err(found) => {
                            let mut issue = Issue::new(
                                "invalid_key",
                                "Invalid key in record",
                                details([("code", "invalid_key".into()), ("origin", "record".into()), ("issues", found.iter().map(Issue::json).collect())]),
                            );
                            issue.path.push(Key::Name(key.clone()));
                            issues.push(issue);
                            continue;
                        }
                    };
                    let found = value_schema.run(Some(value));
                    issues.extend(below(Key::Name(key.clone()), found.issues));
                    if name != "__proto__" {
                        out.insert(name, found.value.unwrap_or(Value::Null));
                    }
                }
                // An enum key schema makes every listed key required.
                if let Kind::Enum(names) = &key_schema.0.kind {
                    for name in names.iter().filter(|name| !source.contains_key(*name)) {
                        let found = value_schema.run(None);
                        issues.extend(below(Key::Name(name.clone()), found.issues));
                        if let Some(value) = found.value {
                            out.insert(name.clone(), value);
                        }
                    }
                }
                Outcome::new(Some(Value::Object(out)), issues)
            }
            Kind::Union(options) => {
                let mut results = Vec::new();
                for option in options {
                    let result = option.run(input);
                    if result.issues.is_empty() {
                        return result;
                    }
                    results.push(result);
                }
                // Issues that are not type mismatches come from the one branch
                // that recognised the value; Zod reports those directly.
                let mut near = results.iter().enumerate().filter(|(_, result)| !result.aborted()).map(|(index, _)| index);
                if let (Some(only), None) = (near.next(), near.next()) {
                    return results.swap_remove(only);
                }
                let lists: Vec<Value> = results.iter().map(|result| result.issues.iter().map(Issue::json).collect()).collect();
                fail(Issue::new("invalid_union", "Invalid input", details([("code", "invalid_union".into()), ("errors", lists.into())])))
            }
            Kind::Tagged(key, options) => {
                let Some(Value::Object(source)) = input else { return fail(wrong_type("object", input)) };
                let tag = source.get(key);
                if let Some(option) = options.iter().find(|option| option.tag_accepts(key, tag)) {
                    return option.run(input);
                }
                let tags: Vec<Value> = options.iter().flat_map(|option| option.tags(key)).collect();
                let names: Vec<String> = tags
                    .iter()
                    .map(|tag| match tag {
                        Value::String(text) => format!("'{text}'"),
                        other => format!("'{}'", stringify(other)),
                    })
                    .collect();
                let message = format!("Invalid discriminator value. Expected {}", names.join(" | "));
                let mut issue = Issue::new(
                    "invalid_union",
                    message,
                    details([
                        ("code", "invalid_union".into()),
                        ("errors", Value::Array(Vec::new())),
                        ("note", "No matching discriminator".into()),
                        ("discriminator", key.as_str().into()),
                        ("options", tags.into()),
                    ]),
                );
                issue.path.push(Key::Name(key.clone()));
                fail(issue)
            }
            Kind::Optional(inner) => match input {
                None => Outcome::new(None, Vec::new()),
                value => inner.run(value),
            },
            Kind::Nullable(inner) => match input {
                Some(Value::Null) => done(Value::Null),
                value => inner.run(value),
            },
            Kind::Default(inner, fallback) => match input {
                None => done(fallback.clone()),
                value => {
                    let mut out = inner.run(value);
                    out.value.get_or_insert_with(|| fallback.clone());
                    out
                }
            },
            Kind::Catch(inner, fallback) => Outcome::new(inner.safe_parse(input).unwrap_or_else(|_| fallback.clone()), Vec::new()),
            Kind::Map(inner, change) => match inner.run(input) {
                left if piped_out(&left) => Outcome { stopped: true, ..left },
                Outcome { value: None, issues, .. } => Outcome::new(None, issues),
                Outcome { value: Some(value), mut issues, .. } => match change(value) {
                    Ok(value) => Outcome::new(Some(value), issues),
                    Err(error) => {
                        issues.push(Issue::new("custom", error.message().to_owned(), Map::new()));
                        Outcome::new(None, issues)
                    }
                },
            },
            Kind::Pipe(first, second) => match first.run(input) {
                left if piped_out(&left) => Outcome { stopped: true, ..left },
                mut left => {
                    let mut out = second.run(left.value.as_ref());
                    left.issues.append(&mut out.issues);
                    Outcome { issues: left.issues, ..out }
                }
            },
            Kind::Prepare(change, schema) => schema.run(change(input).as_ref()),
            Kind::Lazy(build) => build().run(input),
        }
    }
}

/// Any issue stops a pipe, except keys that do not belong to the value.
fn piped_out(left: &Outcome) -> bool {
    left.issues.iter().any(|issue| issue.code != "unrecognized_keys")
}

impl Schema {
    /// Every value a discriminated union accepts for `key`.
    fn tags(&self, key: &str) -> Vec<Value> {
        fn values(schema: &Schema) -> Vec<Value> {
            match &schema.0.kind {
                Kind::Literal(values) => values.clone(),
                Kind::Enum(values) => values.iter().map(|value| value.as_str().into()).collect(),
                Kind::Optional(inner) | Kind::Nullable(inner) => values(inner),
                _ => Vec::new(),
            }
        }
        match &self.0.kind {
            Kind::Object(shape, _) => shape.iter().find(|(name, _)| name == key).map(|(_, schema)| values(schema)).unwrap_or_default(),
            Kind::Tagged(_, options) | Kind::Union(options) => options.iter().flat_map(|option| option.tags(key)).collect(),
            Kind::Lazy(build) => build().tags(key),
            Kind::Map(inner, _) | Kind::Pipe(inner, _) => inner.tags(key),
            _ => Vec::new(),
        }
    }

    fn tag_accepts(&self, key: &str, tag: Option<&Value>) -> bool {
        match &self.0.kind {
            Kind::Object(shape, _) => shape.iter().find(|(name, _)| name == key).is_some_and(|(_, schema)| match (&schema.0.kind, tag) {
                (Kind::Literal(values), Some(tag)) => values.iter().any(|value| same_literal(value, tag)),
                (Kind::Enum(values), Some(Value::String(tag))) => values.contains(tag),
                (Kind::Optional(inner), None) => matches!(inner.0.kind, Kind::Literal(_) | Kind::Enum(_)),
                (Kind::Optional(_) | Kind::Nullable(_), tag) => schema.safe_parse(tag).is_ok(),
                _ => false,
            }),
            Kind::Tagged(inner, options) if inner == key => options.iter().any(|option| option.tag_accepts(key, tag)),
            Kind::Tagged(_, options) | Kind::Union(options) => options.iter().any(|option| option.tag_accepts(key, tag)),
            Kind::Lazy(build) => build().tag_accepts(key, tag),
            Kind::Map(inner, _) | Kind::Pipe(inner, _) => inner.tag_accepts(key, tag),
            _ => false,
        }
    }
}

fn same_literal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        _ => a == b,
    }
}

fn coerce_to_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Null => Some(0.0),
        Value::Bool(value) => Some(f64::from(u8::from(*value))),
        Value::Number(value) => value.as_f64(),
        Value::String(text) => Some(number::from_text(text)).filter(|number| !number.is_nan()),
        // `Number([x])` converts the joined text of the array.
        Value::Array(items) => match items.as_slice() {
            [] | [Value::Null] => Some(0.0),
            [Value::Bool(_)] => None,
            [only] => coerce_to_number(Some(only)),
            _ => None,
        },
        Value::Object(_) => None,
    }
}

impl Check {
    fn run(&self, value: &mut Value, issues: &mut Vec<Issue>) {
        // The measured size and how messages name it.
        let size = match &*value {
            // Zod counts code points, not UTF-16 units.
            Value::String(text) => Some((text.chars().count() as f64, "string", Some("characters"))),
            Value::Array(items) => Some((items.len() as f64, "array", Some("items"))),
            Value::Number(number) => number.as_f64().map(|number| (number, "number", None)),
            _ => None,
        };
        match self {
            Check::Min(bound) => {
                if let Some((amount, origin, unit)) = size
                    && amount < *bound
                {
                    issues.push(too_small(origin, unit, *bound, true));
                }
            }
            Check::Max(bound) => {
                if let Some((amount, origin, unit)) = size
                    && amount > *bound
                {
                    issues.push(too_big(origin, unit, *bound, true));
                }
            }
            Check::Above(bound) => {
                if let Some((amount, origin, unit)) = size
                    && amount <= *bound
                {
                    issues.push(too_small(origin, unit, *bound, false));
                }
            }
            Check::Below(bound) => {
                if let Some((amount, origin, unit)) = size
                    && amount >= *bound
                {
                    issues.push(too_big(origin, unit, *bound, false));
                }
            }
            Check::Length(count) => {
                if let Some((amount, origin, unit)) = size
                    && amount != *count
                {
                    let mut issue = if amount > *count { too_big(origin, unit, *count, true) } else { too_small(origin, unit, *count, true) };
                    issue.detail.insert("exact".into(), true.into());
                    issue.message = issue.message.replace(if amount > *count { "<=" } else { ">=" }, "exactly ");
                    issues.push(issue);
                }
            }
            Check::Integer => {
                let Value::Number(number) = &*value else { return };
                if let Some(integer) = safe_integer(value) {
                    // `3.0` in a file is the integer 3 for JavaScript.
                    if number.is_f64() {
                        *value = integer.into();
                    }
                    return;
                }
                let number = number.as_f64().unwrap_or(f64::NAN);
                if number.fract() != 0.0 {
                    issues.push(Issue::new(
                        "invalid_type",
                        "Invalid input: expected int, received number",
                        details([("expected", "int".into()), ("format", "safeint".into()), ("code", "invalid_type".into())]),
                    ));
                } else {
                    const LIMIT: f64 = 9_007_199_254_740_991.0;
                    let mut issue = if number > 0.0 { too_big("int", None, LIMIT, true) } else { too_small("int", None, -LIMIT, true) };
                    issue.detail.insert("note".into(), "Integers must be within the safe integer range.".into());
                    issues.push(issue);
                }
            }
            Check::Pattern(regex, source) => {
                if let Value::String(text) = &*value
                    && !regex.test(text)
                {
                    push_format(issues, "regex", format!("Invalid string: must match pattern {source}"), Some(source));
                }
            }
            Check::Starts(prefix) => {
                if let Value::String(text) = &*value
                    && !text.starts_with(prefix.as_str())
                {
                    push_format(issues, "starts_with", format!("Invalid string: must start with \"{prefix}\""), None);
                }
            }
            Check::Format(name, message, test, pattern) => {
                if let Value::String(text) = &*value
                    && !test(text)
                {
                    let pattern = pattern.map(|pattern| format!("/{}/", pattern()));
                    push_format(issues, name, (*message).to_owned(), pattern.as_deref());
                }
            }
            Check::Url => {
                let Value::String(text) = value else { return };
                if url::Url::parse(trim(text)).is_ok() {
                    *text = trim(text).replace(['\t', '\n', '\r'], "");
                } else {
                    push_format(issues, "url", "Invalid URL".to_owned(), None);
                    if let Some(issue) = issues.last_mut() {
                        issue.detail.shift_remove("origin");
                    }
                }
            }
            Check::Trim => {
                if let Value::String(text) = value {
                    *text = trim(text).to_owned();
                }
            }
            Check::Lower => {
                if let Value::String(text) = value {
                    *text = text.to_lowercase();
                }
            }
            Check::Refine(test, path, message) => {
                if !test(value) {
                    let mut issue = Issue::new("custom", message.clone(), Map::new());
                    issue.path = path.clone();
                    issue.proceed = true;
                    issues.push(issue);
                }
            }
            Check::Review(review) => review(value, &mut Context { issues }),
        }
    }
}

fn push_format(issues: &mut Vec<Issue>, format: &str, message: String, pattern: Option<&str>) {
    let mut detail = details([("origin", "string".into()), ("code", "invalid_format".into()), ("format", format.into())]);
    if let Some(pattern) = pattern {
        detail.insert("pattern".into(), pattern.into());
    }
    let mut issue = Issue::new("invalid_format", message, detail);
    issue.proceed = true;
    issues.push(issue);
}

/// One line per issue, `path: message`, for logs.
pub fn describe(issues: &[Issue]) -> String {
    let mut out = String::new();
    for issue in issues {
        let _ = writeln!(out, "{}: {}", issue.path_text(), issue.message);
    }
    out.trim_end().to_owned()
}

/// A schema built once per thread, on first use:
/// `schema! { pub fn message_schema() = z::object([...]); }`
#[macro_export]
macro_rules! schema {
    ($($(#[$meta:meta])* $vis:vis fn $name:ident() = $body:expr;)*) => {
        $($(#[$meta])* $vis fn $name() -> $crate::z::Schema {
            thread_local!(static SCHEMA: $crate::z::Schema = $body);
            SCHEMA.with(|schema| schema.clone())
        })*
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{json, parse};

    #[test]
    fn a_prototype_key_is_dropped() {
        let value = parse(r#"{"b":1,"__proto__":{"admin":true},"7":2,"a":3}"#).unwrap();
        assert_eq!(stringify(&record(string(), unknown()).parse(&value).unwrap()), r#"{"7":2,"b":1,"a":3}"#);
        // Index keys come before those of the shape, as in any object of JavaScript.
        assert_eq!(stringify(&object([("a", number())]).passthrough().parse(&value).unwrap()), r#"{"7":2,"a":3,"b":1}"#);
        assert!(!strict([("a", number())]).accepts(&json!({ "a": 1, "__proto__": 1 })));
    }

    #[test]
    fn coerced_numbers() {
        let read = |text: &str| coerce_number().safe_parse(Some(&json!(text))).map(|number| stringify(&number)).map_err(|issues| issues[0].message.clone());
        for (text, number) in [("0b101", "5"), ("0o17", "15"), ("0x1F", "31"), (" 1e3 ", "1000"), ("", "0"), ("0x10000000000000000", "18446744073709552000")] {
            assert_eq!(read(text).as_deref(), Ok(number), "{text}");
        }
        for (text, received) in [("0x", "NaN"), ("0x+5", "NaN"), ("+0x5", "NaN"), ("inf", "NaN"), ("1e999", "Infinity"), ("-Infinity", "-Infinity")] {
            assert_eq!(read(text), Err(format!("Invalid input: expected number, received {received}")), "{text}");
        }
    }

    #[test]
    fn urls_are_read_as_a_browser_reads_them() {
        let schema = string().url();
        assert_eq!(schema.parse(&json!(" https://example.com/a\tb\n ")).unwrap(), json!("https://example.com/ab"));
        for text in ["http:example.com", "mailto:a@example.com", "ws://[::1]:8788/instance", "https://例子.测试/", "x:"] {
            assert!(schema.accepts(&json!(text)), "{text}");
        }
        for text in ["https://", "example.com", "http://a:99999/", "http://a:b/", "http://[::1/", "http://a b/", "/a", "http://999.1.1.1/"] {
            assert!(!schema.accepts(&json!(text)), "{text}");
        }
    }
}

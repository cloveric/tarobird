use std::any::Any;
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use crate::json::{Map, Value};

pub type Res<T = ()> = Result<T, JsError>;

struct Inner {
    /// Most derived class first; `Error` is implied.
    classes: Cow<'static, [&'static str]>,
    message: String,
    code: Option<String>,
    cause: Option<JsError>,
    props: RefCell<Map<String, Value>>,
    data: Option<Rc<dyn Any>>,
}

/// An `Error` instance. Cloning keeps identity, like passing the same object.
#[derive(Clone)]
pub struct JsError(Rc<Inner>);

impl JsError {
    pub fn new(message: impl Into<String>) -> Self {
        Self::build(&[], message)
    }

    fn build(classes: &'static [&'static str], message: impl Into<String>) -> Self {
        Self(Rc::new(Inner { classes: Cow::Borrowed(classes), message: message.into(), code: None, cause: None, props: RefCell::new(Map::new()), data: None }))
    }

    /// `classes` lists the most derived class first, then its parents.
    pub fn class(classes: &'static [&'static str], message: impl Into<String>) -> Self {
        Self::build(classes, message)
    }

    pub fn type_error(message: impl Into<String>) -> Self {
        Self::build(&["TypeError"], message)
    }

    pub fn syntax(message: impl Into<String>) -> Self {
        Self::build(&["SyntaxError"], message)
    }

    pub fn aborted() -> Self {
        Self::build(&["AbortError"], "This operation was aborted")
    }

    fn edit(self, change: impl FnOnce(&mut Inner)) -> Self {
        let mut inner = match Rc::try_unwrap(self.0) {
            Ok(inner) => inner,
            Err(shared) => Inner {
                classes: shared.classes.clone(),
                message: shared.message.clone(),
                code: shared.code.clone(),
                cause: shared.cause.clone(),
                props: RefCell::new(shared.props.borrow().clone()),
                data: shared.data.clone(),
            },
        };
        change(&mut inner);
        Self(Rc::new(inner))
    }

    pub fn with_code(self, code: impl Into<String>) -> Self {
        let code = code.into();
        self.edit(|inner| inner.code = Some(code))
    }

    pub fn with_cause(self, cause: JsError) -> Self {
        self.edit(|inner| inner.cause = Some(cause))
    }

    pub fn with_data<T: 'static>(self, data: T) -> Self {
        self.edit(|inner| inner.data = Some(Rc::new(data)))
    }

    pub fn with(self, key: &str, value: impl Into<Value>) -> Self {
        self.set(key, value);
        self
    }

    /// Sets a property on this error without changing another owner's copy.
    pub fn with_own_property(self, key: &str, value: Value) -> Self {
        self.edit(|inner| {
            inner.props.get_mut().insert(key.to_owned(), value);
        })
    }

    /// Adds a property to the existing object, visible through every clone.
    pub fn set(&self, key: &str, value: impl Into<Value>) {
        self.0.props.borrow_mut().insert(key.to_owned(), value.into());
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        self.0.props.borrow().get(key).cloned()
    }

    pub fn get_str(&self, key: &str) -> Option<String> {
        self.get(key).and_then(|value| value.as_str().map(str::to_owned))
    }

    pub fn data<T: 'static>(&self) -> Option<&T> {
        self.0.data.as_deref().and_then(|data| data.downcast_ref())
    }

    /// `instanceof`
    pub fn is(&self, class: &str) -> bool {
        class == "Error" || self.0.classes.contains(&class)
    }

    pub fn name(&self) -> &str {
        self.0.classes.first().copied().unwrap_or("Error")
    }

    pub fn message(&self) -> &str {
        &self.0.message
    }

    pub fn code(&self) -> Option<&str> {
        self.0.code.as_deref()
    }

    pub fn has_code(&self, code: &str) -> bool {
        self.code() == Some(code)
    }

    pub fn cause(&self) -> Option<&JsError> {
        self.0.cause.as_ref()
    }

    pub fn same(&self, other: &JsError) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// `String(error)`
impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.message.is_empty() { f.write_str(self.name()) } else { write!(f, "{}: {}", self.name(), self.0.message) }
    }
}

impl fmt::Debug for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")?;
        if let Some(code) = self.code() {
            write!(f, " [{code}]")?;
        }
        if let Some(cause) = self.cause() {
            write!(f, " (cause: {cause:?})")?;
        }
        Ok(())
    }
}

impl std::error::Error for JsError {}

impl From<std::io::Error> for JsError {
    fn from(error: std::io::Error) -> Self {
        crate::fs::io_error(&error, "", None)
    }
}

impl From<serde_json::Error> for JsError {
    fn from(error: serde_json::Error) -> Self {
        JsError::syntax(error.to_string())
    }
}

impl From<&str> for JsError {
    fn from(message: &str) -> Self {
        JsError::new(message)
    }
}

impl From<String> for JsError {
    fn from(message: String) -> Self {
        JsError::new(message)
    }
}

/// `throw new Error(...)`
#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => { return Err($crate::JsError::new(format!($($arg)*))) };
}

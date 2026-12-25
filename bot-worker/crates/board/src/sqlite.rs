//! The few calls of the `sqlite3` package the original uses, with the same
//! results and error texts, and the way work gets off the event loop.
//!
//! The original opens one connection per read and one per transaction; each
//! runs its statements in order on Node's thread pool, so readers and other
//! stores are not held up by one that waits for the write lock. Here a whole
//! read or transaction is one job on the blocking pool that owns its
//! connection. Nothing inside a transaction needs the event loop, and a job
//! that holds the write lock can never wait for another job.
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Error, OpenFlags, Params};

use tb_js::json::{Map, Value};
use tb_js::{JsError, Res};

/// Runs blocking work away from the event loop. Like a started promise it
/// finishes even when nobody waits for the result any more.
pub async fn job<T: Send + 'static>(work: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    match tokio::task::spawn_blocking(move || work().map_err(|error| Box::new(Plain::from(error)))).await {
        Ok(result) => result.map_err(|error| JsError::from(*error)),
        Err(error) => Err(JsError::new(format!("Kanban database worker stopped: {error}"))),
    }
}

/// `JsError` belongs to one thread; this is what crosses between them.
struct Plain {
    name: String,
    message: String,
    code: Option<String>,
    errno: Option<Value>,
}

impl From<JsError> for Plain {
    fn from(error: JsError) -> Self {
        Self { name: error.name().to_owned(), message: error.message().to_owned(), code: error.code().map(str::to_owned), errno: error.get("errno") }
    }
}

impl From<Plain> for JsError {
    fn from(plain: Plain) -> Self {
        let mut error = match plain.name.as_str() {
            "TypeError" => JsError::type_error(plain.message),
            "SyntaxError" => JsError::syntax(plain.message),
            _ => JsError::new(plain.message),
        };
        if let Some(code) = plain.code {
            error = error.with_code(code);
        }
        match plain.errno {
            Some(errno) => error.with("errno", errno),
            None => error,
        }
    }
}

/// `sqlite_code_string` of the package.
fn code_name(code: i32) -> &'static str {
    match code {
        1 => "SQLITE_ERROR",
        2 => "SQLITE_INTERNAL",
        3 => "SQLITE_PERM",
        4 => "SQLITE_ABORT",
        5 => "SQLITE_BUSY",
        6 => "SQLITE_LOCKED",
        7 => "SQLITE_NOMEM",
        8 => "SQLITE_READONLY",
        9 => "SQLITE_INTERRUPT",
        10 => "SQLITE_IOERR",
        11 => "SQLITE_CORRUPT",
        12 => "SQLITE_NOTFOUND",
        13 => "SQLITE_FULL",
        14 => "SQLITE_CANTOPEN",
        15 => "SQLITE_PROTOCOL",
        16 => "SQLITE_EMPTY",
        17 => "SQLITE_SCHEMA",
        18 => "SQLITE_TOOBIG",
        19 => "SQLITE_CONSTRAINT",
        20 => "SQLITE_MISMATCH",
        21 => "SQLITE_MISUSE",
        22 => "SQLITE_NOLFS",
        23 => "SQLITE_AUTH",
        24 => "SQLITE_FORMAT",
        25 => "SQLITE_RANGE",
        26 => "SQLITE_NOTADB",
        _ => "SQLITE_UNKNOWN",
    }
}

/// `SQLITE_CONSTRAINT: UNIQUE constraint failed: …`, code and number as the
/// package reports them: it does not enable extended result codes.
fn sqlite_error(error: Error) -> JsError {
    let (code, message) = match error {
        Error::SqliteFailure(code, message) => (code, message),
        Error::SqlInputError { error, msg, .. } => (error, Some(msg)),
        other => return JsError::new(other.to_string()),
    };
    let primary = code.extended_code.get() & 0xff;
    let name = code_name(primary);
    let message = message.unwrap_or_else(|| code.to_string());
    JsError::new(format!("{name}: {message}")).with_code(name).with("errno", primary)
}

/// One result row, by column name, like the objects the package returns.
#[derive(Clone, Debug)]
pub struct Row(pub Map<String, Value>);

impl Row {
    pub fn value(&self, column: &str) -> Value {
        self.0.get(column).cloned().unwrap_or_default()
    }
    pub fn text(&self, column: &str) -> &str {
        self.0.get(column).and_then(Value::as_str).unwrap_or("")
    }
    pub fn string(&self, column: &str) -> String {
        self.text(column).to_owned()
    }
    /// `row.column ? … : …`: neither `NULL` nor empty text.
    pub fn filled(&self, column: &str) -> Option<&str> {
        self.0.get(column).and_then(Value::as_str).filter(|text| !text.is_empty())
    }
    pub fn int(&self, column: &str) -> i64 {
        self.0.get(column).and_then(Value::as_i64).unwrap_or(0)
    }
    /// The number unless it is `NULL`.
    pub fn number(&self, column: &str) -> Option<Value> {
        self.0.get(column).filter(|value| value.is_number()).cloned()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    ReadOnly,
    ReadWrite,
}

pub struct Database(Connection);

impl Database {
    /// `new sqlite3.Database(path, mode | OPEN_FULLMUTEX)`: never creates it.
    pub fn open(path: &str, mode: Mode) -> Res<Self> {
        let access = match mode {
            Mode::ReadOnly => OpenFlags::SQLITE_OPEN_READ_ONLY,
            Mode::ReadWrite => OpenFlags::SQLITE_OPEN_READ_WRITE,
        };
        Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_FULL_MUTEX).map(Self).map_err(|error| match error {
            // rusqlite adds the path to this one message.
            Error::SqliteFailure(code, Some(text)) => {
                let text = text.strip_suffix(&format!(": {path}")).unwrap_or(&text).to_owned();
                sqlite_error(Error::SqliteFailure(code, Some(text)))
            }
            other => sqlite_error(other),
        })
    }

    pub fn close(self) -> Res {
        self.0.close().map_err(|(_, error)| sqlite_error(error))
    }

    /// `database.exec(sql)`: any number of statements.
    pub fn exec(&self, sql: &str) -> Res {
        self.0.execute_batch(sql).map_err(sqlite_error)
    }

    /// `database.run(sql, params)`, answering `this.lastID`.
    pub fn run(&self, sql: &str, params: impl Params) -> Res<i64> {
        self.0.execute(sql, params).map_err(sqlite_error)?;
        Ok(self.0.last_insert_rowid())
    }

    /// `database.get(sql, params)`: the first row.
    pub fn get(&self, sql: &str, params: impl Params) -> Res<Option<Row>> {
        let mut found = None;
        self.each(sql, params, |row| {
            found = Some(row);
            false
        })?;
        Ok(found)
    }

    /// `database.all(sql, params)`
    pub fn all(&self, sql: &str, params: impl Params) -> Res<Vec<Row>> {
        let mut rows = Vec::new();
        self.each(sql, params, |row| {
            rows.push(row);
            true
        })?;
        Ok(rows)
    }

    fn each(&self, sql: &str, params: impl Params, mut take: impl FnMut(Row) -> bool) -> Res {
        let mut statement = self.0.prepare(sql).map_err(sqlite_error)?;
        let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
        let mut rows = statement.query(params).map_err(sqlite_error)?;
        while let Some(row) = rows.next().map_err(sqlite_error)? {
            let mut map = Map::new();
            for (index, name) in names.iter().enumerate() {
                let value = match row.get_ref(index).map_err(sqlite_error)? {
                    ValueRef::Integer(number) => number.into(),
                    ValueRef::Real(number) => number.into(),
                    ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into(),
                    // Every table is STRICT and none has a BLOB column.
                    ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                };
                map.insert(name.clone(), value);
            }
            if !take(Row(map)) {
                break;
            }
        }
        Ok(())
    }

    /// `BEGIN IMMEDIATE`, the work, `COMMIT`; any error rolls back.
    pub fn immediate<T>(&self, work: impl FnOnce(&Self) -> Res<T>) -> Res<T> {
        self.exec("BEGIN IMMEDIATE")?;
        let result = work(self).and_then(|value| self.exec("COMMIT").map(|()| value));
        if result.is_err() {
            let _ = self.exec("ROLLBACK");
        }
        result
    }
}

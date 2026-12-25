//! `src/gateway/receipts.ts`
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;

use tb_core_api::{RECEIPT_DEFERRED_ERROR, SharedMap};
use tb_js::hash::{sha256_hex, uuid};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{Promise, Res, Value, obj, path, schema, time, z};
use tb_protocol::index::json_schema;
use tb_state::json_store::JsonStore;

schema! {
    fn result_schema() = z::object([
        ("ok", z::boolean()),
        ("result", json_schema().optional()),
        ("error", z::choice(["operation_failed", "operation_interrupted"]).optional()),
    ]);
    fn receipt_schema() = z::object([
        ("state", z::choice(["running", "complete"])),
        ("result", result_schema().optional()),
        ("retryUntil", z::number().optional()),
    ])
    .nullable();
    fn identity_schema() = z::object([("id", z::string().regex(r"^[A-Za-z0-9_-]{8,128}$", ""))]).passthrough().nullable();
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReceiptResult {
    /// `ok: true` with the operation's own result.
    Done(Option<Value>),
    /// `operation_failed`
    Failed,
    /// `operation_interrupted`: it may or may not have happened.
    Interrupted,
}

impl ReceiptResult {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Done(_))
    }

    pub fn value(&self) -> Value {
        match self {
            Self::Done(result) => obj! { "ok": true, "result" ?: result.clone() },
            Self::Failed => obj! { "ok": false, "error": "operation_failed" },
            Self::Interrupted => obj! { "ok": false, "error": "operation_interrupted" },
        }
    }

    fn read(value: &Value) -> Self {
        if value["ok"] == true {
            Self::Done(value.get("result").cloned())
        } else if value.str_prop("error") == Some("operation_interrupted") {
            Self::Interrupted
        } else {
            Self::Failed
        }
    }
}

/// What is stored about an operation.
#[derive(Clone, Debug, PartialEq)]
pub struct Receipt {
    pub complete: bool,
    pub result: Option<ReceiptResult>,
    pub retry_until: Option<i64>,
}

impl Receipt {
    fn read(value: &Value) -> Self {
        Self {
            complete: value.str_prop("state") == Some("complete"),
            result: value.get("result").map(ReceiptResult::read),
            retry_until: value.i64_prop("retryUntil"),
        }
    }
}

pub type Authorize = Rc<dyn Fn() -> LocalFuture<'static, Res>>;

/// One fsynced receipt per operation avoids loading an unbounded history into
/// memory. An interrupted side effect needs an explicit user retry: replaying it
/// automatically could repeat an approval, a shell command, or a payment.
#[derive(Clone)]
pub struct Receipts {
    directory: String,
    active: SharedMap<Promise<ReceiptResult>>,
    creating_epoch: SharedMap<Promise<String>>,
}

impl Receipts {
    pub fn new(state_dir: &str) -> Self {
        Self { directory: path::join(&[state_dir, "gateway-receipts"]), active: SharedMap::new(), creating_epoch: SharedMap::new() }
    }

    /// Identity of this receipt store, read from disk on every call (never
    /// cached): a wiped or replaced store gets a new one. A missing receipt
    /// proves "never started" only under the identity seen when deciding.
    pub async fn epoch(&self) -> Res<String> {
        let file = JsonStore::new(path::join(&[&self.directory, "store-identity.json"]), |value| identity_schema().parse(&value));
        if let Some(id) = file.read(Value::Null).await?.str_prop("id") {
            return Ok(id.to_owned());
        }
        if let Some(creating) = self.creating_epoch.get("") {
            return creating.await;
        }
        let creating_epoch = self.creating_epoch.clone();
        let creating = Promise::start(async move {
            let id = format!("rs_{}", uuid().replace('-', ""));
            let written = file.write(&obj! { "id": id.as_str() }).await;
            creating_epoch.delete("");
            written.map(|()| id)
        });
        if !creating.is_settled() {
            self.creating_epoch.set("", creating.clone());
        }
        creating.await
    }

    fn file(&self, key: &str) -> JsonStore<Value> {
        JsonStore::new(path::join(&[&self.directory, &format!("{}.json", sha256_hex(key.as_bytes()))]), |value| receipt_schema().parse(&value))
    }

    /// Readback must never turn an interrupted mutation into another invocation.
    pub async fn inspect(&self, key: &str) -> Res<Option<Receipt>> {
        let stored = self.file(key).read(Value::Null).await?;
        Ok((!stored.is_null()).then(|| Receipt::read(&stored)))
    }

    /// Whether this process is running the operation now.
    pub fn is_running(&self, key: &str) -> bool {
        self.active.has(key)
    }

    /// Runs `operation` at most once for `key`. Callers that arrive while it
    /// runs share its result.
    pub async fn run(&self, key: &str, operation: impl Future<Output = Res<Value>> + 'static) -> Res<ReceiptResult> {
        self.run_with(key, operation, 0, None).await
    }

    /// `idempotent_retry_ms`: only notifications whose provider ignores
    /// repetitions may run again after a failure, for this long. Each caller
    /// must be authorized before joining someone else's work.
    pub async fn run_with(
        &self,
        key: &str,
        operation: impl Future<Output = Res<Value>> + 'static,
        idempotent_retry_ms: i64,
        authorize: Option<Authorize>,
    ) -> Res<ReceiptResult> {
        if let Some(authorize) = &authorize {
            authorize().await?;
        }
        if let Some(existing) = self.active.get(key) {
            return existing.await;
        }
        let (file, active, name) = (self.file(key), self.active.clone(), key.to_owned());
        let task = Promise::start(async move {
            // Registered below before this continues: the first read yields.
            let result = perform(file, operation, idempotent_retry_ms, authorize).await;
            active.delete(&name);
            result
        });
        if !task.is_settled() {
            self.active.set(key, task.clone());
        }
        task.await
    }
}

fn record(state: &str, result: Option<&ReceiptResult>, retry_until: Option<i64>) -> Value {
    obj! { "state": state, "result" ?: result.map(ReceiptResult::value), "retryUntil" ?: retry_until }
}

async fn perform(
    file: JsonStore<Value>,
    operation: impl Future<Output = Res<Value>> + 'static,
    idempotent_retry_ms: i64,
    authorize: Option<Authorize>,
) -> Res<ReceiptResult> {
    let mut operation = pin!(operation);
    let stored = file.read(Value::Null).await?;
    let old = (!stored.is_null()).then(|| Receipt::read(&stored));
    if let Some(authorize) = &authorize {
        authorize().await?;
    }
    let first_retry = (old.is_none() && idempotent_retry_ms > 0).then(|| time::now_ms() + idempotent_retry_ms);
    let retry_until = old.as_ref().and_then(|old| old.retry_until).or(first_retry);
    let retry = idempotent_retry_ms > 0 && retry_until.is_some_and(|until| until > time::now_ms());
    if let Some(Receipt { complete: true, result: Some(result), .. }) = &old
        && (result.is_ok() || !retry)
    {
        return Ok(result.clone());
    }
    if old.is_some() && !retry {
        let result = ReceiptResult::Interrupted;
        file.write(&record("complete", Some(&result), None)).await?;
        return Ok(result);
    }
    file.write(&record("running", None, retry_until)).await?;
    if let Some(authorize) = &authorize
        && let Err(error) = authorize().await
    {
        // No side effect has started. Preserve the prior retry state rather than
        // turning an authorization rejection into a consumed or failed operation.
        file.write(&stored).await?;
        return Err(error);
    }
    let result = match operation.as_mut().await {
        Ok(result) => ReceiptResult::Done(Some(result)),
        Err(error) if error.is(RECEIPT_DEFERRED_ERROR) => {
            // Restore the previous state so the message remains replayable on the
            // replacement worker.
            file.write(&stored).await?;
            return Err(error);
        }
        Err(_) => ReceiptResult::Failed,
    };
    file.write(&record("complete", Some(&result), retry_until)).await?;
    Ok(result)
}

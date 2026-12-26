//! `src/gateway/engine-quota.ts`
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{Engine, QuotaOptions, QuotaResult};
use tb_engine_kit::account_quota::unavailable_quota;
use tb_engine_kit::engine_quota_scope::{quota_account_proof_reply_schema, quota_account_proof_request_schema};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, Promise, Res, Value, bail, hash, obj, re, spawn, time};
use tb_protocol::engine_quota::{
    ENGINE_QUOTA_REFRESH_MS, native_quota_reply_schema, native_quota_request_schema, quota_reading_expired, quota_snapshot_schema,
};

pub type ReadQuota = Rc<dyn Fn(QuotaOptions) -> LocalFuture<'static, Res<Option<QuotaResult>>>>;

pub struct EngineQuotaOptions {
    pub bot_id: String,
    pub engine: Engine,
    pub read: Option<ReadQuota>,
    pub get_account_proof_key: Option<Rc<dyn Fn() -> Option<Rc<[u8]>>>>,
    pub now: Rc<dyn Fn() -> i64>,
}

impl EngineQuotaOptions {
    pub fn new(bot_id: impl Into<String>, engine: Engine) -> Self {
        Self { bot_id: bot_id.into(), engine, read: None, get_account_proof_key: None, now: Rc::new(time::now_ms) }
    }
}

struct Refresh {
    reading: Promise<QuotaResult>,
    revision: String,
}

struct Proof {
    revision: String,
    account_key: String,
    proof_key: Rc<[u8]>,
}

/// No credentials or raw account identifiers leave the worker. Equal home
/// directories never prove that two Bots share an account; only a native
/// account proof, keyed with the Hub's ephemeral key, may be matched through
/// the private `quota.accountProof` call. It never enters a `quota.get` reply.
pub struct GatewayEngineQuota {
    options: EngineQuotaOptions,
    unsupported_revision: String,
    active: Rc<RefCell<Option<Refresh>>>,
    refresh_revision: RefCell<Option<String>>,
    next_refresh_at: Cell<i64>,
    last_proof: RefCell<Option<Proof>>,
}

impl GatewayEngineQuota {
    pub fn new(options: EngineQuotaOptions) -> Self {
        Self {
            options,
            unsupported_revision: hash::uuid(),
            active: Rc::default(),
            refresh_revision: RefCell::default(),
            next_refresh_at: Cell::new(0),
            last_proof: RefCell::default(),
        }
    }

    fn now(&self) -> i64 {
        (self.options.now)()
    }

    fn proof_key(&self) -> Option<Rc<[u8]>> {
        self.options.get_account_proof_key.as_ref().and_then(|get| get())
    }

    fn read(&self, refresh: bool, expected_revision: Option<&str>) -> impl Future<Output = Res<QuotaResult>> + use<> {
        let reading = self.options.read.as_ref().map(|read| {
            // A passive Unified OAuth read runs both --version and login --status.
            let timeout_ms = match (refresh, self.options.engine) {
                (true, _) => ENGINE_QUOTA_REFRESH_MS,
                (false, Engine::Antigravity) => 2_000,
                (false, _) => 1_500,
            };
            // A cancelled read must not stop a chatting worker. The adapters
            // own their helpers and watch this deadline themselves.
            read(QuotaOptions {
                refresh,
                expected_revision: expected_revision.map(str::to_owned),
                account_proof_key: self.proof_key().map(|key| key.to_vec()),
                signal: Some(AbortSignal::timeout(timeout_ms + 500)),
                timeout_ms: Some(timeout_ms),
            })
        });
        let (engine, revision, now) = (self.options.engine, self.unsupported_revision.clone(), self.options.now.clone());
        async move {
            let result = match reading {
                Some(reading) => reading.await?,
                None => None,
            };
            Ok(result.unwrap_or_else(|| QuotaResult { revision, snapshot: unavailable_quota(engine, "not_adapted", now(), "unknown"), proof: None }))
        }
    }

    /// The refresh for this login: the running one, or a new one unless the
    /// last began less than a minute ago.
    fn refresh(&self, revision: &str) -> Option<Promise<QuotaResult>> {
        if let Some(active) = &*self.active.borrow() {
            return (active.revision == revision).then(|| active.reading.clone());
        }
        if self.now() < self.next_refresh_at.get() {
            return None;
        }
        self.next_refresh_at.set(self.now() + 60_000);
        let reading = Promise::start(self.read(true, Some(revision)));
        self.active.replace(Some(Refresh { reading: reading.clone(), revision: revision.to_owned() }));
        let (active, current) = (self.active.clone(), reading.clone());
        spawn(async move {
            let _ = current.clone().await;
            let mut active = active.borrow_mut();
            if active.as_ref().is_some_and(|active| active.reading.same(&current)) {
                *active = None;
            }
        });
        Some(reading)
    }

    /// `quota.get`
    pub async fn call(&self, raw: Value) -> Res<Value> {
        let request = native_quota_request_schema().parse(&raw)?;
        let expected = request.str_prop("expectedRevision").filter(|expected| !expected.is_empty());
        let refresh = request.bool_prop("refresh") == Some(true);
        if request.str_prop("scopeId") != Some(&self.options.bot_id) || refresh && expected.is_none() {
            bail!("quota_request_invalid");
        }
        let engine = self.options.engine;
        // Read the current credential and configuration generation even on a
        // cache hit: a login or worker change must not show the old account.
        let mut result = self.read(false, None).await?;
        if self.refresh_revision.borrow().as_ref() != Some(&result.revision) {
            self.next_refresh_at.set(0);
            self.refresh_revision.replace(Some(result.revision.clone()));
        }
        let mode = |snapshot: &Value| snapshot.prop("capability").and_then(|capability| capability.str_prop("mode")).map(str::to_owned);
        if expected.is_some_and(|expected| expected != result.revision) {
            result = QuotaResult { revision: result.revision, snapshot: unavailable_quota(engine, "auth_changed", self.now(), "unknown"), proof: None };
        } else if refresh
            && mode(&result.snapshot).as_deref() == Some("active")
            && let Some(reading) = self.refresh(&result.revision)
        {
            result = reading.await?;
        }
        let QuotaResult { revision, snapshot, proof } = result;
        let mut snapshot = quota_snapshot_schema().parse(&snapshot)?;
        if snapshot.str_prop("state") == Some("ready") && quota_reading_expired(&snapshot, self.now()) {
            snapshot["state"] = "stale".into();
        }
        // The cooldown belongs to the login it was started for; a reply about
        // another one has none.
        let next = self.next_refresh_at.get();
        if mode(&snapshot).as_deref() == Some("active") && next > self.now() && self.refresh_revision.borrow().as_ref() == Some(&revision) {
            snapshot["nextRefreshAt"] = time::iso(next).into();
        }
        self.remember_proof(proof.as_ref(), &revision, &snapshot);
        let Value::Object(snapshot) = snapshot else { bail!("quota_request_invalid") };
        let bot_id = self.options.bot_id.as_str();
        let value = obj! {
            ..snapshot, "id": bot_id, "revision": revision.as_str(), "engine": engine.as_str(), "label": engine.as_str(),
            "botIds": vec![bot_id], "sharing": "unverified",
        };
        native_quota_reply_schema().parse(&obj! { "scopeId": bot_id, "revision": revision, "value": value })
    }

    fn remember_proof(&self, proof: Option<&Value>, revision: &str, snapshot: &Value) {
        let account_key = proof.and_then(|proof| proof.str_prop("accountKey")).filter(|key| re!("^[0-9a-f]{64}$", "").test(key));
        let current =
            proof.is_some_and(|proof| proof.str_prop("engine") == Some(self.options.engine.as_str()) && proof.str_prop("scopeStamp") == Some(revision));
        let known = snapshot.str_prop("state") != Some("unsupported")
            && !matches!(snapshot.str_prop("reason"), Some("auth_changed" | "scope_unverifiable" | "login_required"));
        let proof = match (self.proof_key(), account_key) {
            (Some(proof_key), Some(account_key)) if current && known => {
                Some(Proof { revision: revision.to_owned(), account_key: account_key.to_owned(), proof_key })
            }
            _ => None,
        };
        self.last_proof.replace(proof);
    }

    /// `quota.accountProof`
    pub fn account_proof(&self, raw: &Value) -> Res<Value> {
        let request = quota_account_proof_request_schema().parse(raw)?;
        if request.str_prop("scopeId") != Some(&self.options.bot_id) {
            bail!("quota_request_invalid");
        }
        let expected = request.str_prop("expectedRevision").unwrap_or_default();
        let current_key = self.proof_key();
        let last = self.last_proof.borrow();
        let matched = last.as_ref().filter(|last| {
            last.revision == expected && current_key.is_some_and(|key| last.proof_key.len() == key.len() && hash::timing_safe_equal(&last.proof_key, &key))
        });
        quota_account_proof_reply_schema().parse(&obj! {
            "scopeId": self.options.bot_id.as_str(), "revision": expected, "accountKey" ?: matched.map(|last| last.account_key.as_str()),
        })
    }
}

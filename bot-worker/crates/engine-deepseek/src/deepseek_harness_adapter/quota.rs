//! What is left on the DeepSeek account.
use std::cell::Cell;
use std::rc::Rc;

use tb_engine_api::{Engine, QuotaOptions, QuotaResult};
use tb_engine_kit::Env;
use tb_engine_kit::account_quota::{QUOTA_TTL_MS, quota_read_reason, unavailable_quota};
use tb_engine_kit::deepseek_account_quota::parse_deepseek_account_balance;
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, AbortSignal, Promise, Res, Value, hash, json, path, time};
use tb_protocol::engine_quota::ENGINE_QUOTA_REFRESH_MS;

use super::state::wait_for_operation_or_abort;
use super::{Adapter, resolved};
use crate::clock::now_ms;
use crate::deepseek_harness_host::SharedHome;
use crate::disk::{Stamp, open_to_read};

const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Which account a reading belongs to, without telling what it is.
struct Scope {
    revision: String,
    has_api_key: bool,
}

/// One reading that the adapter can stop.
struct Reading<'a> {
    adapter: &'a Adapter,
    abort: AbortController,
    timed_out: Rc<Cell<bool>>,
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        let signal = self.abort.signal();
        self.adapter.quota_aborts.borrow_mut().retain(|abort| !abort.signal().same(&signal));
    }
}

fn unavailable(reason: &'static str) -> Value {
    unavailable_quota(Engine::Deepseek, reason, now_ms(), "unknown")
}

fn is_timeout_abort(signal: Option<&AbortSignal>) -> bool {
    signal.and_then(AbortSignal::reason).is_some_and(|reason| reason.name() == "TimeoutError")
}

fn result(revision: String, snapshot: Value) -> QuotaResult {
    QuotaResult { revision, snapshot, proof: None }
}

/// The text of a file that takes part in the revision, or what is wrong with it.
fn read_bounded(file: &str) -> String {
    use std::io::Read;
    let read = || -> std::io::Result<String> {
        let mut file = open_to_read(file)?;
        let before = Stamp::of(&file)?;
        if !before.is_file || before.size > MAX_FILE_BYTES {
            return Ok("unreadable".to_owned());
        }
        let mut bytes = Vec::with_capacity(before.size as usize + 1);
        (&mut file).take(before.size + 1).read_to_end(&mut bytes)?;
        let after = Stamp::of(&file)?;
        if bytes.len() as u64 != before.size || after != before {
            return Ok(format!("changed:{}:{}:{}", after.size, after.mtime_ms, after.ctime_ms));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    read().unwrap_or_else(|error| if error.kind() == std::io::ErrorKind::NotFound { String::new() } else { "unreadable".to_owned() })
}

impl Adapter {
    async fn capture_quota_scope(&self) -> Scope {
        let env = self.options.child_env.clone().unwrap_or_else(Env::current);
        let named = |name: &str| env.get(name).filter(|value| !value.is_empty());
        let dsh_home = match &self.options.shared_home {
            Some(SharedHome::Resolve(find)) => find().await.ok(),
            Some(SharedHome::At(home)) => Some(home.clone()),
            None => Some(named("DSH_HOME").map(resolved).unwrap_or_else(|| {
                let home = named("HOME").or_else(|| named("USERPROFILE")).map_or_else(path::home, str::to_owned);
                path::join(&[&home, ".dsh"])
            })),
        };
        let has_api_key = named("DEEPSEEK_API_KEY").is_some();
        let config = self.options.config_path.clone();
        let place = dsh_home.clone();
        // Another thread reads: a home can be on a slow disk.
        let read = tokio::task::spawn_blocking(move || {
            let inside = |name| place.as_ref().map(|home| read_bounded(&path::join(&[home, name])));
            let configured = config.filter(|config| !config.is_empty()).map(|config| read_bounded(&config)).unwrap_or_default();
            (inside(".credentials.yaml"), inside("settings.yaml"), inside("cordis.patch.yml"), configured)
        });
        let read = read.await.ok();
        let mut relevant: Vec<_> = env.iter().filter(|(name, _)| name.starts_with("DEEPSEEK_") || name.starts_with("DSH_")).collect();
        relevant.sort_unstable();
        let content = stringify(&(dsh_home, read, relevant, self.quota_host_generation.get()));
        Scope { revision: hash::hmac_sha256_hex(&self.quota_proof_key, content), has_api_key }
    }

    fn store_quota(&self, revision: String, snapshot: Value) -> QuotaResult {
        if self.destroyed.get() {
            drop(self.cached_quota.take());
            return result(revision, unavailable("cancelled"));
        }
        // Never cache `capability.mode === "unsupported"` under a static scope so a subsequent
        // DeepSeek Platform sign-in (even when credentials live outside `.credentials.yaml`)
        // can still be refreshed without restarting the Bot.
        if snapshot.prop("capability").and_then(|capability| capability.str_prop("mode")) == Some("unsupported") {
            drop(self.cached_quota.take());
            return result(revision, snapshot);
        }
        let failed = matches!(snapshot.str_prop("state"), Some("unavailable" | "offline"));
        let known = self.cached_quota.take().filter(|(known, _)| *known == revision).map(|(_, known)| known);
        let snapshot = match known {
            Some(Value::Object(mut known)) if failed && known.get("observedAt").is_some_and(ValueExt::truthy) => {
                known.insert("state".to_owned(), "stale".into());
                for key in ["reason", "lastAttemptAt"] {
                    match snapshot.prop(key) {
                        Some(value) => drop(known.insert(key.to_owned(), value.clone())),
                        None => drop(known.shift_remove(key)),
                    }
                }
                Value::Object(known)
            }
            _ => snapshot,
        };
        self.cached_quota.replace(Some((revision.clone(), snapshot.clone())));
        result(revision, snapshot)
    }

    /// Forgets the reading and says why there is none.
    fn drop_quota(&self, revision: String, reason: &'static str) -> QuotaResult {
        drop(self.cached_quota.take());
        result(revision, unavailable(reason))
    }

    /// Whether the engine has a DeepSeek API key, wherever it keeps it. It only tells that there is one.
    async fn knows_api_key(&self, signal: &AbortSignal) -> bool {
        let (gateway, own_signal) = (self.gateway().clone(), signal.clone());
        let request = json!({ "refs": ["DEEPSEEK_API_KEY"] });
        let asked = Promise::start(async move { gateway.request("credentials.describe", request, Some(&own_signal)).await });
        let known = wait_for_operation_or_abort(asked, signal).await.unwrap_or_default();
        known.prop("DEEPSEEK_API_KEY").and_then(|key| key.prop("configured")) == Some(&Value::Bool(true))
    }

    /// Query DeepSeek Platform recharge and bonus wallet balances via the existing private `dsh web`
    /// service (`account.getBalance`). Never reads credentials directly or sends model messages.
    pub(super) async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        let Scope { revision, .. } = self.capture_quota_scope().await;
        let signal = options.signal.as_ref();
        if self.destroyed.get() {
            return Ok(result(revision, unavailable("cancelled")));
        }
        if tb_engine_api::is_aborted(signal) {
            return Ok(if is_timeout_abort(signal) { self.store_quota(revision, unavailable("timeout")) } else { result(revision, unavailable("cancelled")) });
        }
        if options.expected_revision.as_ref().is_some_and(|expected| !expected.is_empty() && *expected != revision) {
            return Ok(self.drop_quota(revision, "auth_changed"));
        }
        if !options.refresh {
            let cached = self.cached_quota.borrow().clone().filter(|(known, _)| *known == revision);
            let Some((_, mut snapshot)) = cached else { return Ok(self.drop_quota(revision, "not_loaded")) };
            let observed_at = snapshot.str_prop("observedAt").and_then(time::parse);
            if snapshot.str_prop("state") == Some("ready") && observed_at.is_some_and(|at| now_ms() - at >= QUOTA_TTL_MS) {
                snapshot["state"] = "stale".into();
            }
            return Ok(result(revision, snapshot));
        }

        let _operation = self.use_harness();
        let limit = options.timeout_ms.unwrap_or(ENGINE_QUOTA_REFRESH_MS).clamp(1, ENGINE_QUOTA_REFRESH_MS);
        let reading = Reading { adapter: self, abort: AbortController::new(), timed_out: Rc::default() };
        self.quota_aborts.borrow_mut().push(reading.abort.clone());
        let _listener = signal.map(|signal| {
            let (abort, timed_out, caller) = (reading.abort.clone(), reading.timed_out.clone(), signal.clone());
            signal.on_abort(move |_| {
                if is_timeout_abort(Some(&caller)) {
                    timed_out.set(true);
                }
                abort.abort();
            })
        });
        let (abort, timed_out) = (reading.abort.clone(), reading.timed_out.clone());
        let _timer = tb_js::timer::set_timeout(limit, move || {
            timed_out.set(true);
            abort.abort();
        });
        let error = match self.refresh_quota(&revision, &reading).await {
            Ok(read) => return Ok(read),
            Err(error) => error,
        };
        if self.destroyed.get() {
            return Ok(result(revision, unavailable("cancelled")));
        }
        let after = self.capture_quota_scope().await;
        if after.revision != revision {
            return Ok(self.drop_quota(after.revision, "auth_changed"));
        }
        if reading.timed_out.get() || is_timeout_abort(signal) {
            return Ok(self.store_quota(revision, unavailable("timeout")));
        }
        if reading.abort.signal().is_aborted() || tb_engine_api::is_aborted(signal) {
            return Ok(result(revision, unavailable("cancelled")));
        }
        Ok(self.store_quota(revision, unavailable(quota_read_reason(&error).unwrap_or("native_error"))))
    }

    async fn refresh_quota(&self, revision: &str, reading: &Reading<'_>) -> Res<QuotaResult> {
        let signal = reading.abort.signal();
        // Why the reading is over before it has an answer.
        let ended = || {
            if self.destroyed.get() || signal.is_aborted() && !reading.timed_out.get() {
                Some(result(revision.to_owned(), unavailable("cancelled")))
            } else {
                signal.is_aborted().then(|| self.store_quota(revision.to_owned(), unavailable("timeout")))
            }
        };
        self.ensure_operational(Some(&signal)).await?;
        if let Some(ended) = ended() {
            return Ok(ended);
        }
        let before = self.capture_quota_scope().await;
        if before.revision != revision {
            return Ok(self.drop_quota(before.revision, "auth_changed"));
        }
        let offset_minutes = time::parts_local(now_ms()).map_or(0, |parts| parts.offset_minutes);
        let request = json!({ "client": { "version": "1.6.0", "locale": "en", "timezoneOffsetSeconds": offset_minutes * 60 } });
        let (gateway, own_signal) = (self.gateway().clone(), signal.clone());
        let asked = Promise::start(async move { gateway.request("account.getBalance", request, Some(&own_signal)).await });
        let outcome = wait_for_operation_or_abort(asked, &signal).await?;
        // No Platform account, so no balance: the engine may still answer with an API key it keeps itself.
        let has_api_key = before.has_api_key || outcome.is_null() && self.knows_api_key(&signal).await;
        if let Some(ended) = ended() {
            return Ok(ended);
        }
        let after = self.capture_quota_scope().await;
        if after.revision != revision {
            return Ok(self.drop_quota(after.revision, "auth_changed"));
        }
        let snapshot = parse_deepseek_account_balance(Some(&outcome), now_ms(), has_api_key)?;
        Ok(self.store_quota(after.revision, snapshot))
    }
}

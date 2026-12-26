//! `usage.json`: tokens and cost of one Bot, in total and per day and month.
//! The budget limit reads it, so a damaged file is never reset to zero.
use std::cell::RefCell;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use tb_js::{JsError, Map, Promise, Res, Value, warn};

use crate::file_mutex::{FileMutexOptions, with_file_mutex};
use crate::files::{self, join};
use crate::json_store::{JsonStore, typed, validated};
use crate::schema_version::check_schema_compatibility;
use crate::usage_state_schema::usage_record_schema;

/// Counters are JavaScript numbers. Fields are in their order on disk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    /// Kept apart from `total_cost_usd`, which holds reported amounts only and
    /// is what a budget is checked against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    /// The day on which the newest list prices behind `estimated_cost_usd`
    /// were checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_rates_date: Option<String>,
    /// Each recorded request is in exactly one of these three; the rest predate
    /// them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_request_count: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_cost_request_count: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpriced_request_count: Option<f64>,
    pub total_input_tokens: f64,
    pub total_output_tokens: f64,
    pub total_cached_tokens: f64,
    pub total_cost_usd: f64,
    pub request_count: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmetered_request_count: Option<f64>,
    pub last_updated_at: String,
}

/// One day or one month.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageBucket {
    #[serde(flatten)]
    pub totals: UsageTotals,
    /// Keys a newer version may have added.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    #[serde(flatten)]
    pub totals: UsageTotals,
    /// Buckets by `YYYY-MM-DD`; read one with [`usage_bucket`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily: Option<Map<String, Value>>,
    /// Buckets by `YYYY-MM`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub fn usage_bucket(buckets: Option<&Map<String, Value>>, key: &str) -> Option<UsageBucket> {
    typed(buckets?.get(key)?.clone())
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TurnUsage {
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub cached_tokens: Option<f64>,
    pub cost_usd: Option<f64>,
    pub estimated_cost_usd: Option<f64>,
    pub estimate_rates_date: Option<&'static str>,
    /// A part of the tokens has no amount at all.
    pub unpriced: bool,
}

/// `Number(amount.toFixed(12))`
fn rounded(amount: f64) -> f64 {
    tb_js::string::to_fixed(amount, 12).parse().unwrap_or(f64::NAN)
}

impl UsageTotals {
    /// `None` is a finished turn whose engine reported no token counts.
    fn add(&mut self, turn: Option<TurnUsage>, timestamp: &str) {
        match turn {
            Some(turn) => {
                self.total_input_tokens += turn.input_tokens;
                self.total_output_tokens += turn.output_tokens;
                self.total_cached_tokens += turn.cached_tokens.unwrap_or(0.0);
                self.total_cost_usd = rounded(self.total_cost_usd + turn.cost_usd.unwrap_or(0.0));
                if let Some(estimate) = turn.estimated_cost_usd {
                    self.estimated_cost_usd = Some(rounded(self.estimated_cost_usd.unwrap_or(0.0) + estimate));
                    if let Some(date) = turn.estimate_rates_date.filter(|date| *date > self.estimate_rates_date.as_deref().unwrap_or_default()) {
                        self.estimate_rates_date = Some(date.to_owned());
                    }
                }
                let incomplete = turn.unpriced || (turn.cost_usd.is_none() && turn.estimated_cost_usd.is_none());
                let count = match () {
                    () if incomplete => &mut self.unpriced_request_count,
                    () if turn.estimated_cost_usd.is_some() => &mut self.estimated_request_count,
                    () => &mut self.reported_cost_request_count,
                };
                *count = Some(count.unwrap_or(0.0) + 1.0);
                self.request_count += 1.0;
            }
            None => self.unmetered_request_count = Some(self.unmetered_request_count.unwrap_or(0.0) + 1.0),
        }
        self.last_updated_at = timestamp.to_owned();
    }
}

fn add_to_bucket(buckets: &mut Option<Map<String, Value>>, key: &str, turn: Option<TurnUsage>, timestamp: &str) -> Res {
    let mut bucket = usage_bucket(buckets.as_ref(), key).unwrap_or_default();
    bucket.totals.add(turn, timestamp);
    buckets.get_or_insert_default().insert(key.to_owned(), serde_json::to_value(bucket)?);
    Ok(())
}

const INVALID: &str = "invalid usage state";

fn parse_usage_record(value: Value) -> Res<UsageRecord> {
    if let Some(raw) = value.get("schemaVersion") {
        let version = raw.as_f64().filter(|v| v.fract() == 0.0 && *v >= 0.0).ok_or_else(|| JsError::new(INVALID))?;
        check_schema_compatibility(Some(version)).map_err(JsError::new)?;
    }
    validated(usage_record_schema, INVALID)(value)
}

/// Test for it with `error.is("UsageStateCorruptError")`.
fn corrupt_error(file_path: &str, cause: JsError) -> JsError {
    JsError::class(&["UsageStateCorruptError"], format!("Usage state is corrupt and no valid last-good backup is available: {file_path}")).with_cause(cause)
}

/// Corrupt content can be recovered from; a failed read must be tried again.
fn is_repairable(error: &JsError) -> bool {
    error.is("SyntaxError") || error.message() == INVALID
}

thread_local!(static PENDING_WRITES: RefCell<HashMap<String, Promise<()>>> = RefCell::default());

#[derive(Clone)]
pub struct UsageStore {
    store: JsonStore<UsageRecord>,
    backup: JsonStore<UsageRecord>,
}

impl UsageStore {
    pub fn new(state_dir: &str) -> Self {
        Self {
            store: JsonStore::new(join(state_dir, "usage.json"), parse_usage_record),
            backup: JsonStore::new(join(state_dir, "usage.last-good.json"), parse_usage_record),
        }
    }

    pub async fn load(&self) -> Res<UsageRecord> {
        let store = self.clone();
        with_file_mutex(self.store.file_path(), move || async move { store.load_unlocked().await }, FileMutexOptions::default()).await
    }

    async fn load_unlocked(&self) -> Res<UsageRecord> {
        // JsonStore::read(default) cannot distinguish a lost primary from first use.
        async fn snapshot(path: &str) -> Res<UsageRecord> {
            parse_usage_record(tb_js::json::parse(&files::read_text(path).await?)?)
        }
        let path = self.store.file_path();
        let missing = match snapshot(path).await {
            Ok(primary) => return Ok(primary),
            Err(error) if tb_js::fs::is_missing(&error) => true,
            Err(error) if is_repairable(&error) => false,
            Err(error) => return Err(error),
        };
        let recovered = match snapshot(self.backup.file_path()).await {
            Ok(backup) => backup,
            Err(error) if tb_js::fs::is_missing(&error) => {
                if missing {
                    // A crash may leave only a quarantine or an unfinished replacement.
                    let names = tb_js::fs::names(tb_js::path::dirname(path)).await?;
                    let evidence = names.iter().any(|name| {
                        matches!(name.as_str(), "usage.json" | "usage.last-good.json")
                            || (name.starts_with("usage.json.") || name.starts_with("usage.last-good.json."))
                                && (name.ends_with(".bak") || name.ends_with(".tmp"))
                    });
                    if !evidence {
                        return Ok(UsageRecord::default());
                    }
                }
                return Err(corrupt_error(path, error));
            }
            Err(error) if is_repairable(&error) => return Err(corrupt_error(path, error)),
            Err(error) => return Err(error),
        };
        warn!("Restoring the last-good usage snapshot: {path}");
        if !missing {
            self.store.quarantine_current_file("corrupt").await?;
        }
        self.store.write(&recovered).await?;
        Ok(recovered)
    }

    /// Adds a turn now.
    pub fn record(&self, turn: TurnUsage) -> Promise<()> {
        self.record_at(turn, tb_js::time::now_ms())
    }

    pub fn record_at(&self, turn: TurnUsage, now_ms: i64) -> Promise<()> {
        let counts = [turn.input_tokens, turn.output_tokens, turn.cached_tokens.unwrap_or(0.0)];
        let costs = [turn.cost_usd, turn.estimated_cost_usd];
        if !counts.iter().all(|n| *n >= 0.0 && *n <= ((1_u64 << 53) - 1) as f64 && n.fract() == 0.0)
            || !costs.into_iter().flatten().all(|n| n.is_finite() && n >= 0.0)
        {
            return Promise::rejected(JsError::new(INVALID));
        }
        if counts == [0.0; 3] && costs == [None; 2] && !turn.unpriced {
            return self.record_unmetered_at(now_ms);
        }
        self.add(Some(turn), now_ms)
    }

    /// Counts a finished turn whose engine reported no token counts.
    pub fn record_unmetered(&self) -> Promise<()> {
        self.record_unmetered_at(tb_js::time::now_ms())
    }

    pub fn record_unmetered_at(&self, now_ms: i64) -> Promise<()> {
        self.add(None, now_ms)
    }

    fn add(&self, turn: Option<TurnUsage>, now_ms: i64) -> Promise<()> {
        let store = self.clone();
        let task = move || async move {
            let mut current = store.load_unlocked().await?;
            let timestamp = tb_js::time::iso(now_ms);
            current.totals.add(turn, &timestamp);
            add_to_bucket(&mut current.daily, &timestamp[..10], turn, &timestamp)?;
            add_to_bucket(&mut current.monthly, &timestamp[..7], turn, &timestamp)?;
            let validated = parse_usage_record(serde_json::to_value(current)?)?;
            store.store.write(&validated).await?;
            store.backup.write(&validated).await
        };
        let path = self.store.file_path().to_owned();
        enqueue(path.clone(), async move { with_file_mutex(&path, task, FileMutexOptions::default()).await })
    }
}

/// Writes to one ledger run in call order across all stores of this process.
fn enqueue(path: String, work: impl Future<Output = Res> + 'static) -> Promise<()> {
    let previous = PENDING_WRITES.with_borrow(|pending| pending.get(&path).cloned());
    let run = Promise::start(async move {
        if let Some(previous) = previous {
            let _ = previous.await;
        }
        work.await
    });
    PENDING_WRITES.with_borrow_mut(|pending| pending.insert(path.clone(), run.clone()));
    let tail = run.clone();
    Promise::start(async move {
        let result = run.await;
        // A finished Bot must not retain its state directory forever. Only retire
        // our own tail: another instance may already have appended a new write.
        PENDING_WRITES.with_borrow_mut(|pending| {
            if pending.get(&path).is_some_and(|current| current.same(&tail)) {
                pending.remove(&path);
            }
        });
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::Op;
    use crate::testing::{Gate, list, local, sleep, temp};
    use tb_js::json;

    fn turn(input: f64, output: f64, cost: Option<f64>) -> TurnUsage {
        TurnUsage { input_tokens: input, output_tokens: output, cost_usd: cost, ..TurnUsage::default() }
    }
    fn pending(path: &str) -> Option<Promise<()>> {
        PENDING_WRITES.with_borrow(|pending| pending.get(path).cloned())
    }

    #[test]
    fn retires_settled_queues_without_dropping_later_writes() {
        local(async {
            let root = temp("usage-queue");
            let path = root.join("usage.json");
            let store = UsageStore::new(root.path());
            let first = store.record(turn(1.0, 2.0, None));
            let second = UsageStore::new(root.path()).record_unmetered();
            let last = pending(&path).unwrap();
            first.await.unwrap();
            assert!(pending(&path).unwrap().same(&last));
            second.await.unwrap();
            assert!(pending(&path).is_none());
            assert_eq!(store.record(turn(f64::NAN, 1.0, None)).await.unwrap_err().message(), "invalid usage state");
            assert!(pending(&path).is_none());
            UsageStore::new(root.path()).record(turn(3.0, 4.0, None)).await.unwrap();
            assert!(pending(&path).is_none());
            let totals = store.load().await.unwrap().totals;
            assert_eq!(
                (totals.total_input_tokens, totals.total_output_tokens, totals.request_count, totals.unmetered_request_count),
                (4.0, 6.0, 2.0, Some(1.0))
            );
        });
    }

    #[test]
    fn rejects_invalid_measurements_without_changing_any_bucket() {
        local(async {
            let root = temp("usage-deltas");
            let store = UsageStore::new(root.path());
            let good = TurnUsage { cached_tokens: Some(10.0), estimated_cost_usd: Some(10.0), ..turn(10.0, 10.0, Some(10.0)) };
            store.record(good).await.unwrap();
            let before = store.load().await.unwrap();
            for value in [-5.0, f64::NAN, f64::INFINITY] {
                for bad in [
                    TurnUsage { input_tokens: value, ..good },
                    TurnUsage { output_tokens: value, ..good },
                    TurnUsage { cached_tokens: Some(value), ..good },
                    TurnUsage { cost_usd: Some(value), ..good },
                    TurnUsage { estimated_cost_usd: Some(value), ..good },
                ] {
                    assert!(store.record(bad).await.is_err());
                }
            }
            assert_eq!(store.load().await.unwrap(), before);
            store.record(turn(0.0, 0.0, None)).await.unwrap();
            store.record(turn(0.0, 0.0, Some(0.0))).await.unwrap();
            let totals = store.load().await.unwrap().totals;
            assert_eq!((totals.unpriced_request_count, totals.unmetered_request_count, totals.reported_cost_request_count), (None, Some(1.0), Some(1.0)));
        });
    }

    #[test]
    fn defaults_and_fails_closed_without_a_backup() {
        local(async {
            let root = temp("usage-closed");
            let store = UsageStore::new(root.path());
            assert_eq!(store.load().await.unwrap(), UsageRecord::default());
            for text in [
                "null\n",
                r#"{"totalInputTokens":11.5,"totalOutputTokens":7,"totalCachedTokens":2,"totalCostUsd":0.25,"requestCount":1,"lastUpdatedAt":"2026-04-17T00:00:00.000Z"}"#,
            ] {
                std::fs::write(root.join("usage.json"), text).unwrap();
                for _ in 0..2 {
                    let error = store.load().await.unwrap_err();
                    assert!(
                        error.is("UsageStateCorruptError")
                            && error.message().starts_with("Usage state is corrupt")
                            && error.cause().unwrap().has_code("ENOENT")
                    );
                }
                assert!(list(root.path()).contains(&"usage.json".to_owned()));
            }
        });
    }

    #[test]
    fn missing_primary_preserves_cost_and_buckets() {
        local(async {
            let root = temp("usage-missing");
            let store = UsageStore::new(root.path());
            let main = root.join("usage.json");
            let backup = root.join("usage.last-good.json");
            let first = TurnUsage { cached_tokens: Some(3.0), ..turn(8.0, 2.0, Some(12.0)) };
            store.record_at(first, tb_js::time::parse("2026-11-30T23:59:59Z").unwrap()).await.unwrap();
            std::fs::remove_file(&main).unwrap();
            assert_eq!(store.load().await.unwrap().totals.total_cost_usd, 12.0);
            assert_eq!(std::fs::read(&main).unwrap(), std::fs::read(&backup).unwrap());
            std::fs::remove_file(&main).unwrap();
            store.record_at(turn(1.0, 1.0, Some(0.25)), tb_js::time::parse("2026-12-01T00:00:01Z").unwrap()).await.unwrap();
            let saved = UsageStore::new(root.path()).load().await.unwrap();
            assert_eq!((saved.totals.total_cost_usd, saved.totals.total_cached_tokens, saved.totals.request_count), (12.25, 3.0, 2.0));
            for (day, cost) in [("2026-11-30", 12.0), ("2026-12-01", 0.25)] {
                assert_eq!(usage_bucket(saved.daily.as_ref(), day).unwrap().totals.request_count, 1.0);
                assert_eq!(usage_bucket(saved.monthly.as_ref(), &day[..7]).unwrap().totals.total_cost_usd, cost);
            }
            assert_eq!(std::fs::read(main).unwrap(), std::fs::read(backup).unwrap());
        });
    }

    #[test]
    fn missing_or_corrupt_primary_requires_a_compatible_snapshot_when_history_exists() {
        local(async {
            let root = temp("usage-evidence");
            let store = UsageStore::new(root.path());
            let main = root.join("usage.json");
            let backup = root.join("usage.last-good.json");
            let mut future = serde_json::to_value(UsageRecord::default()).unwrap();
            future["schemaVersion"] = json!(999);
            for data in ["{", "{}", &future.to_string()] {
                std::fs::write(&backup, data).unwrap();
                assert!(store.load().await.is_err());
                std::fs::write(&main, "{").unwrap();
                assert!(store.record_unmetered().await.is_err());
                assert_eq!(std::fs::read_to_string(&main).unwrap(), "{");
                assert_eq!(std::fs::read_to_string(&backup).unwrap(), data);
                std::fs::remove_file(&main).unwrap();
            }
            std::fs::remove_file(backup).unwrap();
            std::fs::write(root.join("usage.json.corrupt.test.bak"), "{").unwrap();
            assert!(store.record_unmetered().await.unwrap_err().is("UsageStateCorruptError"));
            assert!(!std::path::Path::new(&main).exists());
        });
    }

    #[test]
    fn retries_interrupted_restore_and_preserves_a_newer_primary() {
        use crate::files::faults;
        local(async {
            let root = temp("usage-interrupted");
            let store = UsageStore::new(root.path());
            store.record(turn(2.0, 1.0, Some(12.0))).await.unwrap();
            let main = root.join("usage.json");
            let backup = std::fs::read_to_string(root.join("usage.last-good.json")).unwrap();
            std::fs::write(&main, "{").unwrap();
            let hook = faults::install(|op, path| match op {
                Op::Write if tb_js::path::basename(path).starts_with("usage.json.") && path.ends_with(".tmp") => {
                    faults::fail(JsError::new("disk full").with_code("ENOSPC"))
                }
                _ => None,
            });
            assert!(store.load().await.unwrap_err().has_code("ENOSPC"));
            drop(hook);
            assert!(!std::path::Path::new(&main).exists());
            assert_eq!(UsageStore::new(root.path()).load().await.unwrap().totals.total_cost_usd, 12.0);
            let mut newer = tb_js::json::parse(&backup).unwrap();
            newer["schemaVersion"] = json!(999);
            std::fs::write(&main, newer.to_string()).unwrap();
            assert!(store.record_unmetered().await.unwrap_err().message().contains("newer"));
            assert_eq!(std::fs::read_to_string(main).unwrap(), newer.to_string());
            assert_eq!(std::fs::read_to_string(root.join("usage.last-good.json")).unwrap(), backup);
        });
    }

    #[test]
    fn invalid_schema_versions_restore_the_last_good_record() {
        local(async {
            let root = temp("usage-version");
            let store = UsageStore::new(root.path());
            store.record(turn(3.0, 4.0, Some(0.25))).await.unwrap();
            let main = root.join("usage.json");
            let backup = std::fs::read(root.join("usage.last-good.json")).unwrap();
            let mut value: Value = serde_json::from_slice(&backup).unwrap();
            for version in [json!(null), json!("2"), json!(false), json!(-1), json!(1.5)] {
                value["schemaVersion"] = version;
                assert_eq!(parse_usage_record(value.clone()).unwrap_err().message(), INVALID);
                std::fs::write(&main, value.to_string()).unwrap();
                assert_eq!(store.load().await.unwrap().totals.total_cost_usd, 0.25);
                assert_eq!(std::fs::read(&main).unwrap(), backup);
            }
        });
    }

    #[test]
    fn restores_a_corrupt_ledger_from_the_last_good_snapshot() {
        local(async {
            let root = temp("usage-restore");
            let store = UsageStore::new(root.path());
            store.record(turn(10.0, 2.0, Some(0.25))).await.unwrap();
            std::fs::write(root.join("usage.json"), "{bad json\n").unwrap();
            let totals = store.load().await.unwrap().totals;
            assert_eq!((totals.total_input_tokens, totals.total_output_tokens, totals.total_cost_usd, totals.request_count), (10.0, 2.0, 0.25, 1.0));
            assert!(list(root.path()).iter().any(|name| name.starts_with("usage.json.corrupt.") && name.ends_with(".bak")));
        });
    }

    #[test]
    fn keeps_usage_recorded_during_corruption_recovery() {
        local(async {
            let root = temp("usage-race");
            let store = UsageStore::new(root.path());
            store.record(turn(10.0, 1.0, Some(0.1))).await.unwrap();
            std::fs::write(root.join("usage.json"), "{broken").unwrap();
            let path = root.join("usage.json");
            let gate = Gate::new(Op::Rename, move |from| from == path);
            let load = Promise::start({
                let store = store.clone();
                async move { store.load().await }
            });
            gate.reached().await;
            let record = store.record(turn(5.0, 1.0, Some(0.05)));
            sleep(50).await;
            gate.open();
            load.await.unwrap();
            record.await.unwrap();
            let totals = store.load().await.unwrap().totals;
            assert_eq!((totals.total_input_tokens, totals.request_count, totals.total_cost_usd), (15.0, 2.0, 0.15));
        });
    }

    #[test]
    fn serializes_separate_instances_and_survives_invalid_turns() {
        local(async {
            let root = temp("usage-many");
            let (a, b) = (UsageStore::new(root.path()), UsageStore::new(root.path()));
            let writes = [a.record(turn(10.0, 1.0, Some(0.1))), b.record(turn(20.0, 2.0, Some(0.2))), a.record(turn(30.0, 3.0, Some(0.3)))];
            for write in writes {
                write.await.unwrap();
            }
            a.record(turn(f64::NAN, 1.0, Some(0.1))).await.unwrap_err();
            let totals = a.load().await.unwrap().totals;
            assert_eq!((totals.total_input_tokens, totals.total_output_tokens, totals.request_count, totals.total_cost_usd), (60.0, 6.0, 3.0, 0.6));
        });
    }

    #[test]
    fn records_buckets_and_keeps_unknown_fields() {
        local(async {
            let root = temp("usage-buckets");
            let store = UsageStore::new(root.path());
            let at = |text| tb_js::time::parse(text).unwrap();
            let cached = |input, output, cached, cost| TurnUsage {
                input_tokens: input,
                output_tokens: output,
                cached_tokens: Some(cached),
                cost_usd: Some(cost),
                ..TurnUsage::default()
            };
            store.record_at(cached(100.0, 40.0, 20.0, 0.01), at("2026-04-29T10:00:00.000Z")).await.unwrap();
            store.record_at(cached(50.0, 10.0, 5.0, 0.02), at("2026-05-01T00:00:00.000Z")).await.unwrap();
            store.record_unmetered_at(at("2026-05-26T08:00:00.000Z")).await.unwrap();
            let record = store.load().await.unwrap();
            assert_eq!(record.daily.as_ref().unwrap().keys().collect::<Vec<_>>(), ["2026-04-29", "2026-05-01", "2026-05-26"]);
            let april = usage_bucket(record.monthly.as_ref(), "2026-04").unwrap().totals;
            assert_eq!((april.total_input_tokens, april.total_cached_tokens, april.total_cost_usd, april.request_count), (100.0, 20.0, 0.01, 1.0));
            let quiet = usage_bucket(record.daily.as_ref(), "2026-05-26").unwrap().totals;
            assert_eq!((quiet.request_count, quiet.unmetered_request_count), (0.0, Some(1.0)));
            // A newer version's fields survive another write of ours.
            let path = root.join("usage.json");
            let mut stored = tb_js::json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            stored["future"] = json!({ "a": 1 });
            stored["monthly"]["2026-05"]["note"] = json!("x");
            std::fs::write(&path, stored.to_string()).unwrap();
            store.record_at(turn(1.0, 1.0, None), at("2026-05-27T08:00:00.000Z")).await.unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(text, std::fs::read_to_string(root.join("usage.last-good.json")).unwrap());
            let stored = tb_js::json::parse(&text).unwrap();
            assert_eq!((&stored["future"], &stored["monthly"]["2026-05"]["note"]), (&json!({ "a": 1 }), &json!("x")));
        });
    }
}

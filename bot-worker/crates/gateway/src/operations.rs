//! `src/gateway/operations.ts`
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{Bridge, ServiceRuntime};
use tb_engine_api::Effort;
use tb_engine_kit::secret_redaction::redact_secrets;
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::string::{head16, locale_compare};
use tb_js::{Res, Value, bail, json, obj, path, re, time};
use tb_protocol::index::json_schema;
use tb_state::session_store::SessionStore;

use tb_config::instance_config::load_instance_config;

/// What the supervisor that owns this process can do with it.
#[async_trait(?Send)]
pub trait GatewayMaintenance {
    async fn restart_when_idle(&self) -> Res<Value>;
    async fn status(&self) -> Res<Value>;
}

/// The reports of `src/runtime/bot-capabilities.ts` and `bot-dashboard.ts`.
#[derive(Clone)]
pub struct OperationReports {
    /// `readBotCapabilities(stateDir)`
    pub capabilities: Rc<dyn Fn() -> LocalFuture<'static, Res<Value>>>,
    /// `readBotDashboard(stateDir, live)`
    pub dashboard: Rc<dyn Fn(Value) -> LocalFuture<'static, Res<Value>>>,
    /// `readDashboardUsage(stateDir)`: `null` or an object with `total` and
    /// `source`.
    pub usage: Rc<dyn Fn() -> LocalFuture<'static, Res<Value>>>,
}

#[derive(Clone)]
pub struct GatewayOperations {
    bridge: Bridge,
    runtime: ServiceRuntime,
    state_dir: String,
    reports: OperationReports,
    maintenance: Option<Rc<dyn GatewayMaintenance>>,
}

fn clean(text: &str) -> String {
    head16(&redact_secrets(&re!(r"[\x00-\x1f\x7f-\x9f]", "").replace_all(text, " ")), 200).to_owned()
}

impl GatewayOperations {
    pub fn new(bridge: Bridge, runtime: ServiceRuntime, state_dir: &str, reports: OperationReports, maintenance: Option<Rc<dyn GatewayMaintenance>>) -> Self {
        // The clock of `uptimeSeconds` runs at the latest from here.
        time::monotonic_ms();
        Self { bridge, runtime, state_dir: state_dir.to_owned(), reports, maintenance }
    }

    pub async fn call(&self, method: &str) -> Res<Value> {
        match method {
            "capabilities" => json_schema().parse(&(self.reports.capabilities)().await?),
            "dashboard" => json_schema().parse(&(self.reports.dashboard)(self.live()).await?),
            "sessions" => self.sessions().await,
            "status" => self.status().await,
            "service.status" => match &self.maintenance {
                Some(maintenance) => maintenance.status().await,
                None => Ok(json!({
                    "running": true,
                    "managed": false,
                    "pid": std::process::id(),
                    "text": "Connected Gateway; lifecycle is owned by its supervisor.",
                })),
            },
            "restart" => match &self.maintenance {
                Some(maintenance) => maintenance.restart_when_idle().await,
                None => bail!("gateway_restart_requires_owning_supervisor"),
            },
            _ => bail!("unknown_gateway_operation"),
        }
    }

    fn live(&self) -> Value {
        let runtime = &self.runtime;
        let runs = runtime.active_runs.entries();
        let active: Vec<Value> = runs
            .iter()
            .map(|(conversation, run)| {
                let started_at = run.started_at.get().filter(|at| *at != 0).map(time::iso);
                json!({ "conversation": clean(conversation), "startedAt": started_at })
            })
            .collect();
        json!({
            "sampledAt": time::now_iso(),
            "activeCount": runs.len(),
            "active": active,
            "queued": runtime.queue_cards.len(),
            "approvals": runtime.pending_approvals.len(),
            "batches": runtime.pending_batches.len(),
            "choices": runtime.choice_cards.values().iter().filter(|card| !card.resolved.get()).count(),
            "schedulerAvailable": runtime.scheduler().is_some(),
        })
    }

    async fn sessions(&self) -> Res<Value> {
        let mut records = SessionStore::new(&path::join(&[&self.state_dir, "session.json"])).load().await?.chats;
        let external = self.bridge.list_external_sessions(None, Some(100)).await.unwrap_or_default();
        let titles: HashMap<String, Option<String>> = external.into_iter().map(|session| (session.session_id, session.title)).collect();
        records.sort_by(|a, b| locale_compare(&b.updated_at, &a.updated_at));
        let mut seen = HashSet::new();
        records.retain(|record| seen.insert(record.codex_session_id.clone()));
        let entry = |record: &tb_state::session_store::SessionRecord| {
            let id = &record.codex_session_id;
            let named = titles.get(id).and_then(Option::as_deref).filter(|title| !title.is_empty());
            let key = record.conversation_key.as_deref().filter(|key| !key.is_empty());
            json!({ "id": id, "title": clean(named.or(key).unwrap_or(id)), "updatedAt": record.updated_at, "status": record.status })
        };
        Ok(records.iter().take(100).map(entry).collect())
    }

    async fn status(&self) -> Res<Value> {
        let config = load_instance_config(&self.state_dir).await;
        let usage = (self.reports.usage)().await?;
        let runtime = &self.runtime;
        json_schema().parse(&obj! {
            "engine": config.engine,
            "model": config.model.unwrap_or_default(),
            "effort": config.effort.map_or("", Effort::as_str),
            "activeTurns": runtime.active_runs.len(),
            "queued": runtime.queue_cards.len(),
            "approvals": runtime.pending_approvals.len(),
            "uptimeSeconds": (time::monotonic_ms() / 1000.0).floor() as i64,
            "memoryBytes": resident_bytes(),
            "usage": usage.prop("total").cloned().unwrap_or_default(),
            "usageSource": usage.prop("source").cloned().unwrap_or_default(),
        })
    }
}

/// `process.memoryUsage().rss`; 0 where the system does not say.
#[cfg(target_os = "macos")]
fn resident_bytes() -> u64 {
    // SAFETY: `info` is a plain C struct of the size given to the call, which
    // writes at most that many bytes.
    unsafe {
        let mut info: libc::proc_taskinfo = std::mem::zeroed();
        let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
        let written = libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size);
        if written == size { info.pti_resident_size } else { 0 }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn resident_bytes() -> u64 {
    // Not a disk: the kernel writes this line when it is read.
    let pages = std::fs::read_to_string("/proc/self/statm").ok().and_then(|line| line.split(' ').nth(1)?.parse::<u64>().ok());
    // SAFETY: `sysconf` only returns a number.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    pages.unwrap_or(0) * u64::try_from(page).unwrap_or(0)
}

#[cfg(windows)]
fn resident_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: `counters` is a plain C struct of the size given to the call; the
    // handle of the current process needs no closing.
    unsafe {
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        counters.cb = size;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, size) != 0 { counters.WorkingSetSize as u64 } else { 0 }
    }
}

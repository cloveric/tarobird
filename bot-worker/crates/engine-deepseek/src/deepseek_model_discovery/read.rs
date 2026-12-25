//! One read: a child on a private home, its answer, and the end of both.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_config::deepseek_config_source::{DEEPSEEK_DESKTOP_SOURCE_ERROR, DeepSeekConfigSource, deep_seek_desktop_source_error};
use tb_config::deepseek_models::{DeepSeekModelCatalog, parse_deep_seek_model_catalog};
use tb_engine_kit::{ChildProcess, Env, SpawnOptions, Stdio, spawn_engine};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortController, Deferred, JsError, Promise, Res, fs, path};

use super::home::{persistent_read, temporary_read};
use super::{now, timed_out, unavailable};
use crate::deepseek_harness_host::{stop_child, wait_for_startup_url};
use crate::deepseek_harness_protocol::{DeepSeekHarnessProtocolClient, ProtocolOptions};
use crate::deepseek_parent_guard::deepseek_parent_guard_environment;

pub(super) struct CatalogRead {
    pub executable: String,
    pub shared_home: String,
    pub source: DeepSeekConfigSource,
    pub env: Env,
    pub cwd: Option<String>,
    pub preparation_deadline: i64,
    pub catalog_home: Option<String>,
    pub query_budget: Option<u64>,
}

/// A read under way, as its preparation sees it.
pub(super) struct Reading {
    pub read: CatalogRead,
    pub abort: AbortController,
    child: RefCell<Option<ChildProcess>>,
    protocol: RefCell<Option<DeepSeekHarnessProtocolClient>>,
    finished: RefCell<Option<Promise<()>>>,
    timer: RefCell<Option<Timer>>,
    deadline: Cell<i64>,
    /// The answer is returned as soon as it is read. Stopping the child and
    /// cleaning up continue afterwards, and only then is this read reclaimed.
    delivered: Deferred<DeepSeekModelCatalog>,
}

pub(super) fn catalog_timeout() -> JsError {
    JsError::new("catalog_timeout")
}

fn left_until(deadline: i64) -> u64 {
    (deadline - now()).max(1) as u64
}

pub(super) async fn read_catalog(read: CatalogRead, closed: Deferred<()>) -> DeepSeekModelCatalog {
    let deadline = read.preparation_deadline;
    let reading = Rc::new(Reading {
        read,
        abort: AbortController::new(),
        child: RefCell::new(None),
        protocol: RefCell::new(None),
        finished: RefCell::new(None),
        timer: RefCell::new(None),
        deadline: Cell::new(deadline),
        delivered: Deferred::new(),
    });
    reading.arm_timer();
    // Cleanup waits for preparation too; a timed-out profile copy must never
    // recreate files after its home has already been cleaned.
    let working = reading.clone();
    let work = Promise::start(async move {
        let done = match &working.read.catalog_home {
            Some(catalog_home) => persistent_read(&working, catalog_home).await,
            None => temporary_read(&working).await,
        };
        working.disarm_timer();
        closed.resolve(());
        done
    });
    let result = tokio::select! {
        biased;
        delivered = reading.delivered.promise() => return delivered.unwrap_or_else(|_| unavailable()),
        result = work => result,
    };
    let Err(error) = result else { return unavailable() };
    let late = reading.abort.signal().is_aborted() || now() >= reading.deadline.get();
    if late || error.is("FileMutexTimeoutError") || error.message() == "catalog_timeout" {
        return timed_out();
    }
    DeepSeekModelCatalog { source_unavailable: error.is(DEEPSEEK_DESKTOP_SOURCE_ERROR), ..unavailable() }
}

impl Reading {
    fn arm_timer(self: &Rc<Self>) {
        let reading = Rc::downgrade(self);
        let timer = set_timeout(left_until(self.deadline.get()), move || {
            let Some(reading) = reading.upgrade() else { return };
            reading.delivered.resolve(timed_out());
            reading.abort.abort();
            if reading.child.borrow().is_some() {
                reading.stop();
            }
        });
        let old = self.timer.replace(Some(timer));
        drop(old);
    }

    fn disarm_timer(&self) {
        let old = self.timer.take();
        drop(old);
    }

    /// Ends the child once, whoever asks.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        let earlier = self.finished.borrow().clone();
        earlier.unwrap_or_else(|| {
            let reading = self.clone();
            let stopping = Promise::start(async move {
                let protocol = reading.protocol.borrow().clone();
                if let Some(protocol) = protocol {
                    protocol.close().await;
                }
                let child = reading.child.borrow().clone();
                if let Some(child) = child {
                    stop_child(&child, 300).await;
                }
                Ok(())
            });
            self.finished.replace(Some(stopping.clone()));
            stopping
        })
    }

    pub fn throw_if_late(&self) -> Res {
        if self.abort.signal().is_aborted() { Err(catalog_timeout()) } else { Ok(()) }
    }

    pub async fn query(self: &Rc<Self>, home: &str, workspace: &str) -> Res {
        self.throw_if_late()?;
        if now() >= self.read.preparation_deadline {
            return Err(catalog_timeout());
        }
        if let Some(budget) = self.read.query_budget {
            self.deadline.set(now() + budget as i64);
            self.arm_timer();
        }
        if self.read.source == DeepSeekConfigSource::Desktop {
            let manifest = fs::lstat(path::join(&[home, "profiles", "web", "package.json"])).await;
            if !manifest.is_ok_and(|manifest| manifest.is_file) {
                return Err(deep_seek_desktop_source_error());
            }
        }
        self.throw_if_late()?;
        let mut env = self.read.env.clone();
        env.set("DSH_HOME", home);
        let options = SpawnOptions {
            cwd: Some(workspace.to_owned()),
            env: Some(deepseek_parent_guard_environment(&env)),
            stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe],
            windows_hide: true,
            ..SpawnOptions::default()
        };
        let child = spawn_engine(&self.read.executable, &["web", "--no-open", "--host", "127.0.0.1", "--port", "0"], options)?;
        self.child.replace(Some(child.clone()));
        // No tokens, raw config, failure text or startup output reach callers/logs.
        let url = wait_for_startup_url(&child, left_until(self.deadline.get())).await?;
        child.stdout().resume();
        child.stderr().resume();
        self.throw_if_late()?;
        let options = ProtocolOptions { request_timeout_ms: left_until(self.deadline.get()), ..ProtocolOptions::default() };
        let protocol = DeepSeekHarnessProtocolClient::new(&url, options)?;
        self.protocol.replace(Some(protocol.clone()));
        let answer = protocol.read_model_catalog(Some(&self.abort.signal())).await?;
        let catalog = parse_deep_seek_model_catalog(&answer);
        self.disarm_timer();
        self.delivered.resolve(catalog);
        Ok(())
    }
}

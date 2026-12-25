//! The address a starting `dsh web` prints, and ending one.
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_kit::{ChildProcess, KillOptions, Signal, TextTail, Utf8Decoder, kill_process_tree};
use tb_js::{Deferred, JsError, Res, re};
use tokio::time::timeout;
use url::Url;

use super::diagnostic::{clean_diagnostic, redact_startup_credentials};
use crate::deepseek_harness_protocol::launch_tokens;

const MAX_DIAGNOSTIC_CHARS: usize = 4_096;
pub const STARTUP_TIMEOUT_ERROR: &str = "DeepSeekHarnessStartupTimeoutError";

/// `new DeepSeekHarnessStartupTimeoutError(timeoutMs, detail)`
pub fn startup_timeout_error(timeout_ms: u64, detail: &str) -> JsError {
    let detail = if detail.is_empty() { String::new() } else { format!(": {detail}") };
    JsError::class(&[STARTUP_TIMEOUT_ERROR, "Error"], format!("DeepSeek Harness startup timed out after {timeout_ms}ms{detail}")).with("timeoutMs", timeout_ms)
}

struct Output {
    decoder: Utf8Decoder,
    text: TextTail,
}

fn startup_url(text: &str) -> Res<String> {
    let invalid = || JsError::new("DeepSeek Harness published an invalid startup URL");
    let url = Url::parse(text).map_err(|_| invalid())?;
    let launch = launch_tokens(&url);
    let unsafe_address = url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || url.port().unwrap_or(0) == 0
        || !url.username().is_empty()
        || url.password().is_some_and(|password| !password.is_empty())
        || url.path() != "/"
        || url.fragment().is_some_and(|fragment| !fragment.is_empty())
        || launch.unexpected_query
        || launch.tokens.len() > 1
        || launch.tokens.iter().any(String::is_empty);
    if unsafe_address {
        return Err(JsError::new(format!("DeepSeek Harness published an unsafe startup URL: {}", redact_startup_credentials(text))));
    }
    Ok(if launch.tokens.is_empty() { url.origin().ascii_serialization() } else { url.into() })
}

pub async fn wait_for_startup_url(child: &ChildProcess, timeout_ms: u64) -> Res<String> {
    let address = Deferred::<String>::new();
    let diagnostics = Rc::new(RefCell::new(TextTail::new(MAX_DIAGNOSTIC_CHARS)));

    let output = RefCell::new(Output { decoder: Utf8Decoder::new(), text: TextTail::new(MAX_DIAGNOSTIC_CHARS) });
    let (found, log) = (address.clone(), diagnostics.clone());
    let _stdout = child
        .stdout()
        .on_data(move |chunk| {
            let mut output = output.borrow_mut();
            let value = output.decoder.write(chunk);
            output.text.push_str(&value);
            log.borrow_mut().push_str(&value);
            // Wait for trailing whitespace so a chunk ending midway through the URL
            // cannot be mistaken for a complete (and unsafe) startup address.
            if let Some(line) = re!(r"dsh web:\s*(https?://[^\s]+)(?=\s)", "i").exec(output.text.text()) {
                found.settle(startup_url(line.at(1)));
            }
        })
        .until_drop();
    let (decoder, log) = (RefCell::new(Utf8Decoder::new()), diagnostics.clone());
    let _stderr = child.stderr().on_data(move |chunk| log.borrow_mut().push_str(&decoder.borrow_mut().write(chunk))).until_drop();
    let (ended, log) = (address.clone(), diagnostics.clone());
    let _close = child
        .on_close(move |exit| {
            let detail = clean_diagnostic(log.borrow().text());
            let code = exit.code.map_or("null".to_owned(), |code| code.to_string());
            let signal = exit.signal.map_or("none", Signal::name);
            let detail = if detail.is_empty() { detail } else { format!(": {detail}") };
            ended.reject(JsError::new(format!("DeepSeek Harness exited before startup (code={code}, signal={signal}){detail}")));
        })
        .until_drop();
    let failed = address.clone();
    let _error = child
        .on_error(move |error| {
            failed.reject(JsError::new(format!("DeepSeek Harness failed to start: {}", error.message())).with_cause(error.clone()));
        })
        .until_drop();

    match timeout(Duration::from_millis(timeout_ms), address.promise()).await {
        Ok(address) => address,
        Err(_) => Err(startup_timeout_error(timeout_ms, &clean_diagnostic(diagnostics.borrow().text()))),
    }
}

pub async fn stop_child(child: &ChildProcess, timeout_ms: u64) {
    let ended = Deferred::<()>::new();
    let (closed, failed) = (ended.clone(), ended.clone());
    let _close = child.on_close(move |_| _ = closed.resolve(())).until_drop();
    let _error = child.on_error(move |_| _ = failed.resolve(())).until_drop();
    // The descendants come before the root: once it has gone, the tools of DSH
    // can no longer be found, however long it took to list them.
    let tree = child.pid().filter(|pid| *pid != 0).map(|pid| kill_process_tree(Some(pid), KillOptions::grace(timeout_ms)));
    if tree.is_none() && !child.kill(Signal::SIGTERM) {
        return;
    }
    let due = async {
        match tree {
            Some(tree) => _ = tree.await,
            None => tokio::time::sleep(Duration::from_millis(timeout_ms)).await,
        }
    };
    tokio::select! {
        biased;
        _ = ended.promise() => return,
        () = due => {}
    }
    child.kill(Signal::SIGKILL);
    let _ = timeout(Duration::from_millis(250), ended.promise()).await;
}

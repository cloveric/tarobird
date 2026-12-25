//! Check the installed transport without opening a session or submitting input.
use std::rc::Rc;

use tb_config::antigravity_acp_support::apply_antigravity_child_env;
use tb_engine_kit::acp_connection::{AcpClient, PROTOCOL_VERSION, session_capability};
use tb_engine_kit::child::{SpawnFn, SpawnOptions, Stdio};
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::engine_session_restart::observe_engine_process_exit;
use tb_engine_kit::process_tree::{KillOptions, kill_process_tree};
use tb_engine_kit::{Env, Platform, spawn_engine_fn};
use tb_js::json::ValueExt;
use tb_js::{Deferred, JsError, Res, json};
use tb_protocol::approval_mode::ApprovalMode;

use super::parse::permission_flags;
use super::worker::stream_options;
use super::{ACP_TIMEOUT, rejection, with_timeout};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpResumeProbe {
    Supported,
    TimedOut,
    Unavailable,
    ResumeUnsupported,
    ProtocolUnsupported,
    ExitUnconfirmed,
}

/// Fails only when the process cannot be started at all. Not to be dropped
/// half-way: it waits for its process.
pub async fn probe_antigravity_acp_resume(executable: &str, env: &Env, mode: ApprovalMode, spawn_fn: Option<SpawnFn>) -> Res<AcpResumeProbe> {
    let mut args = vec!["acp"];
    args.extend(permission_flags(mode));
    let (command, args) = build_command_invocation(executable, &args, Platform::current());
    let options = SpawnOptions {
        stdio: vec![Stdio::Pipe; 3],
        env: Some(apply_antigravity_child_env(env, Platform::current())),
        windows_hide: true,
        ..SpawnOptions::default()
    };
    let child = spawn_fn.unwrap_or_else(spawn_engine_fn)(&command, &args, options)?;
    let exited = observe_engine_process_exit(&child);
    let transport = Deferred::new();
    let fail = || {
        let transport = transport.clone();
        move |error: &JsError| _ = transport.reject(error.clone())
    };
    child.on_error(fail());
    let has = |index: usize| child.stdio(index).is_some();
    if has(0) {
        child.stdin().on_error(fail());
    }
    if has(2) {
        child.stderr().resume();
    }
    let mut status = AcpResumeProbe::Unavailable;
    if has(0) && has(1) {
        let connection = AcpClient::default().connect(child.stdout(), child.stdin(), stream_options(Rc::new(|| {}), Box::new(fail())));
        let initialize = connection.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientInfo": { "name": "tarobird", "version": "1" },
                "clientCapabilities": { "elicitation": { "form": {} } },
            }),
        );
        let reply = async {
            tokio::select! {
                biased;
                reply = initialize => reply,
                error = rejection(transport.promise()) => Err(error),
                _ = exited.clone() => Err(JsError::new("Antigravity ACP probe exited")),
            }
        };
        status = match with_timeout(3_500, "Antigravity ACP probe timed out", reply).await {
            Ok(reply) if reply.f64_prop("protocolVersion") != Some(f64::from(PROTOCOL_VERSION)) => AcpResumeProbe::ProtocolUnsupported,
            Ok(reply) if session_capability(&reply, "resume") => AcpResumeProbe::Supported,
            Ok(_) => AcpResumeProbe::ResumeUnsupported,
            Err(error) if error.is(ACP_TIMEOUT) => AcpResumeProbe::TimedOut,
            Err(_) => AcpResumeProbe::Unavailable,
        };
    }
    // Wait for this capability-only process to finish before switching the Bot.
    if has(0) {
        child.stdin().end();
    }
    if with_timeout(500, "Antigravity ACP probe did not exit", exited.clone()).await.is_err() {
        let _ = kill_process_tree(child.pid(), KillOptions::grace(250)).await;
        if with_timeout(1_000, "Antigravity ACP probe exit unconfirmed", exited).await.is_err() {
            status = AcpResumeProbe::ExitUnconfirmed;
        }
    }
    Ok(status)
}

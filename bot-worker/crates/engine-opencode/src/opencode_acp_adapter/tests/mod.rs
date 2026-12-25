//! `tests/opencode-acp-adapter.test.ts`: `cli` and `subagents` run against the
//! scripted OpenCode in Node, `wire` against a child process played in here.
use super::*;
use crate::testing::{Events, TempDir, message};

mod cli;
mod lifecycle;
mod side;
mod subagents;
mod turns;
mod vectors;
mod wire;

/// A Bot folder with the scripted OpenCode in it.
struct Bot {
    dir: TempDir,
    executable: String,
}

impl Bot {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let executable = dir.program("mock-opencode-acp.mjs");
        Self { dir, executable }
    }

    fn options(&self) -> OpenCodeAcpAdapterOptions {
        OpenCodeAcpAdapterOptions { workspace_path: self.dir.text(), mcp_servers: Some(Vec::new()), child_env: self.env(&[]), ..Default::default() }
    }

    /// The scripted OpenCode's environment with some of its switches on.
    fn env(&self, switches: &[(&str, &str)]) -> Option<Env> {
        let mut env = self.dir.env();
        for (name, value) in switches {
            env.set(*name, *value);
        }
        Some(env)
    }

    fn with(&self, options: OpenCodeAcpAdapterOptions) -> OpenCodeAcpAdapter {
        OpenCodeAcpAdapter::new(&*self.executable, options)
    }

    fn adapter(&self) -> OpenCodeAcpAdapter {
        self.with(self.options())
    }
}

/// Sends a message to a new session; returns its native id.
async fn seed(adapter: &OpenCodeAcpAdapter, input: UserMessageInput) -> String {
    let session = adapter.create_session(1).await.unwrap();
    adapter.send_user_message(&session, input).await.unwrap().session_id.unwrap()
}

/// Sends a message and returns the answer's text.
async fn ask(adapter: &OpenCodeAcpAdapter, session_id: &str, input: UserMessageInput) -> String {
    adapter.send_user_message(session_id, input).await.unwrap().text
}

async fn say(adapter: &OpenCodeAcpAdapter, session_id: &str, text: &str) -> String {
    ask(adapter, session_id, message(text)).await
}

async fn refusal(adapter: &OpenCodeAcpAdapter, session_id: &str, input: UserMessageInput) -> JsError {
    adapter.send_user_message(session_id, input).await.unwrap_err()
}

/// Starts sending without waiting for the answer.
fn begin(adapter: &OpenCodeAcpAdapter, session_id: &str, input: UserMessageInput) -> Promise<AdapterResponse> {
    Promise::start(adapter.clone().run_user_message(session_id.to_owned(), input))
}

fn over(model: &str, effort: Option<Effort>) -> Option<EngineOverride> {
    Some(EngineOverride { model: Some(model.to_owned()), effort, ..EngineOverride::default() })
}

async fn tasks(adapter: &OpenCodeAcpAdapter, session_id: &str) -> Vec<EngineTask> {
    let snapshot = adapter.list_tasks(session_id).await.unwrap();
    let checked = tb_protocol::engine_tasks::engine_task_snapshot_schema().parse(&json!(snapshot));
    assert_eq!(checked.unwrap(), json!(snapshot));
    snapshot.tasks
}

async fn stop(adapter: &OpenCodeAcpAdapter, session_id: &str, task_id: &str) -> Value {
    json!(adapter.stop_task(session_id, task_id, None).await.unwrap())
}

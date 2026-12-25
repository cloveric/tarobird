//! One side of `bot-worker/vectors/bus-cross.ts`, which lets this crate and the
//! original talk to each other. Every command prints one line of JSON.
//!
//! ```text
//! bus_driver serve <state dir> <name>          answers until its input ends
//! bus_driver delegate <state dir> <name> <target> <prompt> [timeout ms] [cancel after ms]
//! bus_driver register <channel root> <name> <port> <secret>
//! bus_driver deregister <channel root> <name>
//! bus_driver list <channel root>
//! bus_driver prune <channel root>
//! ```
use std::io::{Read, Write};
use std::rc::Rc;
use std::time::Duration;

use async_trait::async_trait;
use tb_bus::bus_client::delegate_to_instance;
use tb_bus::bus_handler::create_bus_talk_handler;
use tb_bus::bus_protocol::is_retryable;
use tb_bus::bus_registry::*;
use tb_bus::bus_server::{BUS_SERVER_SHUTDOWN_TIMEOUT_MS, create_bus_server, start_bus_server, stop_bus_server};
use tb_core_api::{BusDelegateInput, CoreBridge, TurnInput, TurnResponse};
use tb_engine_api::AdapterResponse;
use tb_js::json::stringify;
use tb_js::{AbortController, JsError, Res, Value, obj};

/// The prompt says how its turn goes; the other side has the same.
struct Echo;

#[async_trait(?Send)]
impl CoreBridge for Echo {
    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        let signal = input.abort_signal.clone().expect("the Bus passes one");
        if input.text.contains("[slow]") {
            signal
                .race(async {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    Ok(())
                })
                .await?;
        }
        if input.text.contains("[hold]") {
            let reason = signal.cancelled().await;
            print(&obj! { "cancelled": true });
            return Err(reason);
        }
        if input.text.contains("[fail]") {
            return Err(JsError::new("engine failed"));
        }
        let text = if input.text.contains("[large]") { "长\u{1F600}".repeat(500_000) } else { format!("echo: {}", input.text) };
        Ok(AdapterResponse { text, ..AdapterResponse::default() }.into())
    }
}

fn print(value: &Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", stringify(value)).and_then(|()| out.flush()).expect("the script reads this");
}

async fn serve(state_dir: &str, name: &str) -> Res {
    let handler = create_bus_talk_handler(Rc::new(Echo), state_dir, name);
    let secret = tb_bus::bus_config::load_bus_config(state_dir).await.expect("a configuration").secret;
    let server = create_bus_server(name, state_dir, handler, Some(secret.clone()));
    let port = start_bus_server(&server, 0).await?;
    let root = resolve_channel_root(state_dir);
    register_instance(&root, name, port, &secret).await?;
    print(&obj! { "port": port });
    let _ = tokio::task::spawn_blocking(|| std::io::stdin().read_to_end(&mut Vec::new())).await;
    deregister_instance(&root, name).await?;
    stop_bus_server(&server, BUS_SERVER_SHUTDOWN_TIMEOUT_MS).await;
    Ok(())
}

async fn delegate(arguments: &[&str]) {
    let &[state_dir, name, target, prompt, ref rest @ ..] = arguments else { panic!("delegate needs more arguments") };
    let number = |index: usize| rest.get(index).map(|text| text.parse::<u64>().expect("a number"));
    let stop = AbortController::new();
    let work = delegate_to_instance(BusDelegateInput {
        from_instance: name.into(),
        target_instance: target.into(),
        prompt: prompt.into(),
        state_dir: state_dir.into(),
        timeout_ms: number(0),
        abort_signal: Some(stop.signal()),
        ..BusDelegateInput::default()
    });
    if let Some(after) = number(1) {
        tb_js::spawn(async move {
            tokio::time::sleep(Duration::from_millis(after)).await;
            stop.abort();
        });
    }
    print(&match work.await {
        Ok(answer) => obj! { "text": answer.text, "from": answer.from_instance },
        Err(error) => obj! { "code": error.code(), "message": error.message(), "retryable": is_retryable(&error) },
    });
}

fn names(instances: Vec<RegisteredInstance>) -> Value {
    instances
        .into_iter()
        .map(|instance| obj! { "name": instance.name, "port": instance.entry.port, "pid": instance.entry.pid, "secret": instance.entry.secret })
        .collect()
}

async fn command(arguments: &[&str]) -> Res {
    match *arguments {
        ["serve", state_dir, name] => serve(state_dir, name).await?,
        ["delegate", ref rest @ ..] => delegate(rest).await,
        ["register", root, name, port, secret] => register_instance(root, name, port.parse().expect("a port"), secret).await?,
        ["deregister", root, name] => deregister_instance(root, name).await?,
        ["list", root] => print(&obj! { "registered": names(list_registered_instances(root).await?), "active": names(list_active_instances(root).await?) }),
        ["prune", root] => print(&obj! { "removed": prune_stale_instances(root).await? }),
        _ => panic!("unknown command: {arguments:?}"),
    }
    Ok(())
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    let result = tokio::task::LocalSet::new().block_on(&runtime, command(&arguments));
    if let Err(error) = result {
        eprintln!("{}", error.message());
        std::process::exit(1);
    }
}

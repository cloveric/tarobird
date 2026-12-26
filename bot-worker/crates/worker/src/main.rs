//! `tarobot-worker run --state-dir <dir> --bot-id <id> --hub-url <url>`: one
//! Bot in the background. The Hub starts it instead of `gateway run`.
use std::process::exit;

use tb_gateway::STACK_BYTES;
use tb_gateway::control_channel::{CONTROL_ENV, take_standard_streams};
use tb_gateway::environment::GATEWAY_LEGACY_IDENTITY_KEYS;
use tb_worker::worker;

fn main() {
    if std::env::args_os().nth(1).is_some_and(|argument| argument == "--version") {
        println!("tarobot-worker {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let controlled = std::env::var_os(CONTROL_ENV).is_some_and(|value| value == "1");
    let require_cli_ready = std::env::var_os("TAROBOT_REQUIRE_CLI_READY").is_some_and(|value| value == "1");
    for key in [CONTROL_ENV, "TAROBOT_REQUIRE_CLI_READY"].into_iter().chain(GATEWAY_LEGACY_IDENTITY_KEYS) {
        // SAFETY: this runs on the original thread, before opening the
        // control channel, spawning the worker or starting the runtime.
        unsafe { std::env::remove_var(key) };
    }
    let streams = if controlled {
        match take_standard_streams() {
            Ok(streams) => Some(streams),
            Err(error) => fail(&format!("worker_control_channel_failed: {error}")),
        }
    } else {
        None
    };
    let arguments: Vec<String> = std::env::args_os().skip(1).map(|value| value.to_string_lossy().into_owned()).collect();
    let thread = std::thread::Builder::new().name("worker".into()).stack_size(STACK_BYTES).spawn(move || {
        match worker::run(&arguments, streams, require_cli_ready) {
            // Engine transports can retain background handles. All durable work has
            // stopped; the owning Hub supervises this dedicated process.
            Ok(code) => exit(code),
            Err(error) => fail(error.message()),
        }
    });
    if let Err(error) = thread.map(std::thread::JoinHandle::join) {
        fail(&error.to_string());
    }
    // A panic of the thread has already ended the process.
    exit(1);
}

fn fail(message: &str) -> ! {
    tb_js::warn!("{message}");
    exit(1)
}

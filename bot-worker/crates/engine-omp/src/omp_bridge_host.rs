//! `src/codex/omp-bridge-host.ts`: the Host's end of the approval bridge, a
//! private local socket (a named pipe on Windows) for exactly one connection.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_kit::native_app_pipe::NativeAppPipe;
use tb_engine_kit::paths::HOST;
use tb_engine_kit::{Env, Pipe};
use tb_js::hash::{random_hex, timing_safe_equal};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::string::head16;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, json, obj, schema, z};

pub use crate::omp_bridge_extension::{OMP_BRIDGE_ENDPOINT_ENV, OMP_BRIDGE_TOKEN_ENV};
use crate::omp_bridge_extension::{OMP_BRIDGE_PROTOCOL, OmpBridgeToolOrigin};

#[derive(Clone, Debug)]
pub struct OmpBridgeApproveRequest {
    pub tool_name: String,
    pub tool_call_id: String,
    pub origin: OmpBridgeToolOrigin,
    pub input: Value,
    pub input_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OmpBridgeDecision {
    pub allow: bool,
    pub reason: Option<String>,
}

/// Decides one tool call. A failure denies it.
pub type OmpBridgeHandler = Rc<dyn Fn(OmpBridgeApproveRequest, AbortSignal) -> LocalFuture<'static, Res<OmpBridgeDecision>>>;

/// The packaged extension. The original looks next to its own file
/// (`dist/src/codex`); the Host names the program that would have loaded it
/// (`dist/src/index.js`). `None` when the Host did not.
pub fn resolve_omp_bridge_extension_path() -> Option<String> {
    let entrypoint = tb_engine_kit::env::var("TAROBOT_CLI_ENTRYPOINT").filter(|file| !file.is_empty())?;
    let beside = |name: &str| HOST.join(&[&HOST.dirname(&entrypoint), "codex", name]);
    let exists = |file: &String| std::path::Path::new(file).exists();
    let compiled = beside("omp-bridge-extension.js");
    if exists(&compiled) {
        return Some(compiled);
    }
    Some(beside("omp-bridge-extension.ts")).filter(exists).or(Some(compiled))
}

#[cfg(unix)]
const OMP_BRIDGE_UNIX_PATH_LIMIT: usize = 100;
const HELLO_MAX_BYTES: usize = 8 * 1024;
const REQUEST_TIMEOUT_MS: u64 = 15_000;

schema! {
    fn hello_schema() = z::strict([
        ("v", z::literal(1)), ("type", z::literal("request")), ("id", z::uuid()), ("method", z::literal("hello")),
        ("payload", z::strict([("token", z::string().min(1).max(256)), ("protocol", z::literal(OMP_BRIDGE_PROTOCOL))])),
    ]);
    fn approve_schema() = z::strict([
        ("toolName", z::string().max(256)),
        ("toolCallId", z::string().max(512)),
        ("origin", z::choice(["builtin", "other"])),
        ("input", z::unknown()),
        ("inputTruncated", z::literal(true).optional()),
    ]);
}

#[derive(Clone, Default)]
pub struct OpenOmpBridge {
    pub state_dir: String,
    pub handler: Option<OmpBridgeHandler>,
    pub handshake_timeout_ms: Option<u64>,
    /// The policy the extension starts with: gate on, no host tools.
    pub initial_gate: Option<bool>,
    pub initial_host_tools: Vec<String>,
    pub tmp_dir: Option<String>,
}

#[cfg(unix)]
mod place {
    //! The socket file in a directory only this user can enter.
    use std::os::unix::fs::FileTypeExt;
    use std::path::Path;

    use tb_js::{JsError, Res, bail, fs, hash};

    use super::*;

    pub struct Place {
        pub directory: String,
        pub endpoint: String,
    }

    fn thrown(error: std::io::Error, call: &str, path: &str) -> JsError {
        fs::io_error(&error, call, Some(Path::new(path)))
    }

    fn ensure_owned_directory(directory: &str) -> Res {
        match fs::mkdir_private_sync(directory) {
            Err(error) if !error.has_code("EEXIST") => return Err(error),
            _ => {}
        }
        if fs::is_own_directory(directory) { Ok(()) } else { Err(JsError::new("omp bridge directory is not a private directory")) }
    }

    pub fn create(state_dir: &str, tmp_dir: &str) -> Res<Place> {
        for _ in 0..4 {
            let id = hash::random_hex(16);
            let directory = HOST.join(&[state_dir, "omp", "bridge", &id[..8]]);
            let endpoint = HOST.join(&[&directory, "s"]);
            if endpoint.len() > OMP_BRIDGE_UNIX_PATH_LIMIT {
                break;
            }
            if !std::fs::metadata(state_dir).map_err(|error| thrown(error, "stat", state_dir))?.is_dir() {
                bail!("omp bridge state directory is missing");
            }
            ensure_owned_directory(&HOST.join(&[state_dir, "omp"]))?;
            ensure_owned_directory(&HOST.join(&[state_dir, "omp", "bridge"]))?;
            match fs::mkdir_private_sync(&directory) {
                Err(error) if error.has_code("EEXIST") => continue,
                made => made?,
            }
            if !fs::is_own_directory(&directory) {
                bail!("omp bridge directory is not a private directory");
            }
            return Ok(Place { directory, endpoint });
        }
        let directory = fs::mkdtemp_sync(&HOST.join(&[tmp_dir, "tb-omp-"]))?;
        let endpoint = HOST.join(&[&directory, "s"]);
        if !fs::is_own_directory(&directory) || endpoint.len() > OMP_BRIDGE_UNIX_PATH_LIMIT {
            let _ = std::fs::remove_dir(&directory);
            bail!("No directory short enough for the omp bridge socket");
        }
        Ok(Place { directory, endpoint })
    }

    impl Place {
        pub fn remove_files(&self) {
            if std::fs::symlink_metadata(&self.endpoint).is_ok_and(|info| info.file_type().is_socket()) {
                let _ = std::fs::remove_file(&self.endpoint);
            }
            if fs::is_own_directory(&self.directory) {
                let _ = std::fs::remove_dir(&self.directory);
            }
        }
    }

    pub type Listener = tokio::net::UnixListener;
    pub type Socket = tokio::net::UnixStream;

    pub fn listen(place: &Place) -> Res<Listener> {
        Listener::bind(&place.endpoint).map_err(|error| thrown(error, "listen", &place.endpoint))
    }

    pub async fn accept(listener: Listener) -> std::io::Result<Socket> {
        // The listener closes with the first connection: there is no second.
        listener.accept().await.map(|(socket, _)| socket)
    }

    pub fn pipe(socket: Socket) -> Pipe {
        Pipe::from_socket(socket)
    }
}

#[cfg(windows)]
mod place {
    //! A named pipe with a name nobody can guess.
    use tb_js::{Res, fs, hash};
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    use super::*;

    pub struct Place {
        pub endpoint: String,
    }

    pub fn create(_state_dir: &str, _tmp_dir: &str) -> Res<Place> {
        Ok(Place { endpoint: format!(r"\\.\pipe\tarobird-omp-{}", hash::random_hex(16)) })
    }

    impl Place {
        pub fn remove_files(&self) {}
    }

    pub type Listener = NamedPipeServer;
    pub type Socket = NamedPipeServer;

    pub fn listen(place: &Place) -> Res<Listener> {
        ServerOptions::new()
            .first_pipe_instance(true)
            .create(&place.endpoint)
            .map_err(|error| fs::io_error(&error, "listen", Some(std::path::Path::new(&place.endpoint))))
    }

    pub async fn accept(listener: Listener) -> std::io::Result<Socket> {
        listener.connect().await?;
        Ok(listener)
    }

    pub fn pipe(socket: Socket) -> Pipe {
        Pipe::from_named_pipe(socket)
    }
}

struct Connected {
    pipe: NativeAppPipe,
    closed: Promise<()>,
}

/// The authenticated connection to the extension.
#[derive(Clone)]
pub struct OmpBridgeConnection(Rc<Connected>);

impl OmpBridgeConnection {
    fn new(socket: Pipe, handler: Option<OmpBridgeHandler>) -> Self {
        let gone = Deferred::new();
        let closed = gone.promise();
        let serve = Rc::new(move |method: String, payload: Option<Value>, signal: AbortSignal| {
            let handler = handler.clone();
            Promise::start(async move {
                if method != "approve" {
                    return Ok(Some(Value::Null));
                }
                Ok(Some(approve(handler, payload, signal).await))
            })
        });
        let pipe = NativeAppPipe::new(
            socket.clone(),
            socket,
            serve,
            Some(Box::new(move || {
                gone.resolve(());
            })),
        );
        Self(Rc::new(Connected { pipe, closed }))
    }

    /// Settles when the extension has taken the policy over.
    pub fn set_policy(&self, gate: bool, host_tools: Option<Vec<String>>) -> Promise<()> {
        let sent = self.0.pipe.request("policy", Some(obj! { "gate": gate, "hostTools" ?: host_tools }), None, Some(REQUEST_TIMEOUT_MS));
        Promise::start(async move { z::strict([("gate", z::literal(gate))]).parse_opt(sent.await?.as_ref()).map(drop) })
    }

    /// Names of omp's commands that work only in its own terminal.
    pub fn terminal_commands(&self) -> Promise<Vec<String>> {
        let sent = self.0.pipe.request("terminal_commands", Some(obj! {}), None, Some(REQUEST_TIMEOUT_MS));
        Promise::start(async move {
            let answer = z::strict([("names", z::array(z::string().max(100)).max(1_000))]).parse_opt(sent.await?.as_ref())?;
            Ok(answer.as_ref().and_then(|answer| answer.arr_prop("names")).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect())
        })
    }

    pub fn closed(&self) -> Promise<()> {
        self.0.closed.clone()
    }

    pub fn is_open(&self) -> bool {
        self.0.pipe.available()
    }

    pub fn close(&self) {
        self.0.pipe.close();
    }
}

async fn approve(handler: Option<OmpBridgeHandler>, payload: Option<Value>, signal: AbortSignal) -> Value {
    // The extension leaves `input` out when a tool was called with `undefined`;
    // zod's `unknown()` does not accept a key that is not there.
    let request = approve_schema().safe_parse(payload.as_ref()).ok().flatten();
    let Some((request, tool_input)) = request.and_then(|request| request.get("input").cloned().map(|input| (request, input))) else {
        return obj! { "allow": false, "reason": "The approval request was malformed, so the tool was not run." };
    };
    let text = |key: &str| request.str_prop(key).unwrap_or_default().to_owned();
    let input = OmpBridgeApproveRequest {
        tool_name: text("toolName"),
        tool_call_id: text("toolCallId"),
        origin: if request.str_prop("origin") == Some("builtin") { OmpBridgeToolOrigin::Builtin } else { OmpBridgeToolOrigin::Other },
        input: tool_input,
        input_truncated: request.bool_prop("inputTruncated") == Some(true),
    };
    let decision = match handler {
        Some(handler) => handler(input, signal).await,
        None => Err(JsError::aborted()),
    };
    match decision {
        Ok(OmpBridgeDecision { allow: true, .. }) => obj! { "allow": true },
        Ok(OmpBridgeDecision { reason, .. }) => {
            let reason = reason.as_deref().filter(|reason| !reason.is_empty()).map(|reason| head16(reason, 2000));
            obj! { "allow": false, "reason" ?: reason }
        }
        Err(_) => obj! { "allow": false, "reason": "TaroBird could not decide this approval, so the tool was not run." },
    }
}

struct Host {
    place: place::Place,
    settled: Cell<bool>,
    disposed: Cell<bool>,
    /// Closes the listener or the socket that is still in its handshake.
    stop: AbortController,
    timer: RefCell<Option<Timer>>,
    connection: Deferred<OmpBridgeConnection>,
}

impl Host {
    fn close_listener(&self) {
        self.stop.abort();
        self.place.remove_files();
    }

    fn fail(&self, reason: &str) {
        if self.settled.replace(true) {
            return;
        }
        self.timer.borrow_mut().take();
        self.close_listener();
        self.connection.reject(JsError::new(format!("omp bridge handshake failed: {reason}")));
    }
}

/// The endpoint for one omp process. Dropping it changes nothing; `dispose`
/// ends the connection and removes the files.
#[derive(Clone)]
pub struct OmpBridgeEndpoint {
    host: Rc<Host>,
    env: Rc<Env>,
}

impl OmpBridgeEndpoint {
    /// Where the extension connects and the token it shows.
    pub fn env(&self) -> &Env {
        &self.env
    }

    pub fn connection(&self) -> Promise<OmpBridgeConnection> {
        self.host.connection.promise()
    }

    pub fn dispose(&self) {
        let host = &self.host;
        if host.disposed.replace(true) {
            return;
        }
        host.fail("disposed");
        host.close_listener();
        if let Some(Ok(connection)) = host.connection.promise().peek() {
            connection.close();
        }
    }
}

/// The first line the extension sends. What follows it stays in the socket,
/// so it is read one byte at a time; the extension sends nothing more before
/// it has the answer.
async fn read_hello(socket: &place::Socket) -> Result<Vec<u8>, &'static str> {
    let mut received = Vec::new();
    loop {
        if socket.readable().await.is_err() {
            return Err("closed");
        }
        let mut byte = [0];
        match socket.try_read(&mut byte) {
            Ok(0) => return Err("closed"),
            Ok(_) if byte[0] == b'\n' => return Ok(received),
            Ok(_) => received.push(byte[0]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return Err("closed"),
        }
        if received.len() > HELLO_MAX_BYTES {
            return Err("malformed");
        }
    }
}

/// The id of a hello that shows the right token.
fn check_hello(line: &[u8], token: &str) -> Result<String, &'static str> {
    let hello = json::parse(&String::from_utf8_lossy(line)).ok().and_then(|hello| hello_schema().ok(&hello)).ok_or("malformed")?;
    let given = hello.prop("payload").and_then(|payload| payload.str_prop("token")).unwrap_or_default();
    if !timing_safe_equal(given.as_bytes(), token.as_bytes()) {
        return Err("token");
    }
    Ok(hello.str_prop("id").unwrap_or_default().to_owned())
}

async fn serve(host: Rc<Host>, listener: place::Listener, token: String, input: OpenOmpBridge) {
    let stop = host.stop.signal();
    let accepted = tokio::select! {
        biased;
        _ = stop.cancelled() => return,
        accepted = place::accept(listener) => accepted,
    };
    let Ok(socket) = accepted else { return host.fail("closed") };
    // The listener is closed; its directory goes at once.
    host.place.remove_files();
    let hello = tokio::select! {
        biased;
        _ = stop.cancelled() => return,
        hello = read_hello(&socket) => hello,
    };
    let id = match hello.and_then(|line| check_hello(&line, &token)) {
        Ok(id) => id,
        Err(reason) => return host.fail(reason),
    };
    if host.settled.replace(true) {
        return;
    }
    host.timer.borrow_mut().take();
    let socket = place::pipe(socket);
    let result = obj! {
        "protocol": OMP_BRIDGE_PROTOCOL,
        "gate": input.initial_gate != Some(false),
        "hostTools": input.initial_host_tools,
    };
    socket.write(json::stringify(&obj! { "v": 1, "type": "response", "id": id, "result": result }) + "\n");
    host.connection.resolve(OmpBridgeConnection::new(socket, input.handler));
}

pub async fn open_omp_bridge_endpoint(input: OpenOmpBridge) -> Res<OmpBridgeEndpoint> {
    let token = random_hex(32);
    let place = place::create(&input.state_dir, input.tmp_dir.as_deref().unwrap_or(&tb_js::path::tmp()))?;
    let mut env = Env::new();
    env.set(OMP_BRIDGE_ENDPOINT_ENV, place.endpoint.as_str());
    env.set(OMP_BRIDGE_TOKEN_ENV, token.as_str());
    let host = Rc::new(Host {
        place,
        settled: Cell::new(false),
        disposed: Cell::new(false),
        stop: AbortController::new(),
        timer: RefCell::new(None),
        connection: Deferred::new(),
    });
    let listener = place::listen(&host.place).inspect_err(|_| host.fail("closed"))?;
    let late = Rc::downgrade(&host);
    *host.timer.borrow_mut() = Some(set_timeout(input.handshake_timeout_ms.unwrap_or(15_000), move || {
        if let Some(host) = late.upgrade() {
            host.fail("timeout");
        }
    }));
    tb_js::spawn(serve(host.clone(), listener, token, input));
    Ok(OmpBridgeEndpoint { host, env: Rc::new(env) })
}

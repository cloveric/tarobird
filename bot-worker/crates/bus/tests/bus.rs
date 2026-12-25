//! `tests/bus.test.ts`, `bus-client-timeouts.test.ts`,
//! `bus-capacity-retry.test.ts` and `bus-error-presentation.test.ts` of the
//! original, without the cases that `vectors.rs` and `server_wire.rs` cover.
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use futures_util::future::join_all;
use support::{Folder, Talk, answer, exited_pid, http, peer, released_port, run, until};
use tb_bus::bus_client::{DEFAULT_DELEGATION_TIMEOUT_MS, delegate_to_instance, parse_delegation_timeout_ms};
use tb_bus::bus_handler::BusTalkHandler;
use tb_bus::bus_http::MAX_BUS_RESPONSE_BYTES;
use tb_bus::bus_protocol::{BUS_PROTOCOL_ERROR, BUS_PROTOCOL_VERSION, BusTalkRequest, is_retryable};
use tb_bus::bus_registry::*;
use tb_bus::bus_server::*;
use tb_core_api::{BusDelegateInput, BusTalkResponse};
use tb_js::json::ValueExt;
use tb_js::{AbortController, Deferred, JsError, Promise, Res, Value, json, obj};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn success(text: &str) -> BusTalkResponse {
    BusTalkResponse { success: true, text: text.into(), from_instance: Some("peer".into()), ..Default::default() }
}

/// A caller named `caller` whose configuration allows `peer`.
fn delegation(folder: &Folder) -> BusDelegateInput {
    BusDelegateInput {
        from_instance: "caller".into(),
        target_instance: "peer".into(),
        prompt: "work".into(),
        state_dir: folder.bot("caller", r#"{"bus":{"peers":["peer"],"secret":"test-only"}}"#),
        timeout_ms: Some(5000),
        ..Default::default()
    }
}

#[track_caller]
fn assert_error(result: Res<BusTalkResponse>, code: &str, retryable: bool) -> JsError {
    let error = result.unwrap_err();
    assert!(error.is(BUS_PROTOCOL_ERROR), "{error:?}");
    assert_eq!((error.code(), is_retryable(&error)), (Some(code), retryable), "{error:?}");
    error
}

/// `POST /api/talk` of any client: the status and the JSON.
async fn post(port: u16, body: Value) -> (u16, Value) {
    let body = json::stringify(&body);
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let head = format!("POST /api/talk HTTP/1.1\r\nHost: x\r\nConnection: close\r\nAuthorization: Bearer test-only\r\nContent-Length: {}\r\n\r\n", body.len());
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), json::parse(body).unwrap())
}

fn task(prompt: &str) -> Value {
    obj! { "fromInstance": "caller", "prompt": prompt, "depth": 0 }
}

// --- registry ---------------------------------------------------------------

#[test]
fn registers_looks_up_and_deregisters() {
    run(async {
        let folder = Folder::new();
        let root = folder.path();
        let (work, reviewer) = (peer("work", answer(vec![])).await, peer("reviewer", answer(vec![])).await);
        assert_eq!(read_registry(&root).await.unwrap(), BusRegistryData::default());
        register_instance(&root, "work", work.port, "secret-a").await.unwrap();
        register_instance(&root, "reviewer", reviewer.port, "secret-b").await.unwrap();
        let found = lookup_instance(&root, "work").await.unwrap().unwrap();
        assert_eq!((found.port, found.pid, found.secret.as_str()), (work.port, i64::from(std::process::id()), "secret-a"));
        assert_eq!(list_registered_instances(&root).await.unwrap().len(), 2);
        deregister_instance(&root, "work").await.unwrap();
        assert_eq!(lookup_instance(&root, "work").await.unwrap(), None);
        assert!(lookup_instance(&root, "reviewer").await.unwrap().is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(format!("{root}/.bus-registry.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let left: Vec<_> =
            std::fs::read_dir(&root).unwrap().map(|file| file.unwrap().file_name().into_string().unwrap()).filter(|name| name.contains(".tmp")).collect();
        assert!(left.is_empty(), "{left:?}");
    });
}

#[test]
fn a_dead_silent_or_foreign_listener_is_not_a_peer() {
    run(async {
        let folder = Folder::new();
        let root = folder.path();
        register_instance(&root, "ghost", released_port().await, "s").await.unwrap();
        assert_eq!(lookup_instance(&root, "ghost").await.unwrap(), None);
        // Accepts and never speaks HTTP: the secret must not go to a stranger.
        let silent = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        register_instance(&root, "hijacked", silent.local_addr().unwrap().port(), "s").await.unwrap();
        let begun = tokio::time::Instant::now();
        assert_eq!(lookup_instance(&root, "hijacked").await.unwrap(), None);
        assert!((ms(450)..ms(900)).contains(&begun.elapsed()), "{:?}", begun.elapsed());
        let other = peer("someone-else", answer(vec![])).await;
        register_instance(&root, "alpha", other.port, "s").await.unwrap();
        assert_eq!(lookup_instance(&root, "alpha").await.unwrap(), None);
        // `fetch` never connects to this port, so no Bot has ever seen a Bus there.
        let entry = BusRegistryEntry { port: 6667, pid: 1, secret: String::new(), updated_at: String::new(), extra: Default::default() };
        assert!(!is_instance_alive(&entry, None).await);
    });
}

fn entry(port: u16, pid: i64) -> Value {
    obj! { "port": port, "pid": pid, "secret": "s", "updatedAt": "2026-04-17T00:00:00.000Z" }
}

#[test]
fn prune_leaves_a_registration_made_during_its_probe() {
    run(async {
        let folder = Folder::new();
        let root = folder.path();
        // Holds the probe for its 500 ms without an answer.
        let silent = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        folder.write(".bus-registry.json", &json::stringify(&obj! { "instances": obj! { "alpha": entry(silent.local_addr().unwrap().port(), exited_pid()) } }));
        let started = root.clone();
        let prune = Promise::start(async move { prune_stale_instances(&started).await });
        let _probe = silent.accept().await.unwrap();
        let port = released_port().await;
        register_instance(&root, "alpha", port, "fresh").await.unwrap();
        // Registered while the probe was pending: no network under the lock.
        assert!(!prune.is_settled());
        assert_eq!(prune.await.unwrap(), 0);
        let found = read_registry(&root).await.unwrap().instances["alpha"].clone();
        assert_eq!((found.port, found.secret.as_str()), (port, "fresh"));
    });
}

#[test]
fn prune_removes_only_what_neither_answers_nor_lives() {
    run(async {
        let folder = Folder::new();
        let root = folder.path();
        let busy = peer("busy", answer(vec![])).await;
        busy.healthy.set(false);
        register_instance(&root, "busy", busy.port, "s").await.unwrap();
        assert_eq!(prune_stale_instances(&root).await.unwrap(), 0);
        assert_eq!(list_registered_instances(&root).await.unwrap().len(), 1);
        assert_eq!(list_active_instances(&root).await.unwrap(), []);
        assert_eq!(lookup_instance(&root, "busy").await.unwrap(), None);
        busy.healthy.set(true);
        assert_eq!(list_active_instances(&root).await.unwrap()[0].name, "busy");

        let answering = peer("answering", answer(vec![])).await;
        let (dead, port) = (exited_pid(), released_port().await);
        // The last id is no process id at all: unknown is not dead.
        let entries = obj! { "gone": entry(port, dead), "answering": entry(answering.port, dead), "own": entry(port, std::process::id().into()), "odd": entry(port, 1 << 40) };
        folder.write(".bus-registry.json", &json::stringify(&obj! { "instances": entries }));
        assert_eq!(prune_stale_instances(&root).await.unwrap(), 1);
        let names: Vec<String> = read_registry(&root).await.unwrap().instances.into_keys().collect();
        assert_eq!(names, ["answering", "own", "odd"]);
    });
}

#[test]
fn concurrent_registrations_are_all_kept() {
    run(async {
        let folder = Folder::new();
        let root = folder.path();
        let names: Vec<String> = (0..12).map(|index| format!("bot{index}")).collect();
        join_all(names.iter().map(|name| register_instance(&root, name, 9201, "s"))).await.into_iter().for_each(|result| result.unwrap());
        assert_eq!(read_registry(&root).await.unwrap().instances.len(), names.len());
    });
}

// --- server -----------------------------------------------------------------

struct Host {
    folder: Folder,
    server: BusServer,
    port: u16,
}

async fn host(handler: BusTalkHandler) -> Host {
    let folder = Folder::new();
    let state_dir = folder.bot("peer", r#"{"bus":{"peers":"*","secret":"test-only"}}"#);
    let server = create_bus_server("peer", state_dir, handler, None);
    let port = start_bus_server(&server, 0).await.unwrap();
    Host { folder, server, port }
}

fn held(release: &Deferred<()>, entered: &Rc<Cell<usize>>) -> BusTalkHandler {
    let (release, entered) = (release.promise(), entered.clone());
    Rc::new(move |_, _| {
        let (release, entered) = (release.clone(), entered.clone());
        Box::pin(async move {
            entered.set(entered.get() + 1);
            release.await?;
            Ok(success("ok"))
        })
    })
}

#[test]
fn a_ninth_talk_is_refused_and_a_delegation_waits_for_its_turn() {
    run(async {
        let (release, entered) = (Deferred::new(), Rc::new(Cell::new(0)));
        let host = host(held(&release, &entered)).await;
        let port = host.port;
        let active: Vec<Promise<(u16, Value)>> =
            (0..MAX_CONCURRENT_BUS_TALKS).map(|_| Promise::start(async move { Ok(post(port, task("held")).await) })).collect();
        until("all talks run", || entered.get() == MAX_CONCURRENT_BUS_TALKS).await;
        let (status, body) = post(port, task("one more")).await;
        assert_eq!((status, body.str_prop("errorCode"), body.bool_prop("retryable")), (503, Some("server_busy"), Some(true)));

        register_instance(&host.folder.path(), "peer", port, "test-only").await.unwrap();
        let delegated = Promise::start(delegate_to_instance(delegation(&host.folder)));
        sleep(ms(100)).await;
        assert_eq!(entered.get(), MAX_CONCURRENT_BUS_TALKS);
        release.resolve(());
        assert_eq!(delegated.await.unwrap().text, "ok");
        assert_eq!(entered.get(), MAX_CONCURRENT_BUS_TALKS + 1);
        for talk in active {
            assert_eq!(talk.await.unwrap().0, 200);
        }
        stop_bus_server(&host.server, BUS_SERVER_SHUTDOWN_TIMEOUT_MS).await;
    });
}

#[test]
fn the_handler_receives_the_whole_request() {
    run(async {
        let seen: Rc<RefCell<Vec<BusTalkRequest>>> = Rc::default();
        let requests = seen.clone();
        let host = host(Rc::new(move |request, _| {
            requests.borrow_mut().push(request);
            Box::pin(async { Ok(success("ok")) })
        }))
        .await;
        let (status, body) = post(host.port, obj! { "fromInstance": "work", "prompt": "hello", "depth": 0, "ext": obj! { "traceId": "abc123" } }).await;
        assert_eq!((status, body.i64_prop("protocolVersion")), (200, Some(BUS_PROTOCOL_VERSION)));
        let request = seen.borrow()[0].clone();
        assert_eq!((request.protocol_version, request.capabilities.clone()), (Some(1), None));
        assert_eq!(Value::Object(request.ext.unwrap()), obj! { "traceId": "abc123" });
        for body in [
            obj! { ..task("x").as_object().unwrap().clone(), "rogue": true },
            obj! { ..task("x").as_object().unwrap().clone(), "protocolVersion": 99 },
            obj! { ..task("x").as_object().unwrap().clone(), "depth": -1 },
        ] {
            let (status, answer) = post(host.port, body).await;
            assert_eq!((status, answer.str_prop("errorCode")), (400, Some("invalid_request")));
        }
        assert_eq!(seen.borrow().len(), 1);
    });
}

#[test]
fn a_caller_that_leaves_cancels_the_work_but_keeps_its_slot_until_it_ends() {
    run(async {
        let (cancelled, finish) = (Rc::new(Cell::new(0)), Deferred::<()>::new());
        let (count, done) = (cancelled.clone(), finish.promise());
        let host = host(Rc::new(move |request, signal| {
            let (count, done) = (count.clone(), done.clone());
            Box::pin(async move {
                if request.prompt == "leave" {
                    signal.cancelled().await;
                    count.set(count.get() + 1);
                    done.await?;
                }
                Ok(success("ok"))
            })
        }))
        .await;
        let port = host.port;
        let callers: Vec<_> = (0..MAX_CONCURRENT_BUS_TALKS).map(|_| tokio::task::spawn_local(async move { post(port, task("leave")).await })).collect();
        sleep(ms(100)).await;
        assert_eq!(cancelled.get(), 0);
        callers.iter().for_each(|caller| caller.abort());
        until("every talk is cancelled", || cancelled.get() == MAX_CONCURRENT_BUS_TALKS).await;
        // The engines are still stopping.
        assert_eq!(post(port, task("x")).await.0, 503);
        finish.resolve(());
        sleep(ms(20)).await;
        assert_eq!(post(port, task("x")).await.0, 200);
    });
}

/// A process that another test starts at this moment holds a copy of a closed listener until it runs its own program.
async fn until_refused(port: u16) {
    for _ in 0..200 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            return;
        }
        sleep(ms(10)).await;
    }
    panic!("port {port} is still open");
}

#[test]
fn stopping_waits_for_running_talks_only_so_long() {
    run(async {
        let (release, entered) = (Deferred::new(), Rc::new(Cell::new(0)));
        let host = host(held(&release, &entered)).await;
        let port = host.port;
        let mut idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        idle.write_all(b"GET /api/health HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        let mut chunk = [0; 1024];
        assert!(idle.read(&mut chunk).await.unwrap() > 0);
        let talk = Promise::start(async move { Ok(post(port, task("held")).await) });
        until("the talk runs", || entered.get() == 1).await;
        let stopping = stop_bus_server(&host.server, 5000);
        assert!(!host.server.is_listening());
        let stopped = Promise::start(async move {
            stopping.await;
            Ok(())
        });
        // The idle connection goes at once, the port is free, the talk goes on.
        assert_eq!(idle.read(&mut chunk).await.unwrap_or(0), 0);
        until_refused(port).await;
        assert!(!stopped.is_settled());
        release.resolve(());
        assert_eq!(talk.await.unwrap().0, 200);
        stopped.await.unwrap();
        // A second call has nothing to wait for.
        stop_bus_server(&host.server, 5000).await;
    });
    run(async {
        let cancelled = Rc::new(Cell::new(false));
        let seen = cancelled.clone();
        let host = host(Rc::new(move |_, signal| {
            let seen = seen.clone();
            Box::pin(async move {
                signal.cancelled().await;
                seen.set(true);
                Ok(success("late"))
            })
        }))
        .await;
        let mut stream = TcpStream::connect(("127.0.0.1", host.port)).await.unwrap();
        let body = json::stringify(&task("x"));
        stream
            .write_all(
                format!("POST /api/talk HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer test-only\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes(),
            )
            .await
            .unwrap();
        sleep(ms(50)).await;
        let begun = tokio::time::Instant::now();
        stop_bus_server(&host.server, 80).await;
        assert!((ms(75)..ms(400)).contains(&begun.elapsed()), "{:?}", begun.elapsed());
        until("the talk is cancelled", || cancelled.get()).await;
        assert_eq!(stream.read(&mut [0; 16]).await.unwrap_or(0), 0);
    });
}

#[test]
fn a_port_in_use_is_an_error() {
    run(async {
        let taken = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = taken.local_addr().unwrap().port();
        let server = create_bus_server("peer", "/nonexistent", Rc::new(|_, _| Box::pin(async { Ok(success("")) })), None);
        let error = start_bus_server(&server, port.into()).await.unwrap_err();
        assert_eq!((error.code(), error.message()), (Some("EADDRINUSE"), format!("listen EADDRINUSE: address already in use 127.0.0.1:{port}").as_str()));
        assert_eq!(start_bus_server(&server, 70_000).await.unwrap_err().code(), Some("ERR_SOCKET_BAD_PORT"));
        assert!(!server.is_listening());
    });
}

/// The limits of `http.createServer`, with the clock moved by hand.
#[test]
fn slow_clients_are_cut_off() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let server = create_bus_server("peer", "/nonexistent", Rc::new(|_, _| Box::pin(async { Ok(success("")) })), None);
        let port = start_bus_server(&server, 0).await.unwrap();
        for (sent, seconds, received) in [
            // Checked every 30 seconds from the start of the server.
            ("", 60..=90, "HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n"),
            ("GET /api/health HT", 60..=90, "HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n"),
            ("POST /api/talk HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nab", 300..=330, "HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n"),
            ("GET /x HTTP/1.0\r\nConnection: keep-alive\r\n\r\n", 6..=6, "HTTP/1.1 404 Not Found"),
        ] {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let begun = tokio::time::Instant::now();
            stream.write_all(sent.as_bytes()).await.unwrap();
            let mut text = String::new();
            stream.read_to_string(&mut text).await.unwrap();
            assert!(text.starts_with(received), "{sent:?}: {text:?}");
            assert!(seconds.contains(&begun.elapsed().as_secs()), "{sent:?}: {:?}", begun.elapsed());
        }
    });
}

// --- client -----------------------------------------------------------------

/// Registers a scripted peer and delegates one task to it.
async fn delegate(talk: Talk, change: impl FnOnce(&mut BusDelegateInput)) -> (Res<BusTalkResponse>, usize) {
    let folder = Folder::new();
    let peer = peer("peer", talk).await;
    register_instance(&folder.path(), "peer", peer.port, "test-only").await.unwrap();
    let mut input = delegation(&folder);
    change(&mut input);
    let result = delegate_to_instance(input).await;
    // Nothing is sent a second time later on.
    sleep(ms(20)).await;
    (result, peer.requests.get())
}

const DONE: &str = r#"{"success":true,"text":"中文🙂","fromInstance":"peer"}"#;

/// Writes the parts one after the other and then keeps the connection open.
fn parts(parts: &[&[u8]], pause: u64, close: bool) -> Talk {
    let parts: Vec<Vec<u8>> = parts.iter().map(|part| part.to_vec()).collect();
    Rc::new(move |mut stream| {
        let parts = parts.clone();
        Box::pin(async move {
            for part in parts {
                sleep(ms(pause)).await;
                if stream.write_all(&part).await.is_err() {
                    return;
                }
            }
            if !close {
                let _ = stream.read(&mut [0; 16]).await;
            }
        })
    })
}

#[test]
fn answers_of_any_shape_and_speed_are_read() {
    run(async {
        let (result, requests) = delegate(parts(&[&http("200 OK", DONE)], 120, true), |_| {}).await;
        assert_eq!((result.unwrap().text.as_str(), requests), ("中文🙂", 1));
        // A character split over two chunks, and no length.
        let split = DONE.find('文').unwrap() + 1;
        let (first, second) = DONE.as_bytes().split_at(split);
        let chunk = |bytes: &[u8]| [format!("{:x}\r\n", bytes.len()).as_bytes(), bytes, b"\r\n"].concat();
        let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        let (result, _) = delegate(parts(&[head, &chunk(first), &chunk(second), b"0\r\n\r\n"], 5, true), |_| {}).await;
        assert_eq!(result.unwrap().text, "中文🙂");
        let (result, _) = delegate(parts(&[b"HTTP/1.1 200 OK\r\n\r\n", DONE.as_bytes()], 5, true), |_| {}).await;
        assert_eq!(result.unwrap().text, "中文🙂");
    });
}

#[test]
fn the_deadline_covers_the_whole_exchange_and_nothing_is_sent_again() {
    run(async {
        let partial: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"success\":";
        for talk in [parts(&[], 0, false), parts(&[partial], 0, false)] {
            let (result, requests) = delegate(talk, |input| input.timeout_ms = Some(400)).await;
            let error = assert_error(result, "timeout", false);
            assert_eq!(error.message(), "Delegation to \"peer\" timed out after 1 seconds");
            assert_eq!(requests, 1);
        }
        let abort = AbortController::new();
        let signal = abort.signal();
        tokio::task::spawn_local(async move {
            sleep(ms(400)).await;
            abort.abort();
        });
        let (result, requests) = delegate(parts(&[partial], 0, false), |input| input.abort_signal = Some(signal)).await;
        assert_error(result, "cancelled", false);
        assert_eq!(requests, 1);
    });
}

#[test]
fn a_cancelled_delegation_sends_nothing() {
    run(async {
        let abort = AbortController::new();
        abort.abort();
        let (result, requests) = delegate(answer(http("200 OK", DONE)), |input| input.abort_signal = Some(abort.signal())).await;
        assert_error(result, "cancelled", false);
        assert_eq!(requests, 0);

        // Cancelled during the health check, which then fails.
        let folder = Folder::new();
        let silent = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        register_instance(&folder.path(), "peer", silent.local_addr().unwrap().port(), "s").await.unwrap();
        let abort = AbortController::new();
        let delegated = Promise::start(delegate_to_instance(BusDelegateInput { abort_signal: Some(abort.signal()), ..delegation(&folder) }));
        let probe = silent.accept().await.unwrap();
        abort.abort();
        drop(probe);
        assert_error(delegated.await, "cancelled", false);
    });
}

#[test]
fn broken_answers_are_never_retried() {
    run(async {
        let reset: Talk = Rc::new(|stream| Box::pin(async move { drop(stream) }));
        let cut = b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{";
        let declared = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", 32 * 1024 * 1024);
        let endless = [b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), vec![b' '; MAX_BUS_RESPONSE_BYTES + 1]].concat();
        for (talk, code) in [
            (reset, "connection_lost"),
            (parts(&[cut], 0, true), "connection_lost"),
            (parts(&[b"no http at all\r\n\r\n"], 0, true), "connection_lost"),
            (answer(http("200 OK", "not-json")), "invalid_response"),
            (answer(http("502 Bad Gateway", "<html>")), "invalid_response"),
            (answer(http("200 OK", r#"{"text":"oops","fromInstance":"peer"}"#)), "invalid_response"),
            (answer(http("404 Not Found", DONE)), "invalid_response"),
            (answer(http("408 Request Timeout", DONE)), "invalid_response"),
            (answer(http("500 Internal Server Error", DONE)), "invalid_response"),
            // `Location` is not followed.
            (answer(b"HTTP/1.1 302 Found\r\nLocation: /api/health\r\nContent-Length: 0\r\n\r\n".to_vec()), "invalid_response"),
            (parts(&[declared.as_bytes()], 0, false), "response_too_large"),
            (answer(endless), "response_too_large"),
        ] {
            let (result, requests) = delegate(talk, |_| {}).await;
            assert_error(result, code, false);
            assert_eq!(requests, 1, "{code}");
        }
        let refused = r#"{"success":false,"text":"","fromInstance":"other","error":"Budget exhausted","errorCode":"budget_exhausted","retryable":true}"#;
        let error = assert_error(delegate(answer(http("200 OK", refused)), |_| {}).await.0, "budget_exhausted", true);
        assert_eq!((error.message(), error.get_str("fromInstance").as_deref()), ("Budget exhausted", Some("other")));
        let error = assert_error(delegate(answer(http("500 X", r#"{"success":false}"#)), |_| {}).await.0, "unknown", false);
        assert_eq!((error.message(), error.get_str("fromInstance").as_deref()), ("Delegation to \"peer\" failed", Some("peer")));
    });
}

#[test]
fn what_is_refused_before_sending() {
    run(async {
        let config = |change: fn(&mut BusDelegateInput)| delegate(answer(http("200 OK", DONE)), change);
        let (result, requests) = config(|input| input.target_instance = "stranger".into()).await;
        let error = assert_error(result, "peer_not_allowed", false);
        assert_eq!((error.message(), error.get("fromInstance"), requests), ("Instance \"stranger\" is not in the peer list", None, 0));
        let error = assert_error(config(|input| input.depth = 3).await.0, "max_depth_exceeded", false);
        assert_eq!(error.message(), "Max delegation depth (3) exceeded");
        assert_error(config(|input| input.state_dir.push_str("-other")).await.0, "bus_disabled", false);
        let (result, requests) = config(|input| input.prompt = "x".repeat(MAX_BODY_BYTES + 1)).await;
        let error = assert_error(result, "request_too_large", false);
        assert_eq!((error.message(), requests), ("Delegation to \"peer\" exceeds the 262144-byte request limit", 0));

        let folder = Folder::new();
        let error = assert_error(delegate_to_instance(delegation(&folder)).await, "instance_unavailable", true);
        assert_eq!((error.message(), error.get("fromInstance")), ("Instance \"peer\" is not running or not registered on the bus", None));
    });
}

#[test]
fn a_connection_refused_after_the_health_check_may_be_tried_again() {
    run(async {
        let folder = Folder::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        register_instance(&folder.path(), "peer", listener.local_addr().unwrap().port(), "s").await.unwrap();
        tokio::task::spawn_local(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let port = listener.local_addr().unwrap().port();
            drop(listener);
            until_refused(port).await;
            let _ = stream.read(&mut [0; 4096]).await;
            stream.write_all(&http("200 OK", r#"{"kind":"cc-telegram-bridge","instance":"peer","status":"ok"}"#)).await.unwrap();
        });
        let error = assert_error(delegate_to_instance(delegation(&folder)).await, "instance_unavailable", true);
        assert_eq!((error.message(), error.get_str("fromInstance").as_deref()), ("Delegation to \"peer\" could not reach the bus server", Some("peer")));
    });
}

#[test]
fn only_a_refused_admission_is_repeated() {
    let busy = |from: &str, code: &str, retryable: bool| {
        format!(r#"{{"success":false,"fromInstance":"{from}","error":"busy","errorCode":"{code}","retryable":{retryable},"protocolVersion":1}}"#)
    };
    run(async {
        for (status, body, code, retryable, count) in [
            ("503 X", busy("peer", "server_busy", true), "server_busy", true, 4),
            ("200 OK", busy("peer", "server_busy", true), "server_busy", true, 1),
            ("503 X", busy("peer", "server_busy", false), "server_busy", false, 1),
            ("503 X", busy("peer", "internal_error", true), "internal_error", true, 1),
            ("503 X", busy("other", "server_busy", true), "server_busy", true, 1),
        ] {
            let begun = tokio::time::Instant::now();
            let (result, requests) = delegate(answer(http(status, &body)), |_| {}).await;
            assert_error(result, code, retryable);
            assert_eq!(requests, count, "{status} {body}");
            // 200, 400 and 800 ms between the four attempts.
            assert_eq!(begun.elapsed() >= ms(1400), count == 4, "{:?}", begun.elapsed());
        }
        let (result, requests) = delegate(answer(http("503 X", &busy("peer", "server_busy", true))), |input| input.timeout_ms = Some(100)).await;
        assert_error(result, "timeout", false);
        assert_eq!(requests, 1);
        // The permission is checked again before each attempt.
        for (config, code) in [(r#"{"bus":{"peers":["another"]}}"#, "peer_not_allowed"), ("{}", "bus_disabled")] {
            let body = http("503 X", &busy("peer", "server_busy", true));
            let state_dir: Rc<RefCell<String>> = Rc::default();
            let dir = state_dir.clone();
            let talk: Talk = Rc::new(move |stream| {
                std::fs::write(format!("{}/config.json", dir.borrow()), config).unwrap();
                answer(body.clone())(stream)
            });
            let (result, requests) = delegate(talk, |input| *state_dir.borrow_mut() = input.state_dir.clone()).await;
            assert_error(result, code, false);
            assert_eq!(requests, 1);
        }
        let abort = AbortController::new();
        let (signal, body) = (abort.signal(), http("503 X", &busy("peer", "server_busy", true)));
        let talk: Talk = Rc::new(move |stream| {
            let abort = abort.clone();
            let answered = answer(body.clone())(stream);
            Box::pin(async move {
                answered.await;
                abort.abort();
            })
        });
        let (result, requests) = delegate(talk, |input| input.abort_signal = Some(signal)).await;
        assert_error(result, "cancelled", false);
        assert_eq!(requests, 1);
    });
}

/// A cancelled delegation reaches the other Bot, which then stops its engine.
#[test]
fn cancelling_reaches_the_other_side() {
    run(async {
        let (started, stopped) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let (begin, end) = (started.clone(), stopped.clone());
        let host = host(Rc::new(move |_, signal| {
            let (begin, end) = (begin.clone(), end.clone());
            Box::pin(async move {
                begin.set(true);
                signal.cancelled().await;
                end.set(true);
                Ok(success(""))
            })
        }))
        .await;
        register_instance(&host.folder.path(), "peer", host.port, "test-only").await.unwrap();
        let abort = AbortController::new();
        let delegated = Promise::start(delegate_to_instance(BusDelegateInput { abort_signal: Some(abort.signal()), ..delegation(&host.folder) }));
        until("the task runs", || started.get()).await;
        abort.abort();
        let begun = tokio::time::Instant::now();
        assert_error(delegated.await, "cancelled", false);
        until("the task is stopped", || stopped.get()).await;
        assert!(begun.elapsed() < ms(200), "{:?}", begun.elapsed());
    });
}

#[test]
fn the_default_deadline_is_long_and_can_be_changed() {
    assert_eq!(DEFAULT_DELEGATION_TIMEOUT_MS, 30 * 60_000);
    assert_eq!(parse_delegation_timeout_ms(None), DEFAULT_DELEGATION_TIMEOUT_MS);
    assert_eq!(parse_delegation_timeout_ms(Some("120000")), 120_000);
}

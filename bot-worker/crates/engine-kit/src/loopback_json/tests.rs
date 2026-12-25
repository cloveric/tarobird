use super::fake::{Answer, LoopbackServer};
use super::*;
use std::rc::Rc;
use tb_js::{AbortController, Promise};

fn run(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        tokio::time::timeout(std::time::Duration::from_secs(20), work).await.expect("the test hangs");
    });
}

async fn ask(port: u16, signal: &AbortSignal) -> Res<LoopbackReply> {
    let body = json!({ "text": "ein Titel · 标题" });
    post_loopback_json(LoopbackJson { port, path: "/route", body: &body, headers: &[("x-token", "synthetic")], signal }).await
}

#[test]
fn posts_once_and_reads_the_reply() {
    run(async {
        let never = AbortController::new().signal();
        let server = LoopbackServer::start(|_| Answer::Reply(418, "{\"_tag\":\"Teapot\"}".into()));
        let reply = ask(server.port, &never).await.unwrap();
        assert_eq!((reply.status, reply.is_tagged("Teapot"), reply.is_tagged("teapot")), (418, true, false));
        let asked = server.asked();
        assert_eq!(asked.len(), 1);
        assert_eq!((asked[0].path.as_str(), &asked[0].body), ("/route", &json!({ "text": "ein Titel · 标题" })));
        let header = |name: &str| asked[0].headers[name].clone();
        assert_eq!((header("x-token"), header("content-type"), header("connection")), ("synthetic".into(), "application/json".into(), "close".into()));
        for text in ["[1]", "null", "no json", ""] {
            assert_eq!(LoopbackReply { status: 200, text: text.into() }.object(), None);
        }
    });
}

#[test]
fn follows_no_redirect_and_repeats_nothing() {
    run(async {
        let never = AbortController::new().signal();
        let other = LoopbackServer::start(|_| Answer::Reply(200, "{}".into()));
        let place = other.port;
        let server = LoopbackServer::start(move |_| {
            Answer::Raw(format!("HTTP/1.1 307 Elsewhere\r\nlocation: http://127.0.0.1:{place}/route\r\ncontent-length: 0\r\n\r\n"))
        });
        assert_eq!(ask(server.port, &never).await.unwrap().status, 307);
        assert_eq!((server.asked().len(), other.asked().len()), (1, 0));

        // Closed without an answer.
        let silent = LoopbackServer::start(|_| Answer::Raw(String::new()));
        ask(silent.port, &never).await.unwrap_err();
        assert_eq!(silent.asked().len(), 1);
    });
}

#[test]
fn refuses_a_reply_that_is_cut_off_or_too_large() {
    run(async {
        let never = AbortController::new().signal();
        let cut = LoopbackServer::start(|_| Answer::Raw("HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\n{}".into()));
        assert_eq!(ask(cut.port, &never).await.unwrap_err().message(), "Loopback reply was cut off");
        let largest = LoopbackServer::start(|_| Answer::Reply(200, "x".repeat(MAX_REPLY_BYTES)));
        assert_eq!(ask(largest.port, &never).await.unwrap().text.len(), MAX_REPLY_BYTES);
        let large = LoopbackServer::start(|_| Answer::Reply(200, "x".repeat(MAX_REPLY_BYTES + 1)));
        assert_eq!(ask(large.port, &never).await.unwrap_err().message(), "Loopback reply is too large");
    });
}

#[test]
fn ends_with_the_signal_and_asks_nothing_after_it() {
    run(async {
        let (server, stop) = (Rc::new(LoopbackServer::start(|_| Answer::Never)), AbortController::new());
        let asking = Promise::start({
            let (port, signal) = (server.port, stop.signal());
            async move { ask(port, &signal).await }
        });
        while server.asked().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        stop.abort_with(JsError::new("stopped"));
        assert_eq!(asking.await.unwrap_err().message(), "stopped");
        assert_eq!(ask(server.port, &stop.signal()).await.unwrap_err().message(), "stopped");
        assert_eq!(server.asked().len(), 1);
    });
}

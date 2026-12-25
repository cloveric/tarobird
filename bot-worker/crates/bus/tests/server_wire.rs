//! Sends the same bytes to the server as `bot-worker/vectors/bus-http.ts` sent
//! to the original one, and compares every byte that comes back.
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use support::{Folder, run};
use tb_bus::bus_handler::BusTalkHandler;
use tb_bus::bus_server::{create_bus_server, start_bus_server, stop_bus_server};
use tb_core_api::BusTalkResponse;
use tb_js::json::ValueExt;
use tb_js::{JsError, Value, json, re};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep};

fn latin1(text: &str) -> Vec<u8> {
    let long = re!(r"<([xa])\*(\d+)>").replace_all_with(text, |found| found.at(1).repeat(found.at(2).parse().unwrap()));
    long.chars().map(|ch| u8::try_from(u32::from(ch)).unwrap()).collect()
}

fn handler(calls: Rc<RefCell<Vec<String>>>) -> BusTalkHandler {
    Rc::new(move |request, signal| {
        let calls = calls.clone();
        Box::pin(async move {
            calls.borrow_mut().push(format!("start {}", request.prompt));
            signal.on_abort(move |_| calls.borrow_mut().push("aborted".into())).forget();
            let response = BusTalkResponse { success: true, from_instance: Some("me".into()), ..Default::default() };
            Ok(match request.prompt.as_str() {
                prompt if prompt.starts_with("fail") => return Err(JsError::new("boom 你")),
                "invalid" => BusTalkResponse { success: true, text: "x".into(), error_code: Some(String::new()), ..Default::default() },
                "error" => BusTalkResponse {
                    error: Some("e".into()),
                    error_code: Some("x".into()),
                    retryable: Some(true),
                    duration_ms: Some(1.5),
                    ..Default::default()
                },
                prompt => {
                    match prompt {
                        "sleep" => sleep(Duration::from_millis(100)).await,
                        "hang" => drop(signal.cancelled().await),
                        _ => {}
                    }
                    BusTalkResponse { text: prompt.to_uppercase(), ..response }
                }
            })
        })
    })
}

/// The status names the process, and its length depends on the digits of that
/// number, which was another one in the recording.
fn with_this_process(received: &str) -> String {
    re!(r#"Content-Length: \d+((?:\r\n[^\r]+)*\r\n\r\n)(\{[^{}]*"pid":)0(,[^{}]*\}|\})"#).replace_all_with(received, |found| {
        let (head, before, after) = (found.at(1), found.at(2), found.at(3));
        let digits = std::process::id().to_string().len();
        format!("Content-Length: {}{head}{before}0{after}", before.chars().count() + digits + after.chars().count())
    })
}

async fn check(folder: &Folder, case: &Value) -> Result<(), String> {
    let calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let state_dir = format!("{}/{}", folder.path(), case.str_prop("where").unwrap());
    let server = create_bus_server("me", state_dir, handler(calls.clone()), None);
    let port = start_bus_server(&server, 0).await.unwrap();
    let (mut reader, mut writer) = TcpStream::connect(("127.0.0.1", port)).await.unwrap().into_split();
    let (received, closed): (Rc<RefCell<Vec<u8>>>, Rc<Cell<bool>>) = Default::default();
    let (output, ended) = (received.clone(), closed.clone());
    let reading = tokio::task::spawn_local(async move {
        let mut chunk = [0; 4096];
        while let Ok(count @ 1..) = reader.read(&mut chunk).await {
            output.borrow_mut().extend_from_slice(&chunk[..count]);
        }
        ended.set(true);
    });
    let expected = (
        with_this_process(case.str_prop("received").unwrap()),
        case.bool_prop("closed").unwrap(),
        case.arr_prop("calls").unwrap().iter().map(|call| call.as_str().unwrap().to_owned()).collect::<Vec<_>>(),
    );
    let starts = |calls: &[String]| calls.iter().filter(|call| call.starts_with("start ")).count();
    let steps = case.arr_prop("steps").unwrap();
    for (at, step) in steps.iter().enumerate() {
        match &step[0] {
            Value::Null => writer.shutdown().await.unwrap_or_default(),
            Value::Number(ms) => {
                sleep(Duration::from_millis(ms.as_u64().unwrap())).await;
                // A client that leaves after a pause leaves a running request. On
                // a busy computer the pause alone does not make sure of that.
                let leaves = steps.get(at + 1).is_some_and(|next| next[0].is_null());
                let give_up = Instant::now() + Duration::from_secs(3);
                while leaves && starts(&calls.borrow()) < starts(&expected.2) && Instant::now() < give_up {
                    sleep(Duration::from_millis(5)).await;
                }
            }
            text => {
                let bytes = latin1(text.as_str().unwrap());
                let size = step.get(1).and_then(Value::as_u64).map(|size| size as usize);
                for part in bytes.chunks(size.unwrap_or(bytes.len())) {
                    let _ = writer.write_all(part).await;
                    if size.is_some() {
                        sleep(Duration::from_millis(1)).await;
                    }
                }
            }
        }
    }
    let state = || {
        let received: String = received.borrow().iter().map(|byte| char::from(*byte)).collect();
        let received = re!(r"Date: \w{3}, \d\d \w{3} \d{4} \d\d:\d\d:\d\d GMT").replace_all(&received, "Date: <now>");
        let received = re!(r#""pid":\d+"#).replace_all(&received, "\"pid\":0");
        (received, closed.get(), calls.borrow().clone())
    };
    let give_up = Instant::now() + Duration::from_secs(3);
    // When the client leaves together with its request, the network decides
    // whether the server sees the request before the end. Then it starts and
    // stops it like the request of a client that leaves later.
    let mut seen_first = expected.clone();
    if case.str_prop("name") == Some("client leaves with its request") {
        seen_first.2 = vec!["start hang".to_owned(), "aborted".to_owned()];
    }
    let matches = || state() == expected || state() == seen_first;
    while !matches() && Instant::now() < give_up {
        sleep(Duration::from_millis(5)).await;
    }
    // Nothing more may follow either.
    sleep(Duration::from_millis(30)).await;
    let result = if matches() { Ok(()) } else { Err(format!("{}\n  expected {expected:?}\n  got      {:?}", case["name"], state())) };
    reading.abort();
    stop_bus_server(&server, 0).await;
    result
}

#[test]
fn every_byte_matches() {
    let cases = json::parse(include_str!("../../../vectors/bus-http.json")).unwrap();
    let cases = cases.as_array().unwrap();
    assert!(cases.len() > 70);
    let folder = Folder::new();
    folder.bot("open", r#"{"engine":"codex","bus":{"peers":["peer"],"secret":"sécret","maxDepth":2}}"#);
    folder.bot("off", r#"{"engine":"codex"}"#);
    let wrong: Vec<String> = run(futures_util::future::join_all(cases.iter().map(|case| check(&folder, case)))).into_iter().filter_map(Result::err).collect();
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
}

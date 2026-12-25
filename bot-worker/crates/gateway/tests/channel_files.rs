//! Pictures and attachments of the real channel, against a scripted Hub that
//! also stores files.
mod support;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use bytes::Bytes;
use support::{Bot, Hub, Link, message, run};
use tb_core_api::{CoreChannel, ServiceRuntime};
use tb_delivery::delivery::{DeliverResponse, deliver_core_response};
use tb_gateway::channel::GatewayChannel;
use tb_js::json::ValueExt;
use tb_js::{Value, json, obj};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};

/// The files of the Hub and every request for them, such as `POST uploads`.
#[derive(Default)]
struct Files {
    stored: RefCell<BTreeMap<String, Vec<u8>>>,
    asked: RefCell<Vec<String>>,
}

impl Files {
    fn answer(&self, method: &str, path: &str, body: &[u8]) -> Option<Vec<u8>> {
        self.asked.borrow_mut().push(format!("{method} {path}"));
        let mut stored = self.stored.borrow_mut();
        let steps: Vec<&str> = path.split('/').collect();
        Some(match (method, steps.as_slice()) {
            ("POST", ["uploads"]) => {
                let id = format!("att_{}", stored.len() + 1);
                stored.insert(id.clone(), Vec::new());
                format!(r#"{{"id":"{id}"}}"#).into()
            }
            ("GET", ["uploads", _]) => r#"{"complete":false,"chunks":[]}"#.into(),
            ("PUT", ["uploads", id, _]) => {
                stored.get_mut(*id)?.extend_from_slice(body);
                "{}".into()
            }
            ("POST", ["uploads", _, "complete"]) => "{}".into(),
            ("GET", ["attachments", id]) => stored.get(*id)?.clone(),
            _ => return None,
        })
    }

    async fn serve(&self, mut stream: TcpStream) {
        let mut read = Vec::new();
        let (head, length) = loop {
            if let Some(end) = read.windows(4).position(|part| part == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&read[..end]).into_owned();
                let length = head.lines().find_map(|line| line.to_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
                if read.len() >= end + 4 + length {
                    read.drain(..end + 4);
                    break (head, length);
                }
            }
            if stream.read_buf(&mut read).await.unwrap() == 0 {
                return;
            }
        };
        let mut words = head.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap().trim_start_matches("/api/instance/"));
        let answer = self.answer(method, path, &read[..length]);
        let status = if answer.is_some() { "200 OK" } else { "404 Not Found" };
        let body = answer.unwrap_or_default();
        let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        stream.write_all(&[head.as_bytes(), &body].concat()).await.unwrap();
    }
}

struct Fixture {
    _hub: Hub,
    bot: Bot,
    channel: GatewayChannel,
    files: Rc<Files>,
    /// The parameters of every published message.
    published: Rc<RefCell<Vec<Value>>>,
}

fn known_message(id: &str) -> Value {
    let image = |id: &str| json!({ "type": "image", "attachmentId": id });
    let nested = json!({ "type": "card", "elements": [{ "type": "columns", "children": [{ "type": "image", "attachmentId": "in_card" }] }] });
    let (conversation, reply_to, blocks) = match id {
        "asks" => ("conv", Some("quoted"), json!([{ "type": "text", "text": "Look" }, image("own"), nested])),
        "quoted" => ("conv", None, json!([image("in_quote")])),
        "asks_abroad" => ("conv", Some("abroad"), json!([])),
        _ => ("other", None, json!([image("in_other")])),
    };
    obj! {
        "id": id, "conversationId": conversation, "authorId": "owner", "authorType": "user", "blocks": blocks, "status": "complete",
        "version": 1, "createdAt": 1, "replyTo" ?: reply_to
    }
}

async fn connect(capabilities: &'static [&'static str]) -> Fixture {
    let published: Rc<RefCell<Vec<Value>>> = Rc::default();
    let seen = published.clone();
    let hub = Hub::start(move |link: &Link, frame| match (frame.str_prop("type"), frame.str_prop("method")) {
        (Some("instance.hello"), _) => link.ready(capabilities),
        (_, Some("publish")) => {
            let mut message = frame["params"].clone();
            seen.borrow_mut().push(message.clone());
            for (key, value) in [("authorId", json!("bot")), ("authorType", json!("bot")), ("createdAt", json!(1))] {
                message[key] = value;
            }
            link.answer(&frame, message);
        }
        (_, Some("fetch")) => link.answer(&frame, known_message(frame["params"].str_prop("messageId").unwrap())),
        (_, Some("conversation")) => {
            let conversation = json!({
                "id": "conv", "type": "direct", "title": "Chat", "ownerId": "owner", "botIds": ["bot"], "archived": false, "createdAt": 1
            });
            link.answer(&frame, conversation);
        }
        _ => {}
    })
    .await;
    // The files and the socket have the same address.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/instance", listener.local_addr().unwrap());
    let (files, socket): (Rc<Files>, String) = (Rc::default(), hub.url.trim_start_matches("ws://").trim_end_matches("/instance").to_owned());
    let served = files.clone();
    tokio::task::spawn_local(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (files, socket) = (served.clone(), socket.clone());
            tokio::task::spawn_local(async move {
                let mut start = [0; 13];
                while stream.peek(&mut start).await.unwrap_or(13) < 13 {
                    tokio::task::yield_now().await;
                }
                if &start == b"GET /instance" {
                    let _ = copy_bidirectional(&mut stream, &mut TcpStream::connect(socket).await.unwrap()).await;
                } else {
                    files.serve(stream).await;
                }
            });
        }
    });
    let bot = Bot::new(&url);
    let channel = GatewayChannel::new(bot.transport.clone()).unwrap();
    bot.ready().await;
    Fixture { _hub: hub, bot, channel, files, published }
}

#[test]
fn pictures_of_an_answer_arrive_as_one_card_with_their_titles() {
    run(async {
        let f = connect(&[]).await;
        // A picture belongs to the conversation of the running turn.
        let error = f.channel.upload_image(Bytes::from("x")).await.unwrap_err();
        assert_eq!((message(&error), f.files.asked.borrow().len()), ("image_upload_requires_conversation", 0));

        let workspace = format!("{}/workspace", f.bot.directory);
        std::fs::create_dir_all(&workspace).unwrap();
        for name in ["one", "two"] {
            std::fs::write(format!("{workspace}/{name}.png"), name).unwrap();
        }
        let text = format!("P1 Plan\n[send-image:{workspace}/one.png]\n\n[send-image:{workspace}/two.png]");
        let input = DeliverResponse::new(Rc::new(f.channel.clone()), ServiceRuntime::new(None), "conv", text, f.bot.directory.as_str());
        let done = f.channel.in_conversation("conv", deliver_core_response(input)).await.unwrap();
        assert!(done.ok);
        let stored = f.files.stored.borrow();
        assert_eq!((stored["att_1"].as_slice(), stored["att_2"].as_slice()), (&b"one"[..], &b"two"[..]));
        let published = f.published.borrow();
        let card = &published[0]["blocks"][0];
        let shown: Vec<_> =
            card.arr_prop("elements").unwrap().iter().map(|element| (element.str_prop("type").unwrap(), element.str_prop("attachmentId"))).collect();
        assert_eq!((card.str_prop("type"), shown), (Some("card"), vec![("markdown", None), ("image", Some("att_1")), ("image", Some("att_2"))]));
        assert_eq!(card["elements"][0]["text"], "P1 Plan");
    });
}

#[test]
fn an_attachment_is_given_only_for_its_own_message_or_the_quoted_one() {
    run(async {
        let f = connect(&[]).await;
        for id in ["own", "in_card", "in_quote", "in_other", "unrelated"] {
            f.files.stored.borrow_mut().insert(id.into(), id.into());
        }
        for (message_id, id, given) in [
            ("asks", "own", true),
            ("asks", "in_card", true),
            ("asks", "in_quote", true),
            ("asks", "unrelated", false),
            ("quoted", "own", false),
            ("asks_abroad", "in_other", false),
        ] {
            let found = f.channel.download_message_resource(message_id, id).await;
            let expected = if given { Ok(Bytes::from(id)) } else { Err("resource_not_in_message".to_owned()) };
            assert_eq!(found.map_err(|error| error.message().to_owned()), expected, "{message_id} {id}");
        }
        // What is refused is not even fetched.
        assert_eq!(*f.files.asked.borrow(), ["GET attachments/own", "GET attachments/in_card", "GET attachments/in_quote"]);
    });
}

#[test]
fn live_cards_of_background_work_need_both_capabilities() {
    run(async {
        let sets: [(&[&str], bool); 4] = [(&[], false), (&["runs.v1"], false), (&["runs.scopes.v1"], false), (&["runs.v1", "runs.scopes.v1"], true)];
        for (capabilities, shown) in sets {
            assert_eq!(connect(capabilities).await.channel.supports_scoped_run_presentation(), shown, "{capabilities:?}");
        }
    });
}

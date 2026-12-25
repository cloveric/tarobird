//! A scripted Hub on a real socket and a Bot connected to it.
#![allow(dead_code, reason = "every test file uses a part of it")]
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tb_gateway::transport::{GatewayTransport, GatewayTransportOptions};
use tb_js::json::ValueExt;
use tb_js::{JsError, Value, json, obj};
use tb_protocol::fragments_node::node_frame_reader;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// What the scripted Hub does with one frame from the Bot.
pub type Script = Rc<dyn Fn(&Link, Value)>;

enum Order {
    Send(String),
    Close,
    /// Stop reading: neither frames nor pings are answered any more until the
    /// connection is closed.
    Freeze,
}

/// One accepted connection, numbered from 1.
#[derive(Clone)]
pub struct Link {
    pub index: usize,
    orders: mpsc::UnboundedSender<Order>,
}

impl Link {
    pub fn send(&self, value: Value) {
        let _ = self.orders.send(Order::Send(json::stringify(&value)));
    }
    pub fn raw(&self, text: String) {
        let _ = self.orders.send(Order::Send(text));
    }
    pub fn close(&self) {
        let _ = self.orders.send(Order::Close);
    }
    pub fn freeze(&self) {
        let _ = self.orders.send(Order::Freeze);
    }
    pub fn ready(&self, capabilities: &[&str]) {
        self.send(obj! { "v": 1, "type": "instance.ready", "capabilities": capabilities });
    }
    pub fn answer(&self, frame: &Value, result: Value) {
        self.send(obj! { "v": 1, "type": "instance.result", "id": frame["id"], "result": result });
    }
}

pub struct Hub {
    pub url: String,
    pub links: Rc<RefCell<Vec<Link>>>,
    pub pings: Rc<Cell<usize>>,
}

impl Hub {
    pub async fn start(script: impl Fn(&Link, Value) + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/instance", listener.local_addr().unwrap());
        let links: Rc<RefCell<Vec<Link>>> = Rc::default();
        let pings: Rc<Cell<usize>> = Rc::default();
        let (script, accepted, counted): (Script, _, _) = (Rc::new(script), links.clone(), pings.clone());
        tokio::task::spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (orders, mut received) = mpsc::unbounded_channel();
                let link = Link { index: accepted.borrow().len() + 1, orders };
                accepted.borrow_mut().push(link.clone());
                let (script, counted) = (script.clone(), counted.clone());
                tokio::task::spawn_local(async move {
                    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else { return };
                    let mut reader = node_frame_reader();
                    loop {
                        tokio::select! {
                            biased;
                            order = received.recv() => match order {
                                Some(Order::Send(text)) => { let _ = socket.send(Message::text(text)).await; }
                                Some(Order::Freeze) => {
                                    while !matches!(received.recv().await, Some(Order::Close) | None) {}
                                    return;
                                }
                                Some(Order::Close) | None => return,
                            },
                            message = socket.next() => match message {
                                Some(Ok(Message::Text(text))) => {
                                    if let Some(frame) = reader.read(text.as_str()).unwrap() { script(&link, frame); }
                                }
                                Some(Ok(Message::Ping(_))) => counted.set(counted.get() + 1),
                                Some(Ok(_)) => {}
                                _ => return,
                            },
                        }
                    }
                });
            }
        });
        Self { url, links, pings }
    }

    pub fn connections(&self) -> usize {
        self.links.borrow().len()
    }

    pub fn link(&self, index: usize) -> Link {
        self.links.borrow()[index - 1].clone()
    }
}

pub struct Bot {
    pub transport: GatewayTransport,
    pub warnings: Rc<RefCell<Vec<String>>>,
    pub boots: Rc<Cell<usize>>,
    pub directory: String,
}

impl Bot {
    pub fn new(url: &str) -> Self {
        Self::with(url, "codex", None)
    }

    pub fn with(url: &str, engine: &str, saved: Option<&[Value]>) -> Self {
        let directory = std::env::temp_dir().join(format!("tb-gateway-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&directory).unwrap();
        if let Some(requests) = saved {
            std::fs::write(directory.join("gateway-outbox.json"), json::stringify(&obj! { "requests": requests })).unwrap();
        }
        let warnings: Rc<RefCell<Vec<String>>> = Rc::default();
        let warned = warnings.clone();
        let directory = directory.to_string_lossy().into_owned();
        let transport = GatewayTransport::new(GatewayTransportOptions {
            url: url.into(),
            bot_id: "bot".into(),
            secret: "fixture".into(),
            state_dir: directory.clone(),
            engine: Some(engine.into()),
            model: Some("last-known".into()),
            effort: None,
            engine_quota_account_match: false,
            external_route_alert_unconfigured: false,
            host_bound: false,
            on_warning: Some(Rc::new(move |code| warned.borrow_mut().push(code.to_owned()))),
        })
        .unwrap();
        let boots: Rc<Cell<usize>> = Rc::default();
        let booted = boots.clone();
        transport.on_boot(move || {
            booted.set(booted.get() + 1);
            Box::pin(async { Ok(()) })
        });
        Self { transport, warnings, boots, directory }
    }

    pub fn outbox(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(format!("{}/gateway-outbox.json", self.directory)).unwrap();
        json::parse(&text).unwrap()["requests"].as_array().unwrap().clone()
    }

    pub async fn ready(&self) {
        self.transport.connect().await.unwrap();
        until("boot", || self.boots.get() == 1).await;
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

pub async fn until(what: &str, check: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub fn run(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, test);
}

pub fn message(error: &JsError) -> &str {
    error.message()
}

/// Answers the hello and every request.
pub fn obliging(capabilities: &'static [&'static str]) -> impl Fn(&Link, Value) + 'static {
    move |link, frame| match frame.str_prop("type") {
        Some("instance.hello") => link.ready(capabilities),
        Some("instance.request") => link.answer(&frame, Value::Null),
        _ => {}
    }
}

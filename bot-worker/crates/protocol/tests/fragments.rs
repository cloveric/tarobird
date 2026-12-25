//! Replays the `FrameReader` scripts recorded by `bot-worker/vectors/protocol.ts`
//! and checks the order and the backlog limit of `FrameWriter`.
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{digest, unpack, vectors};
use tb_js::hash::{base64, from_base64, sha256_hex};
use tb_js::json::{Value, ValueExt, parse, stringify};
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, JsError, Res, obj, time};
use tb_protocol::MAX_FRAME_BYTES;
use tb_protocol::fragments::{FRAGMENT_BYTES, FrameReader, MAX_LOGICAL_FRAME_BYTES};
use tb_protocol::fragments_node::{FrameSocket, FrameWriter, frame_parts, node_frame_reader};

/// The parts of one recorded text, with a fixed ID.
fn parts(text: &Value) -> Vec<Value> {
    let field = |key: &str| text.str_prop(key).unwrap();
    let body = field("unit").repeat(text.i64_prop("count").unwrap() as usize);
    let bytes = [from_base64(field("head")), body.into_bytes(), from_base64(field("tail"))].concat();
    let sha256 = sha256_hex(&bytes);
    let part = |(index, part): (usize, &[u8])| {
        obj! {
            "v": 1, "type": "frame.fragment", "id": "t1", "index": index, "bytes": bytes.len(), "sha256": sha256.as_str(), "data": base64(part),
        }
    };
    bytes.chunks(FRAGMENT_BYTES).enumerate().map(part).collect()
}

#[test]
fn readers_match() {
    let all = vectors();
    let frames = all.prop("frames").unwrap();
    let texts: Vec<Vec<Value>> = frames.arr_prop("texts").unwrap().iter().map(parts).collect();
    for script in frames.arr_prop("scripts").unwrap() {
        let name = script.str_prop("name").unwrap();
        let now = Rc::new(Cell::new(0));
        let clock = now.clone();
        let budget = script.i64_prop("budget").map_or(MAX_LOGICAL_FRAME_BYTES, |budget| budget as usize);
        let mut reader = FrameReader::with(move || clock.get(), budget);
        for (index, step) in script.arr_prop("steps").unwrap().iter().enumerate() {
            let place = format!("{name}, step {index}");
            if step.bool_prop("clear") == Some(true) {
                reader.clear();
                assert_eq!(Some(reader.has_pending_transfer()), step.bool_prop("open"), "{place}");
                continue;
            }
            now.set(step.i64_prop("at").unwrap_or(now.get()));
            let raw = match step.arr_prop("part").map(Vec::as_slice) {
                Some([text, part, more @ ..]) => {
                    let mut part = texts[text.as_u64().unwrap() as usize][part.as_u64().unwrap() as usize].clone();
                    for (key, value) in more.iter().filter_map(Value::as_object).flatten() {
                        part[key.as_str()] = value.clone();
                    }
                    stringify(&part)
                }
                _ => unpack(step.prop("raw").unwrap()).as_str().unwrap().to_owned(),
            };
            let (ok, error) = match reader.read(&raw) {
                Ok(value) => (value.map(|value| stringify(&value)), None),
                Err(error) => (None, Some(error)),
            };
            let ok = ok.map(|text| if text.len() > 400 { format!("#{}", digest(&text)) } else { text });
            assert_eq!(ok.as_deref(), step.str_prop("ok"), "{place}");
            let expected = step.str_prop("error");
            let same = |error: &JsError| Some(error.message()) == expected || Some(error.name()) == expected;
            assert!(error.as_ref().map_or(expected.is_none(), same), "{place}: {error:?} instead of {expected:?}");
            assert_eq!(Some(reader.has_pending_transfer()), step.bool_prop("open"), "{place}");
        }
    }
    for sizes in frames.arr_prop("parts").unwrap() {
        let sizes: Vec<usize> = sizes.as_array().unwrap().iter().map(|size| size.as_u64().unwrap() as usize).collect();
        let found: Vec<usize> = frame_parts(&stringify(&Value::from("a".repeat(sizes[0])))).unwrap().map(|part| part.len()).collect();
        assert_eq!(found, sizes[1..]);
    }
}

#[test]
fn a_long_message_survives_the_trip() {
    let value = obj! { "v": 1, "type": "event", "text": "界🙂\n\"\\".repeat(40_000) };
    let raw = stringify(&value);
    let frames: Vec<String> = frame_parts(&raw).unwrap().collect();
    let mut reader = node_frame_reader();
    for (index, frame) in frames.iter().enumerate() {
        assert!(frame.len() < MAX_FRAME_BYTES);
        let last = index == frames.len() - 1;
        assert_eq!(reader.read(frame).unwrap().is_some_and(|found| found == value), last);
        assert_eq!(reader.has_pending_transfer(), !last);
    }
    assert_eq!(frame_parts(&"x".repeat(MAX_LOGICAL_FRAME_BYTES + 1)).err().unwrap().message(), "logical_frame_too_large");
}

#[test]
fn padding_is_optional_but_never_wrong() {
    for suffix in ["", "x", "xy"] {
        let source = obj! { "type": "event", "text": "界🙂".repeat(30_000) + suffix };
        let frames: Vec<Value> = frame_parts(&stringify(&source)).unwrap().map(|part| parse(&part).unwrap()).collect();
        let (last, first) = frames.split_last().unwrap();
        let data = last.str_prop("data").unwrap();
        let read = |data: &str| {
            let mut reader = node_frame_reader();
            for part in first {
                reader.read(&stringify(part)).unwrap();
            }
            let mut part = last.clone();
            part["data"] = data.into();
            let result = reader.read(&stringify(&part));
            assert!(!reader.has_pending_transfer());
            result
        };
        assert_eq!(read(data).unwrap(), Some(source.clone()));
        assert_eq!(read(data.trim_end_matches('=')).unwrap(), Some(source));
        // These keep the same bytes in a permissive decoder.
        for wrong in [format!("{data}="), format!("{}=AAA", &data[..data.len() - 4]), format!("{data} ")] {
            read(&wrong).unwrap_err();
        }
    }
}

/// Physical writes complete only when released, like a slow link.
#[derive(Default)]
struct SlowSocket {
    sent: RefCell<Vec<String>>,
    waiting: RefCell<Vec<Deferred<()>>>,
    flowing: Cell<bool>,
    closed: Cell<bool>,
}

impl SlowSocket {
    fn drain(&self) {
        self.flowing.set(true);
        for write in self.waiting.take() {
            write.resolve(());
        }
    }
    fn types(&self) -> Vec<String> {
        self.sent.borrow().iter().map(|raw| parse(raw).unwrap().str_prop("type").unwrap().to_owned()).collect()
    }
}

impl FrameSocket for SlowSocket {
    fn is_open(&self) -> bool {
        !self.closed.get()
    }
    fn send(&self, raw: String) -> LocalFuture<'static, Res> {
        self.sent.borrow_mut().push(raw);
        if self.flowing.get() {
            return Box::pin(async { Ok(()) });
        }
        let write = Deferred::new();
        let written = write.promise();
        self.waiting.borrow_mut().push(write);
        Box::pin(written)
    }
}

fn frame(bytes: usize) -> Value {
    obj! { "v": 1, "type": "event", "text": "x".repeat(bytes) }
}

fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

#[test]
fn one_large_frame_may_travel_with_live_frames_but_a_slow_consumer_is_bounded() {
    run(async {
        for live_first in [false, true] {
            let link = Rc::new(SlowSocket::default());
            let writer = FrameWriter::new(link.clone());
            let first = live_first.then(|| writer.write(&frame(100), true));
            let mut writes: Vec<_> = first.into_iter().collect();
            writes.push(writer.write(&frame(6 * MAX_FRAME_BYTES), true));
            writes.push(writer.write(&frame(100), true));
            writes.push(writer.write(&frame(100), true));
            link.drain();
            for write in writes {
                write.await.unwrap();
            }
        }
        // Apart from that one frame, more than the 4 MiB backlog is still a slow consumer.
        let link = Rc::new(SlowSocket::default());
        let writer = FrameWriter::new(link.clone());
        let mut writes = vec![writer.write(&frame(6 * MAX_FRAME_BYTES), true)];
        writes.extend((0..3).map(|_| writer.write(&frame(MAX_FRAME_BYTES - 1024), true)));
        assert_eq!(writer.write(&frame(2 * MAX_FRAME_BYTES), true).await.unwrap_err().message(), "resync_required");
        link.drain();
        for write in writes {
            write.await.unwrap();
        }
        writer.write(&frame(2 * MAX_FRAME_BYTES), true).await.unwrap();
    });
}

#[test]
fn heartbeats_pass_between_fragments_and_frames_keep_their_order() {
    run(async {
        let link = Rc::new(SlowSocket::default());
        let writer = FrameWriter::new(link.clone());
        let large = writer.write(&frame(300 * 1024), true);
        let next = writer.write(&obj! { "v": 1, "type": "next" }, true);
        time::sleep(1).await;
        let ping = writer.clone().write(&obj! { "v": 1, "type": "ping" }, true);
        assert_eq!(link.types(), ["frame.fragment", "ping"]);
        link.drain();
        ping.await.unwrap();
        large.await.unwrap();
        next.await.unwrap();
        assert_eq!(link.types(), ["frame.fragment", "ping", "frame.fragment", "frame.fragment", "next"]);
    });
}

#[test]
fn refusals_name_their_reason_and_do_not_stop_later_frames() {
    run(async {
        let link = Rc::new(SlowSocket::default());
        link.drain();
        let writer = FrameWriter::new(link.clone());
        let refused = async |value: Value, fragments: bool| writer.write(&value, fragments).await.unwrap_err().message().to_owned();
        assert_eq!(refused(frame(MAX_LOGICAL_FRAME_BYTES), true).await, "logical_frame_too_large");
        assert_eq!(refused(frame(MAX_FRAME_BYTES), false).await, "client_update_required");
        link.closed.set(true);
        assert_eq!(refused(frame(1), true).await, "socket_disconnected");
        assert_eq!(refused(obj! { "type": "pong" }, true).await, "socket_disconnected");
        link.closed.set(false);
        writer.write(&frame(500 * 1024), false).await.unwrap();
        assert_eq!(link.types(), ["event"]);
    });
}

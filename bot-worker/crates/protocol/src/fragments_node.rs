//! `src/client-protocol/fragments-node.ts`
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use tb_js::hash::{base64, sha256_hex, uuid};
use tb_js::json::{ValueExt, stringify};
use tb_js::promise::{Chain, LocalFuture};
use tb_js::{JsError, Promise, Res, Value, bail, obj};

use crate::fragments::{FRAGMENT_BYTES, FrameReader, MAX_LOGICAL_FRAME_BYTES};
use crate::index::{MAX_FRAME_BYTES, MAX_TEXT_BYTES};

/// The reader for a Gateway or Hub socket.
pub fn node_frame_reader() -> FrameReader {
    FrameReader::default()
}

/// The messages that carry `raw`: itself, or numbered fragments when it is long.
pub fn frame_parts(raw: &str) -> Res<impl Iterator<Item = String>> {
    if raw.len() > MAX_LOGICAL_FRAME_BYTES {
        bail!("logical_frame_too_large");
    }
    let whole = (raw.len() <= MAX_TEXT_BYTES).then(|| raw.to_owned());
    let (sha256, id) = if whole.is_some() { Default::default() } else { (sha256_hex(raw), uuid()) };
    let fragments = if whole.is_some() { &[][..] } else { raw.as_bytes() }.chunks(FRAGMENT_BYTES).enumerate();
    Ok(whole.into_iter().chain(fragments.map(move |(index, part)| {
        stringify(&obj! {
            "v": 1, "type": "frame.fragment", "id": id, "index": index, "bytes": raw.len(),
            "sha256": sha256, "data": base64(part),
        })
    })))
}

/// The socket a `FrameWriter` sends on.
pub trait FrameSocket {
    /// `ws.readyState === WebSocket.OPEN`
    fn is_open(&self) -> bool;
    /// Queues one text message in call order; the future ends when it was
    /// written or failed.
    fn send(&self, raw: String) -> LocalFuture<'static, Res>;
}

#[derive(Default)]
struct Queue {
    pending: usize,
    bytes: usize,
    /// Sizes of waiting frames that no later frame exceeds, largest first.
    largest: VecDeque<(u64, usize)>,
    next: u64,
}

/// Serialize logical frames, await each physical write, and let heartbeats pass
/// between fragments. A slow live consumer reconnects to the durable journal.
/// Keep one writer per socket and clone it freely.
#[derive(Clone)]
pub struct FrameWriter {
    socket: Rc<dyn FrameSocket>,
    queue: Rc<RefCell<Queue>>,
    tail: Chain,
}

fn write(socket: &Rc<dyn FrameSocket>, raw: String) -> LocalFuture<'static, Res> {
    if socket.is_open() { socket.send(raw) } else { Box::pin(async { bail!("socket_disconnected") }) }
}

impl FrameWriter {
    pub fn new(socket: Rc<dyn FrameSocket>) -> Self {
        Self { socket, queue: Rc::default(), tail: Chain::new() }
    }

    /// `writeFrame(ws, value, fragments)`. Frames keep the order of the calls;
    /// `fragments` is whether the peer can put fragments together.
    pub fn write(&self, value: &Value, fragments: bool) -> Promise<()> {
        let raw = stringify(value);
        let bytes = raw.len();
        if bytes > MAX_LOGICAL_FRAME_BYTES {
            return Promise::rejected(JsError::new("logical_frame_too_large"));
        }
        if matches!(value.str_prop("type"), Some("ping" | "pong" | "notice" | "error")) && bytes <= MAX_TEXT_BYTES {
            return Promise::start(write(&self.socket, raw));
        }
        if !fragments && bytes > MAX_FRAME_BYTES {
            return Promise::rejected(JsError::new("client_update_required"));
        }
        let entry = {
            let mut queue = self.queue.borrow_mut();
            // One large (fragmented) frame, such as a long history message, may exceed
            // the budget while live frames queue around it; everything else must fit.
            let largest = queue.largest.front().map_or(0, |(_, bytes)| *bytes).max(bytes);
            if queue.pending > 0 && queue.bytes + bytes - largest > 4 * MAX_FRAME_BYTES {
                return Promise::rejected(JsError::new("resync_required"));
            }
            queue.pending += 1;
            queue.bytes += bytes;
            queue.next += 1;
            let entry = queue.next;
            while queue.largest.back().is_some_and(|(_, waiting)| *waiting <= bytes) {
                queue.largest.pop_back();
            }
            queue.largest.push_back((entry, bytes));
            entry
        };
        let leave = Leave { queue: self.queue.clone(), entry, bytes };
        let socket = self.socket.clone();
        self.tail.push(async move {
            let _leave = leave;
            if !fragments {
                return write(&socket, raw).await;
            }
            for part in frame_parts(&raw)? {
                write(&socket, part).await?;
            }
            Ok(())
        })
    }
}

/// Takes a frame out of the budget once it was written or failed.
struct Leave {
    queue: Rc<RefCell<Queue>>,
    entry: u64,
    bytes: usize,
}

impl Drop for Leave {
    fn drop(&mut self) {
        let mut queue = self.queue.borrow_mut();
        queue.pending -= 1;
        queue.bytes -= self.bytes;
        if queue.largest.front().is_some_and(|(entry, _)| *entry == self.entry) {
            queue.largest.pop_front();
        }
    }
}

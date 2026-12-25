//! One end of a pipe to a child process, behaving like the `net.Socket` Node
//! puts on `child.stdin`, `child.stdout` and `child.stdio[n]`.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::rc::Rc;

use bytes::{Buf, Bytes};
use tb_js::{Deferred, JsError, Promise};
use tokio::sync::Notify;

use super::listeners::{Listener, Listeners};

/// `readableHighWaterMark`: how much is read ahead while nobody listens.
const READ_AHEAD_BYTES: usize = 64 * 1024;
/// Size of one read, like libuv.
const READ_BYTES: usize = 64 * 1024;

thread_local! {
    /// Shared by every pipe so that an idle process holds no buffer.
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Runs after the current step, before later input: `process.nextTick`.
pub(crate) fn defer(work: impl FnOnce() + 'static) {
    later(async move { work() });
}

/// Starts work after the current step. `spawn` hands on the caller's
/// `AsyncLocal` values; its immediate start gets no further than the yield.
pub(crate) fn later(work: impl Future<Output = ()> + 'static) {
    tb_js::spawn(async move {
        tb_js::next_turn().await;
        work.await;
    });
}

pub(crate) fn stream_error(call: &str, error: &io::Error) -> JsError {
    let known = tb_js::fs::io_error(error, call, None);
    let code = known.code().unwrap_or("EIO").to_owned();
    JsError::new(format!("{call} {code}")).with_code(code).with("syscall", call)
}

pub(super) enum Transport {
    #[cfg(unix)]
    Socket(tokio::net::UnixStream),
    #[cfg(windows)]
    Named(tokio::net::windows::named_pipe::NamedPipeServer),
    Memory(MemoryEnd),
}

impl Transport {
    async fn readable(&self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Socket(socket) => socket.readable().await,
            #[cfg(windows)]
            Self::Named(pipe) => pipe.readable().await,
            Self::Memory(end) => {
                end.incoming.readable().await;
                Ok(())
            }
        }
    }

    async fn writable(&self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Socket(socket) => socket.writable().await,
            #[cfg(windows)]
            Self::Named(pipe) => pipe.writable().await,
            Self::Memory(end) => {
                end.outgoing.writable().await;
                Ok(())
            }
        }
    }

    /// `Ok(0)` is the end of the stream.
    fn try_read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            Self::Socket(socket) => socket.try_read(buffer),
            #[cfg(windows)]
            Self::Named(pipe) => match pipe.try_read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(0),
                result => result,
            },
            Self::Memory(end) => end.incoming.try_read(buffer),
        }
    }

    fn try_write(&self, data: &[u8]) -> io::Result<usize> {
        match self {
            #[cfg(unix)]
            Self::Socket(socket) => socket.try_write(data),
            #[cfg(windows)]
            Self::Named(pipe) => pipe.try_write(data),
            Self::Memory(end) => end.outgoing.try_write(data),
        }
    }

    /// Tells the other side that nothing more will be written. False when this
    /// kind of pipe can only be closed as a whole.
    fn finish_write(&self) -> bool {
        match self {
            #[cfg(unix)]
            Self::Socket(socket) => {
                use std::os::fd::AsRawFd;
                // SAFETY: the descriptor is open for as long as `socket` lives.
                unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_WR) };
                true
            }
            #[cfg(windows)]
            Self::Named(_) => false,
            Self::Memory(end) => {
                end.outgoing.close_write();
                true
            }
        }
    }
}

/// One direction of an in-memory pipe.
struct Lane {
    chunks: RefCell<VecDeque<Bytes>>,
    size: Cell<usize>,
    capacity: usize,
    write_closed: Cell<bool>,
    read_closed: Cell<bool>,
    changed: Notify,
    drained: Notify,
}

impl Lane {
    fn new(capacity: usize) -> Rc<Self> {
        Rc::new(Self {
            chunks: RefCell::default(),
            size: Cell::new(0),
            capacity,
            write_closed: Cell::new(false),
            read_closed: Cell::new(false),
            changed: Notify::new(),
            drained: Notify::new(),
        })
    }

    async fn readable(&self) {
        while self.size.get() == 0 && !self.write_closed.get() {
            self.changed.notified().await;
        }
    }

    async fn writable(&self) {
        while self.size.get() >= self.capacity && !self.read_closed.get() {
            self.drained.notified().await;
        }
    }

    fn try_read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut chunks = self.chunks.borrow_mut();
        let Some(front) = chunks.front_mut() else {
            return if self.write_closed.get() { Ok(0) } else { Err(io::ErrorKind::WouldBlock.into()) };
        };
        let count = front.len().min(buffer.len());
        buffer[..count].copy_from_slice(&front[..count]);
        front.advance(count);
        if front.is_empty() {
            chunks.pop_front();
        }
        self.size.set(self.size.get() - count);
        self.drained.notify_one();
        Ok(count)
    }

    fn try_write(&self, data: &[u8]) -> io::Result<usize> {
        if self.read_closed.get() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let count = data.len().min(self.capacity - self.size.get().min(self.capacity));
        if count == 0 && !data.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if count > 0 {
            self.chunks.borrow_mut().push_back(Bytes::copy_from_slice(&data[..count]));
            self.size.set(self.size.get() + count);
            self.changed.notify_one();
        }
        Ok(count)
    }

    fn close_write(&self) {
        self.write_closed.set(true);
        self.changed.notify_one();
    }

    fn close_read(&self) {
        self.read_closed.set(true);
        self.drained.notify_one();
    }
}

pub(super) struct MemoryEnd {
    incoming: Rc<Lane>,
    outgoing: Rc<Lane>,
}

impl MemoryEnd {
    pub(super) fn pair(capacity: usize) -> (Self, Self) {
        let (a, b) = (Lane::new(capacity), Lane::new(capacity));
        (Self { incoming: a.clone(), outgoing: b.clone() }, Self { incoming: b, outgoing: a })
    }
}

impl Drop for MemoryEnd {
    fn drop(&mut self) {
        self.outgoing.close_write();
        self.incoming.close_read();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// Nobody listened yet: read ahead a little, deliver nothing.
    Waiting,
    Flowing,
    Paused,
}

struct Queued {
    data: Bytes,
    done: Deferred<()>,
}

struct Inner {
    transport: RefCell<Option<Rc<Transport>>>,
    readable: bool,

    flow: Cell<Flow>,
    ahead: RefCell<VecDeque<Bytes>>,
    ahead_bytes: Cell<usize>,
    eof: Cell<bool>,
    ended: Cell<bool>,
    wake_reader: Notify,

    queue: RefCell<VecDeque<Queued>>,
    queued_bytes: Cell<usize>,
    writing: Cell<bool>,
    ending: Cell<bool>,
    finished: Deferred<()>,
    wake_writer: Notify,

    destroyed: Cell<bool>,
    failure: RefCell<Option<JsError>>,
    closed: Deferred<()>,

    on_data: Listeners<Bytes>,
    on_end: Listeners<()>,
    on_error: Listeners<JsError>,
    on_close: Listeners<bool>,
}

/// A stream to or from a child process. Cheap to clone.
///
/// - Data arrives only after `on_data` (or `resume`); up to 64 KiB are read
///   ahead, then the child waits. Every chunk is delivered in its own turn of
///   the event loop.
/// - `write` keeps order and never blocks. Its promise tells when the data was
///   handed to the system and fails with `EPIPE`, `ERR_STREAM_DESTROYED`, …;
///   ignoring it is fine.
/// - A failure destroys the stream: `on_error`, then `on_close`. Unlike Node,
///   an error nobody listens for does not end the program.
/// - All listeners are dropped after `on_close`.
#[derive(Clone)]
pub struct Pipe(Rc<Inner>);

impl Pipe {
    pub(super) fn new(transport: Transport, readable: bool) -> Self {
        let pipe = Self::build(Some(transport), readable);
        if readable {
            later(read_loop(pipe.0.clone()));
        }
        pipe
    }

    /// An accepted or connected local socket (the Pi and OMP bridges).
    #[cfg(unix)]
    pub fn from_socket(socket: tokio::net::UnixStream) -> Self {
        Self::new(Transport::Socket(socket), true)
    }

    /// The server end of a connected named pipe.
    #[cfg(windows)]
    pub fn from_named_pipe(pipe: tokio::net::windows::named_pipe::NamedPipeServer) -> Self {
        Self::new(Transport::Named(pipe), true)
    }

    fn build(transport: Option<Transport>, readable: bool) -> Self {
        Self(Rc::new(Inner {
            transport: RefCell::new(transport.map(Rc::new)),
            readable,
            flow: Cell::new(Flow::Waiting),
            ahead: RefCell::default(),
            ahead_bytes: Cell::new(0),
            eof: Cell::new(false),
            ended: Cell::new(false),
            wake_reader: Notify::new(),
            queue: RefCell::default(),
            queued_bytes: Cell::new(0),
            writing: Cell::new(false),
            ending: Cell::new(false),
            finished: Deferred::new(),
            wake_writer: Notify::new(),
            destroyed: Cell::new(false),
            failure: RefCell::new(None),
            closed: Deferred::new(),
            on_data: Listeners::default(),
            on_end: Listeners::default(),
            on_error: Listeners::default(),
            on_close: Listeners::default(),
        }))
    }

    /// Stands for a stream that was not piped: writes fail, no data comes.
    pub(super) fn missing() -> Self {
        let pipe = Self::build(None, false);
        pipe.0.destroyed.set(true);
        pipe.0.finished.reject(destroyed("end"));
        pipe.0.closed.resolve(());
        pipe
    }

    /// A stream whose other side is already gone.
    pub(super) fn ended() -> Self {
        Self::ending().0
    }

    /// A stream that ends once its other side is dropped.
    pub(super) fn ending() -> (Self, MemoryEnd) {
        let (own, other) = MemoryEnd::pair(READ_AHEAD_BYTES);
        (Self::new(Transport::Memory(own), true), other)
    }

    /// Two connected in-memory streams, for tests and in-process peers.
    pub fn pair() -> (Pipe, Pipe) {
        let (a, b) = MemoryEnd::pair(READ_AHEAD_BYTES);
        (Pipe::new(Transport::Memory(a), true), Pipe::new(Transport::Memory(b), true))
    }

    // Reading.

    /// `stream.on("data", listener)`; starts the flow unless it is paused.
    pub fn on_data(&self, listener: impl Fn(&Bytes) + 'static) -> Listener {
        let registered = self.0.on_data.add(listener);
        if self.0.flow.get() != Flow::Paused {
            self.resume();
        }
        registered
    }

    /// `stream.on("end", listener)`: all data was delivered.
    pub fn on_end(&self, listener: impl Fn() + 'static) -> Listener {
        self.0.on_end.add(move |()| listener())
    }

    pub fn on_error(&self, listener: impl Fn(&JsError) + 'static) -> Listener {
        self.0.on_error.add(listener)
    }

    /// `stream.on("close", listener)` with `hadError`.
    pub fn on_close(&self, listener: impl Fn(bool) + 'static) -> Listener {
        self.0.on_close.add(move |failed| listener(*failed))
    }

    /// Delivers data from now on, even if nobody listens (it is then dropped).
    pub fn resume(&self) {
        self.0.flow.set(Flow::Flowing);
        self.0.wake_reader.notify_one();
    }

    /// Stops delivery; the child blocks once the read-ahead and the system
    /// buffer are full.
    pub fn pause(&self) {
        self.0.flow.set(Flow::Paused);
    }

    pub fn is_paused(&self) -> bool {
        self.0.flow.get() == Flow::Paused
    }

    /// `stream.readable`
    pub fn is_readable(&self) -> bool {
        self.0.readable && !self.0.ended.get() && !self.0.destroyed.get()
    }

    /// `stream.readableEnded`
    pub fn is_ended(&self) -> bool {
        self.0.ended.get()
    }

    // Writing.

    /// `stream.write(data, callback)`.
    pub fn write(&self, data: impl Into<Bytes>) -> Promise<()> {
        let inner = &self.0;
        let data = data.into();
        if inner.ending.get() {
            let error = if inner.ended.get() {
                JsError::new("This socket has been ended by the other party").with_code("EPIPE")
            } else {
                JsError::new("write after end").with_code("ERR_STREAM_WRITE_AFTER_END")
            };
            destroy(inner, Some(error.clone()));
            return Promise::rejected(error);
        }
        let transport = inner.transport.borrow().clone();
        let Some(transport) = transport.filter(|_| !inner.destroyed.get()) else {
            return Promise::rejected(destroyed("write"));
        };
        let mut data = data;
        if !inner.writing.get() {
            match transport.try_write(&data) {
                Ok(count) if count == data.len() => return Promise::resolved(()),
                Ok(count) => data.advance(count),
                Err(error) if waits(&error) => {}
                Err(error) => {
                    let error = stream_error("write", &error);
                    destroy(inner, Some(error.clone()));
                    // Told later, as in Node: a program that did not start has
                    // reported that by then, and whoever waits for it has seen
                    // that real reason.
                    let done = Deferred::new();
                    let promise = done.promise();
                    later(async move {
                        tb_js::next_turn().await;
                        done.reject(error);
                    });
                    return promise;
                }
            }
        }
        let done = Deferred::new();
        let promise = done.promise();
        inner.queued_bytes.set(inner.queued_bytes.get() + data.len());
        inner.queue.borrow_mut().push_back(Queued { data, done });
        if !inner.writing.replace(true) {
            later(write_loop(inner.clone()));
        }
        promise
    }

    /// `stream.end(callback)`: closes the write side after everything written
    /// so far. The promise resolves when that happened.
    pub fn end(&self) -> Promise<()> {
        let inner = &self.0;
        if !inner.destroyed.get() && !inner.ending.replace(true) && !inner.writing.get() {
            finish(inner);
        }
        inner.finished.promise()
    }

    /// `stream.end(data)`
    pub fn end_with(&self, data: impl Into<Bytes>) -> Promise<()> {
        drop(self.write(data));
        self.end()
    }

    /// `stream.writable`
    pub fn is_writable(&self) -> bool {
        !self.0.destroyed.get() && !self.0.ending.get()
    }

    /// `stream.writableEnded`
    pub fn is_write_ended(&self) -> bool {
        self.0.ending.get()
    }

    /// `stream.writableLength`: bytes the system has not taken yet.
    pub fn pending_write_bytes(&self) -> usize {
        self.0.queued_bytes.get()
    }

    // Both.

    /// `stream.destroy()`: closes at once; writes still waiting fail.
    pub fn destroy(&self) {
        destroy(&self.0, None);
    }

    /// `stream.destroy(error)`
    pub fn destroy_with(&self, error: JsError) {
        destroy(&self.0, Some(error));
    }

    /// `stream.destroyed`
    pub fn is_destroyed(&self) -> bool {
        self.0.destroyed.get()
    }

    /// `stream.errored`
    pub fn failure(&self) -> Option<JsError> {
        self.0.failure.borrow().clone()
    }

    /// Resolves when the stream is closed; at once if it already is.
    pub fn closed(&self) -> Promise<()> {
        self.0.closed.promise()
    }

    pub fn same(&self, other: &Pipe) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

fn destroyed(call: &str) -> JsError {
    JsError::new(format!("Cannot call {call} after a stream was destroyed")).with_code("ERR_STREAM_DESTROYED")
}

fn waits(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}

fn destroy(inner: &Rc<Inner>, error: Option<JsError>) {
    if inner.destroyed.replace(true) {
        return;
    }
    *inner.failure.borrow_mut() = error.clone();
    let transport = inner.transport.borrow_mut().take();
    let waiting = std::mem::take(&mut *inner.queue.borrow_mut());
    inner.queued_bytes.set(0);
    let ahead = std::mem::take(&mut *inner.ahead.borrow_mut());
    inner.ahead_bytes.set(0);
    drop((transport, ahead));
    inner.wake_reader.notify_one();
    inner.wake_writer.notify_one();
    let cancelled = || JsError::new("write ECANCELED").with_code("ECANCELED").with("syscall", "write");
    for write in waiting {
        write.done.reject(error.clone().unwrap_or_else(cancelled));
    }
    inner.finished.reject(error.clone().unwrap_or_else(|| destroyed("end")));
    let inner = inner.clone();
    defer(move || {
        if let Some(error) = &error {
            inner.on_error.emit(error);
        }
        inner.closed.resolve(());
        inner.on_close.emit(&error.is_some());
        inner.on_data.clear();
        inner.on_end.clear();
        inner.on_error.clear();
        inner.on_close.clear();
    });
}

/// Everything was written: close the write side, and the stream when the read
/// side is done too.
fn finish(inner: &Rc<Inner>) {
    let transport = inner.transport.borrow().clone();
    let Some(transport) = transport else { return };
    let half = transport.finish_write();
    inner.finished.resolve(());
    if !half || !inner.readable || inner.ended.get() {
        destroy(inner, None);
    }
}

async fn write_loop(inner: Rc<Inner>) {
    loop {
        let next = inner.queue.borrow().front().map(|queued| queued.data.clone());
        let transport = inner.transport.borrow().clone();
        let (Some(data), Some(transport)) = (next, transport) else { break };
        match transport.try_write(&data) {
            Ok(count) => {
                inner.queued_bytes.set(inner.queued_bytes.get().saturating_sub(count));
                let done = {
                    let mut queue = inner.queue.borrow_mut();
                    if let Some(front) = queue.front_mut() {
                        front.data.advance(count);
                    }
                    if count == data.len() { queue.pop_front() } else { None }
                };
                if let Some(written) = done {
                    written.done.resolve(());
                }
            }
            Err(error) if waits(&error) => {
                tokio::select! {
                    biased;
                    () = inner.wake_writer.notified() => {}
                    // A failed wait shows up as the error of the next write.
                    _ = transport.writable() => {}
                }
            }
            Err(error) => {
                destroy(&inner, Some(stream_error("write", &error)));
                break;
            }
        }
    }
    inner.writing.set(false);
    if inner.ending.get() && !inner.destroyed.get() {
        finish(&inner);
    }
}

async fn read_loop(inner: Rc<Inner>) {
    loop {
        if inner.destroyed.get() {
            return;
        }
        let flowing = inner.flow.get() == Flow::Flowing;
        if flowing {
            let next = inner.ahead.borrow_mut().pop_front();
            if let Some(chunk) = next {
                inner.ahead_bytes.set(inner.ahead_bytes.get() - chunk.len());
                inner.on_data.emit(&chunk);
                tb_js::next_turn().await;
                continue;
            }
        }
        if inner.eof.get() {
            if inner.ahead_bytes.get() == 0 {
                inner.ended.set(true);
                inner.on_end.emit(&());
                // allowHalfOpen is false: the write side ends with it.
                if !inner.ending.replace(true) {
                    if !inner.writing.get() {
                        finish(&inner);
                    }
                } else if inner.finished.is_settled() {
                    destroy(&inner, None);
                }
                return;
            }
        } else if flowing || inner.ahead_bytes.get() < READ_AHEAD_BYTES {
            let transport = inner.transport.borrow().clone();
            let Some(transport) = transport else { return };
            tokio::select! {
                biased;
                () = inner.wake_reader.notified() => continue,
                // A failed wait shows up as the error of the read.
                _ = transport.readable() => {}
            }
            let read = SCRATCH.with_borrow_mut(|scratch| {
                scratch.resize(READ_BYTES, 0);
                transport.try_read(scratch).map(|count| Bytes::copy_from_slice(&scratch[..count]))
            });
            drop(transport);
            match read {
                Ok(chunk) if chunk.is_empty() => inner.eof.set(true),
                Ok(chunk) => {
                    if inner.flow.get() == Flow::Flowing && inner.ahead_bytes.get() == 0 {
                        inner.on_data.emit(&chunk);
                        // Let everything this chunk set off run before the next.
                        tb_js::next_turn().await;
                    } else {
                        inner.ahead_bytes.set(inner.ahead_bytes.get() + chunk.len());
                        inner.ahead.borrow_mut().push_back(chunk);
                    }
                }
                Err(error) if waits(&error) => {}
                Err(error) => {
                    destroy(&inner, Some(stream_error("read", &error)));
                    return;
                }
            }
            continue;
        }
        inner.wake_reader.notified().await;
    }
}

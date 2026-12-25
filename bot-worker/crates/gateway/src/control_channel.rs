//! The worker's side of the channel to the Hub process that started it: one
//! JSON document per line, read from standard input and written to standard
//! output. It stands in for Node's `process.send`, `"message"` and
//! `"disconnect"`; the Hub's side is `src/hub/worker-process.ts`.
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::rc::Rc;
use std::sync::mpsc as blocking;

use tb_js::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// Set by the Hub. Without it the worker was started by hand: there is no
/// parent to report to, and a closed standard input means nothing.
pub const CONTROL_ENV: &str = "TAROBOT_CONTROL_STDIO";
/// The Hub skips longer lines too.
const MAX_CONTROL_LINE: usize = 1024 * 1024;

type Sent = oneshot::Sender<bool>;

/// The two ends of the channel, no longer reachable as standard streams.
pub struct ControlStreams {
    pub input: File,
    pub output: File,
}

/// Takes the channel away from standard input and output before anything else
/// starts. An engine process started with inherited streams would otherwise
/// read the Hub's messages, write into the channel, or keep it open after the
/// worker has gone.
pub fn take_standard_streams() -> std::io::Result<ControlStreams> {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        let check = |result: libc::c_int| if result < 0 { Err(std::io::Error::last_os_error()) } else { Ok(result) };
        // SAFETY: plain descriptor calls on the process's own standard streams,
        // made before any other thread exists. The duplicates are owned here.
        unsafe {
            let input = File::from_raw_fd(check(libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3))?);
            let output = File::from_raw_fd(check(libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3))?);
            let null = check(libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC))?;
            check(libc::dup2(null, 0))?;
            libc::close(null);
            check(libc::dup2(2, 1))?;
            Ok(ControlStreams { input, output })
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{FromRawHandle, IntoRawHandle};
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation};
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
        // SAFETY: the handles belong to this process; each is taken out of the
        // standard slot before a `File` becomes its only owner.
        unsafe {
            let (input, output) = (GetStdHandle(STD_INPUT_HANDLE), GetStdHandle(STD_OUTPUT_HANDLE));
            if input.is_null() || output.is_null() || input == INVALID_HANDLE_VALUE || output == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::other("worker_control_channel_missing"));
            }
            for handle in [input, output] {
                if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            let null = std::fs::OpenOptions::new().read(true).open("NUL")?.into_raw_handle();
            if SetStdHandle(STD_INPUT_HANDLE, null) == 0 || SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE)) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(ControlStreams { input: File::from_raw_handle(input), output: File::from_raw_handle(output) })
        }
    }
}

struct Inner {
    outgoing: RefCell<Option<blocking::Sender<(Vec<u8>, Sent)>>>,
    connected: Rc<Cell<bool>>,
}

/// `process.send` and `process.connected`.
#[derive(Clone)]
pub struct ControlChannel(Rc<Inner>);

impl ControlChannel {
    /// A worker without a parent process.
    pub fn detached() -> Self {
        Self(Rc::new(Inner { outgoing: RefCell::new(None), connected: Rc::new(Cell::new(false)) }))
    }

    /// `on_message` and `on_disconnect` run on the event loop. Nothing is lost
    /// between start and the first poll: lines wait in the queue.
    pub fn start(streams: ControlStreams, on_message: impl Fn(Value) + 'static, on_disconnect: impl FnOnce() + 'static) -> std::io::Result<Self> {
        let ControlStreams { input, mut output } = streams;
        let (lines, mut received) = mpsc::unbounded_channel::<Value>();
        // Blocking reads and writes on threads of their own work the same for
        // sockets, pipes and Windows handles.
        std::thread::Builder::new().name("control-in".into()).stack_size(128 * 1024).spawn(move || {
            let mut reader = BufReader::new(input);
            let mut line = Vec::new();
            loop {
                match read_line(&mut reader, &mut line) {
                    Ok(Line::End) | Err(_) => return,
                    Ok(Line::Skipped) => continue,
                    Ok(Line::Complete) => {}
                }
                // Only a complete JSON document counts, like the Hub's side.
                let Some(value) = std::str::from_utf8(&line).ok().and_then(|text| json::parse(text).ok()) else { continue };
                if lines.send(value).is_err() {
                    return;
                }
            }
        })?;
        let (outgoing, queue) = blocking::channel::<(Vec<u8>, Sent)>();
        std::thread::Builder::new().name("control-out".into()).stack_size(128 * 1024).spawn(move || {
            while let Ok((line, sent)) = queue.recv() {
                let written = output.write_all(&line).and_then(|()| output.flush()).is_ok();
                let _ = sent.send(written);
            }
        })?;
        let connected = Rc::new(Cell::new(true));
        let open = connected.clone();
        tokio::task::spawn_local(async move {
            while let Some(value) = received.recv().await {
                on_message(value);
            }
            open.set(false);
            on_disconnect();
        });
        Ok(Self(Rc::new(Inner { outgoing: RefCell::new(Some(outgoing)), connected })))
    }

    /// Whether a parent process started this worker (`process.send` exists).
    pub fn attached(&self) -> bool {
        self.0.outgoing.borrow().is_some()
    }

    pub fn connected(&self) -> bool {
        self.0.connected.get()
    }

    /// Queues a message at once and resolves when it has been written: true if
    /// it was. Messages leave in call order whether or not anyone awaits them.
    pub fn send(&self, value: &Value) -> impl Future<Output = bool> + use<> {
        let (sent, written) = oneshot::channel();
        if let Some(outgoing) = &*self.0.outgoing.borrow() {
            let mut line = json::stringify(value).into_bytes();
            line.push(b'\n');
            let _ = outgoing.send((line, sent));
        }
        async move { written.await.unwrap_or(false) }
    }
}

enum Line {
    Complete,
    Skipped,
    End,
}

/// Reads up to the next `\n` without keeping more than the limit in memory.
fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> std::io::Result<Line> {
    line.clear();
    let mut skipping = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok(Line::End);
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let part = &available[..end.unwrap_or(available.len())];
        if !skipping {
            if line.len() + part.len() > MAX_CONTROL_LINE {
                line.clear();
                skipping = true;
            } else {
                line.extend_from_slice(part);
            }
        }
        let used = end.map_or(available.len(), |end| end + 1);
        reader.consume(used);
        if end.is_some() {
            return Ok(if skipping { Line::Skipped } else { Line::Complete });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lines_and_skips_oversized_ones() {
        let mut text = b"{\"a\":1}\n\n".to_vec();
        text.extend(vec![b'x'; MAX_CONTROL_LINE + 1]);
        text.extend(b"\n\"\xe2\x80\xa8\"\nunfinished");
        let mut reader = BufReader::with_capacity(4096, &text[..]);
        let mut line = Vec::new();
        let mut seen = Vec::new();
        loop {
            match read_line(&mut reader, &mut line).unwrap() {
                Line::Complete => seen.push(String::from_utf8(line.clone()).unwrap()),
                Line::Skipped => seen.push("skipped".into()),
                Line::End => break,
            }
        }
        assert_eq!(seen, ["{\"a\":1}", "", "skipped", "\"\u{2028}\""]);
    }
}

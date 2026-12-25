//! A server on 127.0.0.1 that a test plays itself, for what asks one with
//! [`post_loopback_json`](super::post_loopback_json).
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tb_js::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;

/// One request as it arrived. Header names are in lower case.
#[derive(Clone, Debug)]
pub struct Asked {
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Value,
}

pub enum Answer {
    Reply(u16, String),
    /// These bytes, and the end of the connection.
    Raw(String),
    /// The connection stays open without an answer.
    Never,
}

impl Answer {
    pub fn json(status: u16, body: &Value) -> Self {
        Self::Reply(status, json::stringify(body))
    }
}

/// Closes with its last owner.
pub struct LoopbackServer {
    pub port: u16,
    asked: Rc<RefCell<Vec<Asked>>>,
    tasks: Rc<RefCell<Vec<AbortHandle>>>,
}

impl LoopbackServer {
    pub fn start(answer: impl Fn(&Asked) -> Answer + 'static) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        listener.set_nonblocking(true).expect("a socket");
        let port = listener.local_addr().expect("an address").port();
        let listener = TcpListener::from_std(listener).expect("a socket");
        let (asked, tasks, answer) = (Rc::<RefCell<Vec<Asked>>>::default(), Rc::<RefCell<Vec<AbortHandle>>>::default(), Rc::new(answer));
        let accepting = {
            let (asked, tasks) = (asked.clone(), tasks.clone());
            tokio::task::spawn_local(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (asked, answer) = (asked.clone(), answer.clone());
                    let serving = tokio::task::spawn_local(async move { drop(serve(stream, &asked, &*answer).await) });
                    tasks.borrow_mut().push(serving.abort_handle());
                }
            })
        };
        tasks.borrow_mut().push(accepting.abort_handle());
        Self { port, asked, tasks }
    }

    pub fn asked(&self) -> Vec<Asked> {
        self.asked.borrow().clone()
    }

    /// Ends every connection and listens no more.
    pub fn close(&self) {
        self.tasks.borrow_mut().drain(..).for_each(|task| task.abort());
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.close();
    }
}

async fn serve(stream: TcpStream, asked: &RefCell<Vec<Asked>>, answer: &dyn Fn(&Asked) -> Answer) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let (mut first, mut headers) = (String::new(), HashMap::new());
    stream.read_line(&mut first).await?;
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        let Some((name, value)) = line.trim_end().split_once(':') else { break };
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let mut body = vec![0; headers.get("content-length").and_then(|length| length.parse().ok()).unwrap_or(0)];
    stream.read_exact(&mut body).await?;
    let body = json::parse(&String::from_utf8_lossy(&body)).unwrap_or_default();
    let request = Asked { path: first.split(' ').nth(1).unwrap_or_default().to_owned(), headers, body };
    let reply = answer(&request);
    asked.borrow_mut().push(request);
    let bytes = match reply {
        Answer::Reply(status, text) => format!("HTTP/1.1 {status} Status\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{text}", text.len()),
        Answer::Raw(bytes) => bytes,
        Answer::Never => std::future::pending().await,
    };
    stream.get_mut().write_all(bytes.as_bytes()).await?;
    stream.get_mut().shutdown().await
}

//! Runs store operations given as JSON lines, for
//! `bot-worker/vectors/board-cross.ts`: `{"id":1,"dir":"…","op":{…}}` in
//! (`"fresh":true` for new stores), `{"id":1,"out":{…}}` out. Operations run
//! side by side, as in the worker.
#[path = "../tests/support/mod.rs"]
mod support;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::rc::Rc;

use support::Stores;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::obj;

fn main() {
    let (send, mut lines) = tokio::sync::mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    support::run(async move {
        let known: RefCell<HashMap<String, Rc<Stores>>> = RefCell::default();
        while let Some(line) = lines.recv().await {
            let request = parse(&line).expect("a JSON line");
            let dir = request.str_prop("dir").expect("dir").to_owned();
            if request.bool_prop("fresh") == Some(true) {
                known.borrow_mut().remove(&dir);
            }
            let stores = known.borrow_mut().entry(dir.clone()).or_insert_with(|| Rc::new(Stores::new(&dir))).clone();
            tb_js::spawn(async move {
                let out = stores.call(&request["op"]).await;
                writeln!(std::io::stdout(), "{}", stringify(&obj! { "id": request["id"].clone(), "out": out })).expect("stdout");
            });
        }
    });
}

//! Replays bot-worker/vectors/kit-windows.ts: what `spawnEngine` with the real
//! `cross-spawn` starts on Windows for a made-up disk.
mod common;

use std::collections::HashMap;

use common::{Check, vectors};
use tb_engine_kit::engine_process::{NodeRuntime, WindowsHost, plan_windows_launch};
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::executable_scan::{FileInfo, Files};
use tb_engine_kit::paths::WIN32;
use tb_js::{Value, json, obj};

/// `None` is a directory.
struct Disk(HashMap<String, Option<String>>);

const CWD: &str = r"C:\work";

impl Disk {
    fn find(&self, file: &str) -> Option<&Option<String>> {
        self.0.get(&WIN32.resolve(&[CWD, file]).to_lowercase())
    }
}

impl Files for Disk {
    fn runnable(&self, file: &str, _: Platform) -> bool {
        self.stat(file).is_some_and(|info| info.is_file)
    }
    fn stat(&self, file: &str) -> Option<FileInfo> {
        let body = self.find(file)?;
        Some(FileInfo { is_file: body.is_some(), is_dir: body.is_none(), size: body.as_ref().map_or(0, |body| body.len() as u64) })
    }
    fn read(&self, file: &str, limit: usize) -> Option<Vec<u8>> {
        let body = self.find(file)?.as_ref()?;
        Some(body.bytes().take(limit).collect())
    }
}

fn env(value: &Value) -> Option<Env> {
    Some(value.as_object()?.iter().map(|(name, value)| (name.as_str(), value.as_str().unwrap())).collect())
}

fn plan(files: &Disk, case: &[Value]) -> Value {
    let [command, own, cwd, host, electron, args, _] = case else { panic!("a case has seven parts") };
    let args: Vec<String> = serde_json::from_value(args.clone()).unwrap();
    let node = NodeRuntime { executable: r"C:\node\node.exe".to_owned(), electron: electron.as_bool().unwrap() };
    let host = WindowsHost { files, node: Some(node), env: &env(host).unwrap(), cwd: CWD };
    match plan_windows_launch(&host, command.as_str().unwrap(), &args, cwd.as_str(), env(own).as_ref()) {
        Ok(plan) => {
            let missing = plan.missing.map(|command| json!([format!("spawn {command} ENOENT"), command, args]));
            obj! {
                "program": plan.program, "args": plan.args, "verbatim": plan.verbatim, "asNode": plan.electron_as_node, "missing": missing.unwrap_or(Value::Null),
            }
        }
        Err(error) => json!({ "failed": error.message(), "type": error.name() }),
    }
}

#[test]
fn starts_the_same_programs_with_the_same_command_lines() {
    let recorded = vectors("kit-windows");
    let disk = recorded["disk"].as_object().unwrap().iter();
    let files = Disk(disk.map(|(name, body)| (name.clone(), body.as_str().map(str::to_owned))).collect());
    let mut check = Check::default();
    for case in recorded["cases"].as_array().unwrap() {
        let case = case.as_array().unwrap();
        check.same(&json!(case[..6]).to_string(), plan(&files, case), &case[6]);
    }
    check.finish(1400);
}

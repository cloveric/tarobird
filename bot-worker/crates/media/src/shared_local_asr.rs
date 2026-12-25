//! The speech recognition services of this computer: the shared one on port
//! 8412 and those of the QingYu input method.
use std::rc::Rc;

use tb_js::json::{Value, ValueExt, parse, stringify};
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::{AbortSignal, JsError, Res, json, path, re, time};

use crate::files_io::{open_no_follow, stat_file};
use crate::http;
use tb_engine_kit::env::Env;

pub const DEFAULT_ASR_URL: &str = "http://127.0.0.1:8412/transcribe";
const SETTINGS_LIMIT: u64 = 262_144;
/// Windows can take over two seconds to report a closed loopback port.
const HEALTH_TIMEOUT_MS: u64 = if cfg!(windows) { 3500 } else { 750 };

pub fn no_local_speech_error() -> JsError {
    JsError::class(&["NoLocalSpeechError"], "No speech recognized")
}
pub fn is_no_local_speech_error(error: &JsError) -> bool {
    error.is("NoLocalSpeechError")
}
pub fn qing_yu_unavailable_error() -> JsError {
    JsError::class(&["QingYuUnavailableError"], "Selected local QingYu engine unavailable")
}
pub fn is_qing_yu_unavailable_error(error: &JsError) -> bool {
    error.is("QingYuUnavailableError")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedLocalAsr {
    /// `qingyu-xasr`, `qingyu-qwen` or `qingyu-sensevoice`.
    pub model: &'static str,
    pub port: u16,
}

impl SharedLocalAsr {
    pub(crate) fn to_json(self) -> Value {
        json!({ "model": self.model, "port": self.port })
    }
}

const fn shared(model: &'static str, port: u16) -> Option<SharedLocalAsr> {
    Some(SharedLocalAsr { model, port })
}

/// Even empty values can be an explicit opt-out.
pub fn can_share_local_asr(env: &Env) -> bool {
    ["ASR_HTTP_URL", "ASR_CLI_PYTHON", "ASR_CLI_SCRIPT", "ASR_SERVICE_COMMAND", "ASR_MODEL_PATH"].iter().all(|key| env.get(key).is_none())
}

/// Reads only bounded, local settings files. An address in another app's file
/// is never a destination, a command from it never runs, and its contents are
/// never logged.
fn read_settings(file: &str) -> Option<Value> {
    use std::io::Read;
    let handle = open_no_follow(file).ok()?;
    let info = stat_file(&handle).ok()?;
    if !info.is_file || info.size > SETTINGS_LIMIT {
        return None;
    }
    let mut data = Vec::new();
    handle.take(info.size + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 != info.size {
        return None;
    }
    parse(&String::from_utf8_lossy(&data)).ok().filter(Value::is_object)
}

/// Call only with values from the shared integrations file, after ruling out
/// process and per-Bot overrides. A URL alone never proves installer ownership.
pub fn is_default_asr_install(home: &str, env: &Env) -> bool {
    if env.get("ASR_HTTP_URL") != Some(DEFAULT_ASR_URL) {
        return false;
    }
    let root = path::join(&[home, ".tarobot", "integrations", "qwen3-asr"]);
    let python = path::join(&[&root, ".venv", "bin", "python"]);
    // The installer's shlex.join, without parsing or executing shell text.
    let quote = |word: &str| if re!(r"^[a-zA-Z0-9_@%+=:,./-]+$").test(word) { word.to_owned() } else { format!("'{}'", word.replace('\'', "'\"'\"'")) };
    let restart = [&python, &path::join(&[&root, "service-control.py"]), "--dir", &root, "--restart"].map(quote).join(" ");
    if env.get("ASR_CLI_PYTHON") != Some(&python)
        || env.get("ASR_CLI_SCRIPT") != Some(&path::join(&[&root, "transcribe.py"]))
        || env.get("ASR_SERVICE_COMMAND") != Some(&restart)
    {
        return false;
    }
    let Some(record) = read_settings(&path::join(&[&root, "installation.json"])) else { return false };
    let model = env.get("ASR_MODEL_PATH").filter(|model| !model.is_empty());
    record.f64_prop("format") == Some(1.0)
        && record.f64_prop("port") == Some(8412.0)
        && record.bool_prop("ready") == Some(true)
        && record.bool_prop("service") == Some(true)
        && record.prop("installationId").is_some_and(ValueExt::truthy)
        && model.is_some()
        && record.str_prop("modelPath") == model
}

/// The port chosen in the QingYu settings, if one of its local services is.
pub fn qing_yu_port(env: &Env) -> Option<u16> {
    let filled = |name: &str| env.get(name).filter(|value| !value.is_empty());
    let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).filter(|home| !home.is_empty());
    let base = match filled("QINGYU_DATA_DIR") {
        Some(directory) => directory.to_owned(),
        None if cfg!(target_os = "macos") => path::join(&[home?, "Library", "Application Support", "QingYuIME"]),
        None if cfg!(windows) => path::join(&[filled("APPDATA")?, "QingYuIME"]),
        None => return None,
    };
    if !path::is_absolute(&base) || re!(r"^[\\/]{2}").test(&base) {
        return None;
    }
    let data = read_settings(&path::join(&[&base, "settings.json"]))?;
    if data.str_prop("asrMode") != Some("localQwenHTTP") {
        return None;
    }
    let url = trim(data.str_prop("localQwenURL")?);
    let url = url.strip_suffix('/').unwrap_or(url);
    [8412, 18412, 18413, 18414].into_iter().find(|port| url == format!("http://127.0.0.1:{port}"))
}

/// `/health` accepts no file name; `/transcribe` receives only a temporary WAV.
async fn loopback(port: u16, signal: Option<&AbortSignal>, wav: Option<&str>) -> Res<String> {
    let (path, limit) = if wav.is_some() { ("/transcribe", 1024 * 1024) } else { ("/health", 8192) };
    let body = wav.map(|wav| stringify(&json!({ "path": wav })));
    let response = http::loopback(port, path, body, limit, signal).await?;
    match response.status {
        200 => Ok(trim(&response.text).to_owned()),
        // The bundled QingYu workers reserve 422 for empty recognition.
        422 if wav.is_some() => Err(no_local_speech_error()),
        status => Err(JsError::new(format!("Local speech service returned HTTP {status}"))),
    }
}

/// `GET /health` of a port, replaced in tests.
pub type Probe = Rc<dyn Fn(u16, AbortSignal) -> LocalFuture<'static, Res<String>>>;

#[derive(Clone, Default)]
pub struct FindOptions {
    pub selected: Option<u16>,
    pub signal: Option<AbortSignal>,
    pub probe: Option<Probe>,
    pub wait_ms: f64,
    /// 1000 when absent.
    pub retry_ms: Option<f64>,
}

enum Health {
    /// Nothing usable answered.
    Unknown,
    /// The connection was refused.
    Absent,
    /// The shared service.
    Standard,
    Worker(Value),
}

impl Health {
    fn worker(&self) -> Option<&Value> {
        match self {
            Self::Worker(info) => Some(info),
            _ => None,
        }
    }
}

fn is_qwen(info: &Value) -> bool {
    info.str_prop("service") == Some("qingyu-local-v1") && info.str_prop("model") == Some("Qwen3-ASR-0.6B")
}
fn ready(info: &Value) -> bool {
    info.bool_prop("ok") == Some(true) && info.str_prop("state") == Some("ready")
}
/// Older workers report no state.
fn ready_or_silent(info: &Value) -> bool {
    info.bool_prop("ok") == Some(true) && (info.prop("state").is_none() || info.str_prop("state") == Some("ready"))
}
fn xasr_ready(info: &Value) -> bool {
    ready_or_silent(info) && info.str_prop("service") == Some("qingyu-xasr-v1") && info.str_prop("model") == Some("X-ASR-zh-en-480ms-int8")
}
fn sense_voice_ready(info: &Value) -> bool {
    // The standalone QingYu worker reports only these two fields.
    ready_or_silent(info) && info.str_prop("model") == Some("SenseVoiceSmall-int8")
}
fn handing_over(info: &Value) -> bool {
    matches!(info.str_prop("state"), Some("standby" | "loading"))
}

impl FindOptions {
    async fn health(&self, port: u16) -> Res<Health> {
        let signal = self.signal.as_ref();
        tb_js::abort::check(signal)?;
        let answer = async {
            match &self.probe {
                Some(probe) => probe(port, signal.cloned().unwrap_or_else(|| tb_js::AbortController::new().signal())).await,
                None => loopback(port, signal, None).await,
            }
        };
        let answer = tokio::time::timeout(std::time::Duration::from_millis(HEALTH_TIMEOUT_MS), answer).await;
        tb_js::abort::check(signal)?;
        Ok(match answer {
            Ok(Ok(raw)) if port == 8412 && raw == "ok" => Health::Standard,
            Ok(Ok(raw)) if raw.starts_with('{') => parse(&raw).map_or(Health::Unknown, Health::Worker),
            Ok(Err(error)) if error.has_code("ECONNREFUSED") => Health::Absent,
            _ => Health::Unknown,
        })
    }

    /// Waits for the next look, or returns false when the time is over.
    async fn wait(&self, until: f64) -> Res<bool> {
        let remaining = until - time::now_ms() as f64;
        if remaining <= 0.0 {
            return Ok(false);
        }
        let pause = crate::numbers::millis(remaining.min(self.retry_ms.unwrap_or(1000.0)));
        match &self.signal {
            Some(signal) => signal
                .race(async {
                    time::sleep(pause).await;
                    Ok(())
                })
                .await
                .map_err(|_| crate::exec::aborted())?,
            None => time::sleep(pause).await,
        }
        Ok(true)
    }
}

/// Only a refused connection means that the default service is absent. A busy,
/// restarting, custom or slow server still owns its recordings; `None` means
/// that it should be used.
pub async fn find_shared_local_asr(options: FindOptions) -> Res<Option<SharedLocalAsr>> {
    let until = time::now_ms() as f64 + options.wait_ms;
    let mut selected = options.selected;
    loop {
        if let Some(port) = selected.filter(|port| *port != 8412) {
            if let Health::Worker(info) = options.health(port).await? {
                if port == 18414 && xasr_ready(&info) {
                    return Ok(shared("qingyu-xasr", port));
                }
                if port == 18413 && sense_voice_ready(&info) {
                    return Ok(shared("qingyu-sensevoice", port));
                }
                if port == 18412 && is_qwen(&info) {
                    if ready(&info) {
                        return Ok(shared("qingyu-qwen", port));
                    }
                    // QingYu's resident Qwen goes into standby while the
                    // shared service owns the model.
                    if info.str_prop("state") == Some("standby") && matches!(options.health(8412).await?, Health::Standard) {
                        return Ok(None);
                    }
                    if handing_over(&info) && options.wait(until).await? {
                        continue;
                    }
                }
            }
            return Err(qing_yu_unavailable_error());
        }
        match options.health(8412).await? {
            Health::Standard => return Ok(None),
            Health::Absent => {}
            other => {
                let info = other.worker();
                return Ok(if info.is_some_and(xasr_ready) {
                    shared("qingyu-xasr", 8412)
                } else if info.is_some_and(sense_voice_ready) {
                    shared("qingyu-sensevoice", 8412)
                } else {
                    None
                });
            }
        }
        if selected == Some(8412) {
            // The shared Qwen preset uses the resident worker when the
            // standard service is absent. Never pick SenseVoice instead.
            selected = Some(18412);
            continue;
        }
        let (qwen, sense) = tokio::try_join!(options.health(18412), options.health(18413))?;
        let resident = qwen.worker().filter(|info| is_qwen(info));
        if resident.is_some_and(ready) {
            return Ok(shared("qingyu-qwen", 18412));
        }
        if sense.worker().is_some_and(sense_voice_ready) {
            return Ok(shared("qingyu-sensevoice", 18413));
        }
        // Allow the resident worker to finish handing over to or from the
        // default service. Asking for its state never makes it load.
        let waits = resident.is_some_and(|info| info.bool_prop("ok") == Some(false) && handing_over(info));
        if !waits || !options.wait(until).await? {
            return Ok(None);
        }
    }
}

pub async fn transcribe_shared_wav(route: SharedLocalAsr, wav: &str, timeout_ms: u64, signal: Option<&AbortSignal>) -> Res<String> {
    tb_js::abort::check(signal)?;
    let text = tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), loopback(route.port, signal, Some(wav)))
        .await
        .unwrap_or_else(|_| Err(crate::exec::aborted()))?;
    tb_js::abort::check(signal)?;
    if text.is_empty() {
        return Err(JsError::new("Local speech service returned an empty transcript"));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Temp, local};
    use std::cell::RefCell;
    use tb_js::AbortController;

    const QWEN: &str = r#"{"ok":true,"state":"ready","model":"Qwen3-ASR-0.6B","service":"qingyu-local-v1"}"#;
    const LOADING: &str = r#"{"ok":false,"state":"loading","model":"Qwen3-ASR-0.6B","service":"qingyu-local-v1"}"#;
    const STANDBY: &str = r#"{"ok":false,"state":"standby","model":"Qwen3-ASR-0.6B","service":"qingyu-local-v1"}"#;
    const SENSE: &str = r#"{"ok":true,"model":"SenseVoiceSmall-int8"}"#;
    const XASR: &str = r#"{"ok":true,"service":"qingyu-xasr-v1","model":"X-ASR-zh-en-480ms-int8"}"#;
    const REFUSED: &str = "refused";

    type Asked = Rc<RefCell<Vec<u16>>>;

    /// `answers` are those of the ports 8412, 18412, 18413 and 18414; `!` in
    /// front makes one an error.
    fn probe(answers: [&'static str; 4]) -> (FindOptions, Asked) {
        let asked = Asked::default();
        let seen = asked.clone();
        let probe: Probe = Rc::new(move |port, _| {
            seen.borrow_mut().push(port);
            let answer = answers[usize::from(port != 8412) * usize::from(port.saturating_sub(18411))];
            Box::pin(async move {
                match answer.strip_prefix('!') {
                    Some(message) => Err(JsError::new(message)),
                    None if answer == REFUSED => Err(JsError::new("not listening").with_code("ECONNREFUSED")),
                    None => Ok(answer.to_owned()),
                }
            })
        });
        (FindOptions { probe: Some(probe), ..FindOptions::default() }, asked)
    }
    async fn find(answers: [&'static str; 4]) -> Option<SharedLocalAsr> {
        find_shared_local_asr(probe(answers).0).await.unwrap()
    }

    #[test]
    fn explicit_settings_are_left_alone() {
        assert!(can_share_local_asr(&[("TINGWU_ASR_DIR", "/x")].into_iter().collect()));
        for key in ["ASR_HTTP_URL", "ASR_CLI_PYTHON", "ASR_CLI_SCRIPT", "ASR_SERVICE_COMMAND", "ASR_MODEL_PATH"] {
            for value in ["", "custom"] {
                assert!(!can_share_local_asr(&[(key, value)].into_iter().collect()));
            }
        }
    }

    #[test]
    fn only_a_refused_connection_leads_to_the_other_ports() {
        local(async {
            for answer in ["ok", "bad JSON", "{}", "{", "!timeout", "!busy"] {
                let (options, asked) = probe([answer, QWEN, SENSE, XASR]);
                assert_eq!(find_shared_local_asr(options).await.unwrap(), None);
                assert_eq!(*asked.borrow(), [8412]);
            }
            assert_eq!(find([SENSE, REFUSED, REFUSED, REFUSED]).await, shared("qingyu-sensevoice", 8412));
            assert_eq!(find([XASR, REFUSED, REFUSED, REFUSED]).await, shared("qingyu-xasr", 8412));
        });
    }

    #[test]
    fn a_worker_must_be_known_and_ready_on_its_own_port() {
        local(async {
            for qwen in [
                SENSE,
                r#"{"ok":true,"state":"ready","model":"Qwen3-ASR-0.6B","service":"unknown"}"#,
                r#"{"ok":true,"state":"standby","model":"Qwen3-ASR-0.6B","service":"qingyu-local-v1"}"#,
                r#"{"ok":false,"state":"ready","model":"Qwen3-ASR-0.6B","service":"qingyu-local-v1"}"#,
                r#"{"ok":true,"state":"ready","model":"","service":"qingyu-local-v1"}"#,
            ] {
                assert_eq!(find([REFUSED, qwen, r#"{"ok":true}"#, XASR]).await, None, "{qwen}");
            }
            assert_eq!(find([REFUSED, "null", r#"{"ok":true,"model":"SenseVoiceSmall-int8","state":"failed"}"#, XASR]).await, None);
            assert_eq!(find([REFUSED, QWEN, SENSE, XASR]).await, shared("qingyu-qwen", 18412));
            assert_eq!(find([REFUSED, STANDBY, SENSE, XASR]).await, shared("qingyu-sensevoice", 18413));
        });
    }

    #[test]
    fn loading_is_waited_for_only_when_asked() {
        local(async {
            let primary = |asked: &Asked| asked.borrow().iter().filter(|port| **port == 8412).count();
            let loading = [REFUSED, LOADING, "{}", "{}"];
            let (options, asked) = probe(loading);
            assert_eq!(find_shared_local_asr(options).await.unwrap(), None);
            assert_eq!(primary(&asked), 1);
            let (options, asked) = probe(loading);
            let waits = FindOptions { wait_ms: 60.0, retry_ms: Some(1.0), ..options };
            assert_eq!(find_shared_local_asr(waits).await.unwrap(), None);
            assert!(primary(&asked) > 1);
            let controller = AbortController::new();
            let waits = FindOptions { wait_ms: 30_000.0, signal: Some(controller.signal()), ..probe(loading).0 };
            tb_js::spawn(async move {
                time::sleep(5).await;
                controller.abort();
            });
            assert!(find_shared_local_asr(waits).await.unwrap_err().is("AbortError"));
        });
    }

    #[test]
    fn a_chosen_engine_is_used_or_reported_never_replaced() {
        local(async {
            let choose = async |port, answers| {
                let (options, asked) = probe(answers);
                let found = find_shared_local_asr(FindOptions { selected: Some(port), ..options }).await;
                let asked = asked.borrow().clone();
                (found, asked)
            };
            for (port, model) in [(18412, "qingyu-qwen"), (18413, "qingyu-sensevoice"), (18414, "qingyu-xasr")] {
                let (found, asked) = choose(port, ["ok", QWEN, SENSE, XASR]).await;
                assert_eq!((found.unwrap(), asked), (shared(model, port), vec![port]));
            }
            assert_eq!(choose(8412, [XASR, QWEN, SENSE, XASR]).await.0.unwrap(), shared("qingyu-xasr", 8412));
            // Its Qwen preset continues with the resident worker, never with SenseVoice.
            let (found, asked) = choose(8412, [REFUSED, QWEN, SENSE, XASR]).await;
            assert_eq!((found.unwrap(), asked), (shared("qingyu-qwen", 18412), vec![8412, 18412]));
            assert!(is_qing_yu_unavailable_error(&choose(8412, [REFUSED, REFUSED, SENSE, XASR]).await.0.unwrap_err()));
            assert_eq!(choose(18412, ["ok", STANDBY, SENSE, XASR]).await.0.unwrap(), None);
            for answer in [
                SENSE,
                REFUSED,
                r#"{"ok":false,"service":"qingyu-xasr-v1","model":"X-ASR-zh-en-480ms-int8"}"#,
                r#"{"ok":true,"service":"other","model":"X-ASR-zh-en-480ms-int8"}"#,
                r#"{"ok":true,"state":"loading","service":"qingyu-xasr-v1","model":"X-ASR-zh-en-480ms-int8"}"#,
            ] {
                assert!(is_qing_yu_unavailable_error(&choose(18414, ["ok", QWEN, SENSE, answer]).await.0.unwrap_err()), "{answer}");
            }
        });
    }

    #[test]
    fn only_known_local_choices_are_read_from_the_settings() {
        let temp = Temp::new();
        let home: Env = [("QINGYU_DATA_DIR", temp.0.as_str())].into_iter().collect();
        let save = |mode: &str, url: &str| temp.write("settings.json", stringify(&json!({ "asrMode": mode, "localQwenURL": url })));
        assert_eq!(qing_yu_port(&home), None);
        for (url, port) in [("http://127.0.0.1:18414", 18414), (" http://127.0.0.1:18413/ ", 18413), ("http://127.0.0.1:8412", 8412)] {
            save("localQwenHTTP", url);
            assert_eq!(qing_yu_port(&home), Some(port));
        }
        for (mode, url) in [
            ("openai", "http://127.0.0.1:18414"),
            ("localQwenHTTP", "http://127.0.0.1:9999"),
            ("localQwenHTTP", "http://127.0.0.1:18414@invalid.example"),
            ("localQwenHTTP", "http://127.0.0.1:18414/extra"),
            ("localQwenHTTP", "http://127.0.0.1:18414//"),
        ] {
            save(mode, url);
            assert_eq!(qing_yu_port(&home), None, "{url}");
        }
        for text in ["{".to_owned(), "[]".to_owned(), " ".repeat(262_145)] {
            temp.write("settings.json", text);
            assert_eq!(qing_yu_port(&home), None);
        }
        for folder in ["relative", "//server/share"] {
            assert_eq!(qing_yu_port(&[("QINGYU_DATA_DIR", folder)].into_iter().collect()), None);
        }
        #[cfg(target_os = "macos")]
        {
            temp.write("Library/Application Support/QingYuIME/settings.json", r#"{"asrMode":"localQwenHTTP","localQwenURL":"http://127.0.0.1:18412"}"#);
            assert_eq!(qing_yu_port(&[("HOME", temp.0.as_str())].into_iter().collect()), Some(18412));
            assert_eq!(qing_yu_port(&[("HOME", ""), ("USERPROFILE", temp.0.as_str())].into_iter().collect()), None);
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(temp.path("Library/Application Support/QingYuIME/settings.json"), temp.path("link.json")).unwrap();
                std::fs::rename(temp.path("link.json"), temp.path("settings.json")).unwrap();
                assert_eq!(qing_yu_port(&home), None);
            }
        }
    }

    #[test]
    fn only_the_installers_own_record_proves_a_default_installation() {
        let temp = Temp::new();
        // A folder whose name the installer had to quote.
        let home = temp.path("it's home");
        let root = path::join(&[&home, ".tarobot", "integrations", "qwen3-asr"]);
        let python = path::join(&[&root, ".venv", "bin", "python"]);
        let model = path::join(&[&root, "models", "Qwen3-ASR-0.6B"]);
        let quoted = |path: &str| format!("'{}'", path.replace('\'', r#"'"'"'"#));
        let command = format!("{} {} --dir {} --restart", quoted(&python), quoted(&path::join(&[&root, "service-control.py"])), quoted(&root));
        let env: Env = [
            ("ASR_HTTP_URL", DEFAULT_ASR_URL),
            ("ASR_CLI_PYTHON", &python),
            ("ASR_CLI_SCRIPT", &path::join(&[&root, "transcribe.py"])),
            ("ASR_MODEL_PATH", &model),
            ("ASR_SERVICE_COMMAND", &command),
        ]
        .into_iter()
        .collect();
        assert!(!is_default_asr_install(&home, &env));
        let record = json!({ "format": 1, "installationId": "test", "ready": true, "service": true, "port": 8412, "modelPath": model });
        let save = |record: &Value| temp.write("it's home/.tarobot/integrations/qwen3-asr/installation.json", stringify(record));
        save(&record);
        assert!(is_default_asr_install(&home, &env));
        for (name, _) in env.iter() {
            let mut other = env.clone();
            other.set(name, "x");
            assert!(!is_default_asr_install(&home, &other), "{name}");
            other.remove(name);
            assert!(!is_default_asr_install(&home, &other), "{name}");
        }
        for (name, value) in [
            ("format", json!(2)),
            ("installationId", json!("")),
            ("ready", json!(1)),
            ("service", json!(false)),
            ("port", json!("8412")),
            ("modelPath", json!("/x")),
        ] {
            let mut other = record.clone();
            other[name] = value;
            save(&other);
            assert!(!is_default_asr_install(&home, &env), "{name}");
        }
    }
}

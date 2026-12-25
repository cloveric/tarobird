//! `src/codex/antigravity-models.ts`
use std::future::Future;
use std::pin::Pin;
use std::time::UNIX_EPOCH;

use tb_engine_kit::child::{ExecOptions, SpawnOptions, Stdio, exec};
use tb_engine_kit::engine_process::spawn_engine;
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::paths::HOST;
use tb_engine_kit::{Signal, Utf8Decoder};
use tb_js::hash::sha256_hex;
use tb_js::json::stringify;
use tb_js::string::{head16, trim};
use tb_js::{Deferred, JsError, Promise, json, re};
use tb_protocol::antigravity_presets::antigravity_preset;
use tb_protocol::config_file_schema::EFFORT_LEVELS;

use crate::antigravity_acp_support::apply_antigravity_child_env;
use crate::config_text::non_empty;
pub use crate::model_choice::ModelChoice as AntigravityModel;
use crate::program::unquote;
use crate::read_cache::ReadCache;
use tb_engine_kit::adapter_account_quota::resolve_platform_home;

pub fn antigravity_preset_effort(model: Option<&str>) -> Option<&'static str> {
    antigravity_preset(model?).map(|(_, effort)| effort.as_str())
}

/// agy models advertises concrete provider variants, not the CLI flag's union.
pub fn parse_antigravity_models(output: &str) -> Vec<AntigravityModel> {
    let mut models: Vec<AntigravityModel> = Vec::new();
    for line in re!(r"\x1b\[[0-9;]*m", "g").replace_all(output, "").split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(row) = re!(r"^([a-zA-Z0-9][a-zA-Z0-9._/-]{0,127})\t(\S[^\t]*)").exec(line) else { continue };
        if models.iter().any(|model| model.id == row.at(1)) {
            continue;
        }
        // A concrete preset already fixes the effort. agy rejects a different
        // --effort even when a sibling model supports it. Family-aware pickers
        // select another concrete ID from this catalog.
        let efforts = std::iter::once("").chain(antigravity_preset_effort(Some(row.at(1)))).collect();
        let label = Some(head16(trim(row.at(2)), 160).to_owned());
        models.push(AntigravityModel { label, ..AntigravityModel::new(row.at(1), efforts) });
    }
    models
}

pub fn antigravity_effort_choices(models: &[AntigravityModel], model: &str) -> Vec<&'static str> {
    // An unspecified/default model can change independently of this App. Never
    // claim its capabilities from the first list row or from another provider.
    if model.is_empty() {
        return vec![""];
    }
    if let Some(exact) = models.iter().find(|item| item.id == model) {
        return exact.efforts.clone();
    }
    let family = re!(r"-(low|medium|high|xhigh|max|ultra)$");
    let variants: Vec<_> = models.iter().filter(|item| family.replace(&item.id, "") == model).collect();
    let offered = |level: &&str| variants.iter().any(|item| item.efforts.contains(level));
    std::iter::once("").chain(EFFORT_LEVELS.into_iter().filter(offered)).collect()
}

/// `agy models` queries the Antigravity backend and can exceed 9–12 s on slower networks or cold starts.
pub const ANTIGRAVITY_MODELS_TIMEOUT_MS: u64 = 15_000;
const OUTPUT_LIMIT: usize = 128 * 1024;

/// What an adapter adds to the question for its own account.
#[derive(Clone, Debug, Default)]
pub struct AntigravityQuotaScope {
    pub executable: String,
    pub credential_revision: String,
    pub cwd: String,
}

/// Bounded read-only discovery; never runs a model turn or exposes stderr.
/// `reread` skips a settled answer but still joins a read in progress.
pub fn discover_antigravity_models(env: &Env, reread: bool) -> Promise<Vec<AntigravityModel>> {
    discover_antigravity_models_with(env, reread, ANTIGRAVITY_MODELS_TIMEOUT_MS, None)
}

pub fn discover_antigravity_models_with(env: &Env, reread: bool, timeout_ms: u64, scope: Option<&AntigravityQuotaScope>) -> Promise<Vec<AntigravityModel>> {
    thread_local!(static CACHE: ReadCache<Vec<AntigravityModel>> = const { ReadCache::new(300_000, 3000) });
    let platform = Platform::current();
    let configured = || non_empty(env.lookup("ANTIGRAVITY_EXECUTABLE", platform)).unwrap_or("agy");
    let executable = unquote(scope.map_or_else(configured, |scope| &scope.executable));
    let cwd = scope.map_or_else(tb_js::path::tmp, |scope| scope.cwd.clone());
    // Key cached catalogs to native sign-in changes without opening credential files.
    let gemini = HOST.join(&[&resolve_platform_home(env, platform), ".gemini"]);
    let account_revision =
        ["antigravity-cli/antigravity-oauth-token", "google_accounts.json", "oauth_creds.json"].map(|file| file_revision(&HOST.join(&[&gemini, file])));
    // Settings and adapter children share a catalog even if App-only variables
    // differ. Include selectors and transport variables used by the native CLI.
    let native = re!(
        r"^(?:AGY_|ANTIGRAVITY_|GEMINI_|GOOGLE_|GCLOUD_|CLOUDSDK_|XDG_|SSL_CERT_|LC_)|^(?:PATH|HOME|USERPROFILE|APPDATA|LOCALAPPDATA|LANG|COMSPEC|NODE_EXTRA_CA_CERTS|(?:HTTPS?|ALL|NO)_PROXY)$",
        "i"
    );
    let ignored = ["AGY_CLI_HIDE_ACCOUNT_INFO", "AGY_CLI_DISABLE_AUTO_UPDATE", "ANTIGRAVITY_EXECUTABLE"];
    let mut native_env: Vec<_> = env.iter().filter(|(name, _)| native.test(name) && !ignored.contains(name)).collect();
    native_env.sort();
    let revision = scope.map(|scope| scope.credential_revision.as_str());
    let key = sha256_hex(stringify(&json!([executable, cwd, native_env, account_revision, revision])));
    let mut child_env = apply_antigravity_child_env(env, platform);
    child_env.remove("CCTB_SEND_TOKEN");
    CACHE.with(|cache| {
        cache.get(key, reread, Vec::is_empty, move || async move {
            let output = read_models(executable, child_env, cwd, timeout_ms).await;
            output.map(|output| parse_antigravity_models(&output)).unwrap_or_default()
        })
    })
}

fn file_revision(file: &str) -> Option<[f64; 4]> {
    let info = std::fs::metadata(file).ok()?;
    let ms =
        |at: std::io::Result<std::time::SystemTime>| at.ok().and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |age| age.as_secs_f64() * 1000.0);
    #[cfg(unix)]
    let (inode, changed) = {
        use std::os::unix::fs::MetadataExt;
        (info.ino() as f64, info.ctime() as f64 * 1000.0 + info.ctime_nsec() as f64 / 1e6)
    };
    #[cfg(not(unix))]
    let (inode, changed) = (0.0, ms(info.created()));
    Some([inode, info.len() as f64, ms(info.modified()), changed])
}

type Output = Pin<Box<dyn Future<Output = tb_js::Res<String>>>>;

/// What `agy models` printed.
fn read_models(executable: String, env: Env, cwd: String, timeout_ms: u64) -> Output {
    if cfg!(windows) {
        return Box::pin(read_from_launcher(executable, env, cwd, timeout_ms));
    }
    let is = |extension: &str| executable.to_lowercase().ends_with(extension);
    let (command, args) = if is(".cmd") || is(".bat") {
        (env.get("ComSpec").filter(|shell| !shell.is_empty()).unwrap_or("cmd.exe").to_owned(), vec!["/d", "/s", "/c", &executable, "models"])
    } else if is(".ps1") {
        ("pwsh".to_owned(), vec!["-NoProfile", "-File", &executable, "models"])
    } else {
        (executable.clone(), vec!["models"])
    };
    let options = ExecOptions {
        env: Some(env),
        cwd: Some(cwd),
        timeout_ms: Some(timeout_ms),
        kill_signal: Signal::SIGKILL,
        max_buffer: OUTPUT_LIMIT,
        windows_hide: true,
        ..ExecOptions::default()
    };
    let running = exec(&command, &args, options);
    Box::pin(async move { Ok(running.await?.stdout) })
}

/// Windows starts npm's launchers through the same code as every engine.
async fn read_from_launcher(executable: String, env: Env, cwd: String, timeout_ms: u64) -> tb_js::Res<String> {
    let options = SpawnOptions {
        env: Some(env),
        cwd: Some(cwd),
        stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe],
        timeout_ms: Some(timeout_ms),
        kill_signal: Signal::SIGKILL,
        ..SpawnOptions::default()
    };
    let child = spawn_engine(&executable, &["models"], options)?;
    let done: Deferred<String> = Deferred::new();
    let output = std::rc::Rc::new(std::cell::RefCell::new((Utf8Decoder::new(), String::new(), 0)));
    child.stderr().resume();
    let (failed, closed, text) = (done.clone(), done.clone(), output.clone());
    child.on_error(move |error| _ = failed.reject(error.clone()));
    child.on_close(move |exit| {
        let text = text.borrow().1.clone();
        closed.settle(if exit.code == Some(0) { Ok(text) } else { Err(JsError::new("model_list_failed")) });
    });
    let (reading, full) = (child.clone(), done.clone());
    child.stdout().on_data(move |chunk| {
        let mut output = output.borrow_mut();
        output.2 += chunk.len();
        if output.2 > OUTPUT_LIMIT {
            drop(output);
            reading.kill(Signal::SIGTERM);
            full.reject(JsError::new("model_output_limit"));
        } else {
            let text = output.0.write(chunk);
            output.1.push_str(&text);
        }
    });
    done.promise().await
}

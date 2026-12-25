//! `src/codex/deepseek-office-fonts.ts`
use tb_engine_kit::Env;
use tb_engine_kit::child::{ExecOptions, Signal, exec_file};
use tb_js::string::compare_code_units;
use tb_js::{JsError, Res, path, re};

use crate::yaml::{self, Kind, Node, Value};

pub const DEEPSEEK_OFFICE_TOOL_TIMEOUT_MS: u64 = 10 * 60_000;

/// Reads the installed CLI's composed config without booting services or
/// evaluating loader expressions. Never include its output in diagnostics: user
/// profile settings can contain credentials. This is macOS-only at caller.
pub async fn read_deep_seek_office_config(executable: &str, home: &str, cwd: &str, env: &Env) -> Res<String> {
    let mut env = env.clone();
    env.set("DSH_HOME", home);
    let options = ExecOptions {
        cwd: Some(cwd.to_owned()),
        env: Some(env),
        timeout_ms: Some(15_000),
        kill_signal: Signal::SIGKILL,
        max_buffer: 2 * 1024 * 1024,
        windows_hide: true,
        ..ExecOptions::default()
    };
    let run = exec_file(executable, &["--profile", "web", "--dump-config"], options);
    match run.result.await {
        Ok(output) => Ok(output.stdout),
        // `execFile` errors can embed stdout and stderr, and hence user secrets.
        Err(_) => Err(JsError::new("DeepSeek Office config inspection was unavailable")),
    }
}

/// Explicit local roots disable Kit's implicit Microsoft Office cloud cache
/// discovery, which can block a worker in a macOS cross-App-data permission
/// request. Retain installed user fonts and downloaded macOS font assets.
pub async fn mac_office_font_directories() -> Res<Vec<String>> {
    let assets = "/System/Library/AssetsV2";
    let home = path::home();
    let mut roots = vec!["/System/Library/Fonts".to_owned(), "/Library/Fonts".to_owned(), path::join(&[&home, "Library", "Fonts"])];
    match tb_js::fs::names(assets).await {
        Ok(names) => {
            let fonts = names.iter().filter(|name| re!(r"^com_apple_MobileAsset_Font\d*$").test(name));
            let mut found: Vec<_> = fonts.map(|name| path::join(&[assets, name])).collect();
            found.sort_by(|a, b| compare_code_units(a, b));
            roots.extend(found);
        }
        Err(error) if ["ENOENT", "EACCES", "EPERM"].iter().any(|code| error.has_code(code)) => {}
        Err(error) => return Err(error),
    }
    Ok(roots)
}

/// Appends a narrow override to the PRIVATE home, retaining the installed
/// profile's composed limits, output ownership and `!!js` nodes. The host never
/// evaluates YAML code. Custom roots, opaque configs and disabled providers are
/// user-owned; leave them alone rather than reconstructing their behavior.
pub fn create_deep_seek_office_font_patch(source: &str, roots: &[String]) -> Res<String> {
    let Provider::Config(config) = office_config(source)? else { return Ok(String::new()) };
    if config.as_ref().is_some_and(|config| config.get("fontDirectories").is_some()) {
        return Ok(String::new());
    }
    let mut patched = config.unwrap_or_else(|| Node::map(Vec::new()));
    let fonts = Node::seq(roots.iter().map(|root| Node::text(root)).collect());
    if let Kind::Map(items) = &mut patched.kind {
        items.push((Node::text("fontDirectories"), fonts));
    }
    let entry = Node::map(vec![
        (Node::text("id"), Node::text("office-kit")),
        (Node::text("name"), Node::text("@deepseek-ai/dsh-office-kit")),
        (Node::text("config"), patched),
    ]);
    Ok(yaml::write(&Node::seq(vec![entry])))
}

/// Bounds a normal Office call beyond the provider's configured conversion and
/// queue allowance. Opaque or custom providers retain their existing turn
/// budget: guessing a shorter deadline could cancel intentional long
/// conversions.
pub fn deep_seek_office_tool_timeout(source: &str) -> Res<Option<u64>> {
    let Provider::Config(config) = office_config(source)? else { return Ok(None) };
    let mut resolved = [60_000.0, 8.0, 2.0];
    for (key, value) in ["timeoutMs", "maxQueuedJobs", "maxConcurrentConversions"].iter().zip(&mut resolved) {
        let Some(node) = config.as_ref().and_then(|config| config.get(key)) else { continue };
        match node.as_scalar().map(|scalar| &scalar.value) {
            Some(Value::Number(number)) if node.tag.is_none() && is_safe(*number) && *number > 0.0 => *value = *number,
            _ => return Ok(None),
        }
    }
    let [conversion, queued, concurrent] = resolved;
    let budget = (2.0 * conversion * (1.0 + (queued / concurrent).ceil())).max(DEEPSEEK_OFFICE_TOOL_TIMEOUT_MS as f64);
    // Avoid Node's overflow-to-one-millisecond timer behavior.
    Ok((is_safe(budget) && budget <= 2_147_483_647.0).then_some(budget as u64))
}

fn is_safe(number: f64) -> bool {
    number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0
}

enum Provider {
    /// Missing, replaced, disabled, or with a config only the harness can read.
    Opaque,
    Config(Option<Node>),
}

fn office_config(source: &str) -> Res<Provider> {
    let invalid = || JsError::new("Invalid DeepSeek config inspection");
    let document = yaml::parse(source).map_err(|_| invalid())?;
    let Kind::Seq(items) = &document.kind else { return Err(invalid()) };
    let text = |node: Option<&Node>, expected: &str| node.and_then(Node::as_str) == Some(expected);
    let mut providers = items.iter().filter(|item| text(item.get("id"), "office-kit"));
    let provider = providers.next();
    if providers.next().is_some() {
        return Err(JsError::new("Ambiguous DeepSeek Office provider"));
    }
    let Some(provider) = provider.filter(|provider| text(provider.get("name"), "@deepseek-ai/dsh-office-kit")) else { return Ok(Provider::Opaque) };
    let enabled = |node: &Node| node.tag.is_none() && node.as_scalar().is_some_and(|scalar| scalar.value == Value::Bool(false));
    if provider.get("disabled").is_some_and(|disabled| !enabled(disabled)) {
        return Ok(Provider::Opaque);
    }
    let config = provider.get("config");
    if config.is_some_and(|config| config.as_map().is_none()) {
        return Ok(Provider::Opaque);
    }
    // Merge keys and alias graphs may supply runtime values not visible as plain keys.
    let references = |node: &Node| matches!(node.kind, Kind::Alias) || node.anchor || node.get("<<").is_some();
    if config.is_some_and(|config| config.any(&references)) {
        return Ok(Provider::Opaque);
    }
    Ok(Provider::Config(config.cloned()))
}

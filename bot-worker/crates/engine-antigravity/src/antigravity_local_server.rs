//! `src/codex/antigravity-local-server.ts`: reads the quota from the local
//! service that a running `agy` keeps on the loopback interface.
//!
//! `classifyAntigravityProcessLine` (a scan of all processes) has no caller
//! left in the worker and is not here.
use std::rc::Rc;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tb_engine_kit::Platform;
use tb_engine_kit::account_quota::{QUOTA_TTL_MS, antigravity_group_models, quota_read_error};
use tb_engine_kit::child::{ExecOptions, exec};
use tb_js::json::ValueExt;
use tb_js::string::{head16, len16, trim};
use tb_js::{AbortSignal, JsError, Map, Promise, Res, Value, hash, json, number, obj, re, time};
use tb_protocol::engine_quota::quota_snapshot_schema;

use crate::antigravity_windows_listeners::list_owned_windows_agy_listeners;

const SUMMARY_PATH: &str = "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const STATUS_PATH: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";
const LOCAL_TIMEOUT_MS: u64 = 2_500;
const WINDOWS_LOOKUP_TIMEOUT_MS: u64 = 4_000;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// The largest time a JavaScript date can hold.
const MAX_DATE_MS: f64 = 8.64e15;

/// Runs a program and answers its standard output.
pub type LocalExecFn = Rc<dyn Fn(&str, Vec<String>, Option<AbortSignal>) -> Promise<String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopbackHost {
    V4,
    V6,
}

impl LoopbackHost {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V4 => "127.0.0.1",
            Self::V6 => "::1",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListeningEndpoint {
    pub host: LoopbackHost,
    pub port: u16,
}

#[derive(Clone)]
pub struct LocalConnectRequest {
    pub endpoint: ListeningEndpoint,
    pub tls: bool,
    pub path: &'static str,
    pub body: &'static str,
    pub signal: Option<AbortSignal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalConnectReply {
    pub status: u16,
    pub text: String,
}

pub type LocalConnectRequestFn = Rc<dyn Fn(LocalConnectRequest) -> Promise<Option<LocalConnectReply>>>;

/// What tests replace.
#[derive(Clone, Default)]
pub struct AntigravityLocalProbeDeps {
    pub exec_file: Option<LocalExecFn>,
    pub request: Option<LocalConnectRequestFn>,
    pub platform: Option<Platform>,
}

fn is_loopback_or_wildcard_host(host: &str) -> bool {
    matches!(trim(host).to_lowercase().as_str(), "127.0.0.1" | "[::1]" | "0.0.0.0" | "[::]" | "*" | "localhost")
}

fn parse_endpoint(endpoint: &str) -> Option<(&str, u16)> {
    let (host, port) = endpoint.rsplit_once(':').filter(|(host, _)| !host.is_empty())?;
    if !re!(r"^\d+$", "").test(port) {
        return None;
    }
    port.parse().ok().filter(|port| *port > 0).map(|port| (host, port))
}

pub fn parse_lsof_listening_ports(stdout: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    for line in re!(r"\r?\n", "").split(stdout) {
        let Some(found) = re!(r"\bTCP\s+([^\s]+)\s+\(LISTEN\)\s*$", "").exec(line) else { continue };
        let Some((host, port)) = parse_endpoint(found.at(1)) else { continue };
        if is_loopback_or_wildcard_host(host) && !ports.contains(&port) {
            ports.push(port);
        }
    }
    ports
}

/// `rejectUnauthorized: false`: the service has a certificate of its own, and
/// the connection never leaves this computer.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Only for addresses on the loopback interface.
fn loopback_client() -> Option<reqwest::Client> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
        .with_no_client_auth();
    let client = reqwest::Client::builder().tls_backend_preconfigured(tls).no_proxy().http1_only();
    client.redirect(reqwest::redirect::Policy::none()).pool_max_idle_per_host(0).build().ok()
}

async fn connect_reply(request: &LocalConnectRequest) -> Option<LocalConnectReply> {
    let ListeningEndpoint { host, port } = request.endpoint;
    let host = if host == LoopbackHost::V6 { "[::1]" } else { host.as_str() };
    let url = format!("{}://{host}:{port}{}", if request.tls { "https" } else { "http" }, request.path);
    let call = loopback_client()?.post(url).header("Content-Type", "application/json").header("Connect-Protocol-Version", "1");
    let mut response = call.body(request.body).send().await.ok()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(LocalConnectReply { status: response.status().as_u16(), text: String::from_utf8_lossy(&body).into_owned() })
}

/// Any failure, a cut answer and one that is too long are all `None`.
pub async fn post_loopback_connect(request: LocalConnectRequest) -> Option<LocalConnectReply> {
    let aborted = async {
        match &request.signal {
            Some(signal) => drop(signal.cancelled().await),
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = aborted => None,
        () = time::sleep(LOCAL_TIMEOUT_MS) => None,
        reply = connect_reply(&request) => reply,
    }
}

fn pool_hash(seed: &str) -> String {
    let mut id = hash::sha256_hex(seed);
    id.truncate(24);
    id
}

fn invalid_date() -> JsError {
    JsError::class(&["RangeError"], "Invalid time value")
}

fn parse_iso_reset(value: Option<&Value>) -> Res<Option<String>> {
    match value {
        Some(Value::Number(number)) => {
            let value = number.as_f64().unwrap_or_default();
            if value <= 0.0 {
                return Ok(None);
            }
            let ms = if value > 1e12 { value } else { value * 1000.0 };
            if ms > MAX_DATE_MS { Err(invalid_date()) } else { Ok(Some(time::iso(ms.trunc() as i64))) }
        }
        // The Unix epoch means "no reset scheduled" (see account_quota.rs iso_time).
        Some(Value::String(text)) if re!(r"^\d{4}-\d\d-\d\dT", "").test(text) => Ok(time::parse(text).filter(|ms| *ms > 0).map(time::iso)),
        _ => Ok(None),
    }
}

fn infer_window_meta(bucket_id: &str, display_name: &str) -> (String, Option<u32>) {
    let lower = format!("{bucket_id} {display_name}").to_lowercase();
    if ["5h", "five hour", "5 hour"].iter().any(|text| lower.contains(text)) {
        return ("5 hours".to_owned(), Some(18_000));
    }
    if lower.contains("week") {
        return ("7 days".to_owned(), Some(604_800));
    }
    let label = [display_name, bucket_id, "Quota"].into_iter().find(|text| !text.is_empty()).unwrap_or_default();
    (head16(label, 120).to_owned(), None)
}

/// A name that can be shown: one line of 1 to 120 characters.
fn shown_name(name: Option<&str>) -> Option<&str> {
    name.map(trim).filter(|name| !name.is_empty() && len16(name) <= 120 && !re!(r"[\x00-\x1f\x7f]", "").test(name))
}

fn fraction(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|value| (0.0..=1.0).contains(value))
}

/// `Math.round((1 - remaining) * 10_000) / 100`
fn used_percent(remaining: f64) -> f64 {
    number::round((1.0 - remaining) * 10_000.0) / 100.0
}

/// `value ?? undefined`
fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

fn pool(name: &str, index: usize, models: Vec<String>, windows: Vec<Value>) -> Value {
    obj! {
        "id": pool_hash(&format!("{name}:{index}")), "label": name, "models": models, "sharing": "model", "availability": "unknown",
        "windows": windows, "balances": Vec::<Value>::new(), "constraints": Vec::<Value>::new(),
    }
}

fn snapshot(pools: Vec<Value>, now: i64) -> Res<Option<Value>> {
    if pools.is_empty() {
        return Ok(None);
    }
    let observed_at = time::iso(now);
    let snapshot = obj! {
        "authMode": "subscription", "capability": obj! { "mode": "active" }, "state": "ready", "availability": "unknown",
        "observedAt": observed_at.clone(), "lastAttemptAt": observed_at, "pools": pools, "constraints": Vec::<Value>::new(), "help": "antigravity_usage",
    };
    quota_snapshot_schema().ok(&snapshot).map(Some).ok_or_else(|| quota_read_error("invalid_response"))
}

/// Decode Connect-RPC `RetrieveUserQuotaSummary` response into TaroBird `QuotaSnapshot`,
/// matching the group/window structure of the CLI usage commands.
pub fn decode_antigravity_local_summary(body: &Value, now: i64) -> Res<Option<Value>> {
    let Value::Object(data) = body else { return Ok(None) };
    // `response` may also be a list, which has no groups.
    let empty = Map::new();
    let nested = match data.get("response") {
        Some(Value::Object(response)) => response,
        Some(Value::Array(_)) => &empty,
        _ => data,
    };
    let Some(groups) = nested.get("groups").and_then(Value::as_array) else { return Ok(None) };
    let (observed_at, expires_at) = (time::iso(now), time::iso(now + QUOTA_TTL_MS));
    let mut pools = Vec::new();
    for (group_index, group) in groups.iter().take(64).enumerate() {
        if !group.is_object() {
            continue;
        }
        let Some(name) = shown_name(group.str_prop("displayName").or_else(|| group.str_prop("name"))) else { continue };
        let Some(buckets) = group.arr_prop("buckets") else { continue };
        let mut windows = Vec::new();
        for (bucket_index, bucket) in buckets.iter().take(32).enumerate() {
            if !bucket.is_object() {
                continue;
            }
            let raw_id =
                bucket.str_prop("bucketId").or_else(|| bucket.str_prop("id")).map_or_else(|| format!("bucket-{bucket_index}"), |id| trim(id).to_owned());
            let id = if re!("^[a-zA-Z0-9_.:-]{1,128}$", "").test(&raw_id) { raw_id.clone() } else { pool_hash(&format!("{raw_id}:{bucket_index}")) };
            let display_name = bucket.str_prop("displayName").or_else(|| bucket.str_prop("name")).map_or(raw_id.as_str(), trim);
            let (label, period) = infer_window_meta(&raw_id, display_name);
            let remaining = bucket.prop("remaining");
            let field = |own: &str, nested: &str| present(bucket.prop(own)).or_else(|| remaining.and_then(|remaining| remaining.prop(nested)));
            let resets_at = parse_iso_reset(field("resetTime", "resetTime"))?;
            let used = fraction(field("remainingFraction", "remainingFraction")).map(used_percent);
            windows.push(obj! {
                "id": id, "label": label, "periodSeconds" ?: period, "resetsAt" ?: resets_at, "availability": "unknown",
                "observedAt": observed_at.clone(), "expiresAt": expires_at.clone(),
                "metric": if used.is_some() { "percent" } else { "unknown" }, "usedPercent" ?: used,
            });
        }
        if !windows.is_empty() {
            pools.push(pool(name, group_index, antigravity_group_models(name, group.prop("description")), windows));
        }
    }
    snapshot(pools, now)
}

/// Decode legacy `GetUserStatus` flat model configs into TaroBird `QuotaSnapshot`.
pub fn decode_antigravity_local_status(body: &Value, now: i64) -> Res<Option<Value>> {
    let configs = body.prop("userStatus").and_then(|status| status.prop("cascadeModelConfigData")).and_then(|cascade| cascade.arr_prop("clientModelConfigs"));
    let Some(configs) = configs else { return Ok(None) };
    let (observed_at, expires_at) = (time::iso(now), time::iso(now + QUOTA_TTL_MS));
    let mut pools = Vec::new();
    for (index, config) in configs.iter().take(64).enumerate() {
        let label = config.str_prop("label").filter(|label| !trim(label).is_empty());
        let Some(name) = shown_name(label.or_else(|| config.str_prop("modelName"))) else { continue };
        let quota = config.prop("quotaInfo");
        let Some(remaining) = fraction(quota.and_then(|quota| quota.prop("remainingFraction"))) else { continue };
        let resets_at = parse_iso_reset(quota.and_then(|quota| quota.prop("resetTime")))?;
        let window = obj! {
            "id": format!("status-{}", pool_hash(&format!("{name}:{index}"))), "label": "Quota", "metric": "percent", "usedPercent": used_percent(remaining),
            "availability": "unknown", "observedAt": observed_at.clone(), "expiresAt": expires_at.clone(), "resetsAt" ?: resets_at,
        };
        pools.push(pool(name, index, vec![name.to_owned()], vec![window]));
    }
    snapshot(pools, now)
}

fn local_exec(platform: Platform) -> LocalExecFn {
    Rc::new(move |file: &str, args: Vec<String>, signal: Option<AbortSignal>| {
        let options = ExecOptions {
            timeout_ms: Some(if platform.is_windows() { WINDOWS_LOOKUP_TIMEOUT_MS } else { LOCAL_TIMEOUT_MS }),
            windows_hide: true,
            max_buffer: 512 * 1024,
            signal,
            ..ExecOptions::default()
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let run = exec(file, &args, options);
        Promise::start(async move { Ok(run.await?.stdout) })
    })
}

/// The loopback listeners of one `agy` process this process started. Empty when there are none yet.
pub async fn list_antigravity_listeners(pid: u32, signal: &AbortSignal) -> Vec<ListeningEndpoint> {
    let platform = Platform::current();
    list_listening_endpoints(&local_exec(platform), platform, pid, Some(signal)).await
}

async fn list_listening_endpoints(exec_file: &LocalExecFn, platform: Platform, pid: u32, signal: Option<&AbortSignal>) -> Vec<ListeningEndpoint> {
    if signal.is_some_and(AbortSignal::is_aborted) {
        return Vec::new();
    }
    if platform.is_windows() {
        return list_owned_windows_agy_listeners(pid, exec_file, signal).await.unwrap_or_default();
    }
    let args = ["-nP", "-iTCP", "-sTCP:LISTEN", "-a", "-p"].map(str::to_owned).into_iter().chain([pid.to_string()]).collect();
    match exec_file("lsof", args, signal.cloned()).await {
        Ok(stdout) => parse_lsof_listening_ports(&stdout).into_iter().map(|port| ListeningEndpoint { host: LoopbackHost::V4, port }).collect(),
        Err(_) => Vec::new(),
    }
}

pub struct LocalQuotaProbe<'a> {
    pub preferred_pids: &'a [u32],
    pub is_preferred_pid_live: Option<Rc<dyn Fn(u32) -> bool>>,
    pub signal: Option<AbortSignal>,
    pub now: Rc<dyn Fn() -> i64>,
    pub deps: AntigravityLocalProbeDeps,
}

/// Probe only verified Bot-owned `agy` worker PIDs over loopback without spawning
/// a new `agy` process or scanning system-wide processes. Returns `None` when no
/// verified Bot-owned local server answers so the caller can fall back to the CLI quota command.
pub async fn probe_antigravity_local_server_quota(options: LocalQuotaProbe<'_>) -> Option<Value> {
    let LocalQuotaProbe { preferred_pids, is_preferred_pid_live, signal, now, deps } = options;
    let aborted = || signal.as_ref().is_some_and(AbortSignal::is_aborted);
    let mut pids: Vec<u32> = Vec::new();
    for pid in preferred_pids {
        if *pid > 0 && !pids.contains(pid) {
            pids.push(*pid);
        }
    }
    let platform = deps.platform.unwrap_or(Platform::current());
    let exec_file = deps.exec_file.unwrap_or_else(|| local_exec(platform));
    let request = deps.request.unwrap_or_else(|| Rc::new(|request| Promise::start(async move { Ok(post_loopback_connect(request).await) })));

    'workers: for pid in pids {
        if aborted() {
            return None;
        }
        let current = || !aborted() && is_preferred_pid_live.as_ref().is_none_or(|is_live| is_live(pid));
        if !current() {
            continue;
        }
        for endpoint in list_listening_endpoints(&exec_file, platform, pid, signal.as_ref()).await {
            for tls in [false, true] {
                for (path, decode) in
                    [(SUMMARY_PATH, decode_antigravity_local_summary as fn(&Value, i64) -> Res<Option<Value>>), (STATUS_PATH, decode_antigravity_local_status)]
                {
                    if !current() {
                        continue 'workers;
                    }
                    let reply = request(LocalConnectRequest { endpoint, tls, path, body: "{}", signal: signal.clone() }).await.ok().flatten();
                    if !current() {
                        continue 'workers;
                    }
                    // What cannot be read is no answer: try the next one.
                    let Some(reply) = reply.filter(|reply| reply.status == 200) else { continue };
                    if let Ok(Some(snapshot)) = json::parse(&reply.text).and_then(|body| decode(&body, now())) {
                        return Some(snapshot);
                    }
                }
            }
        }
    }
    None
}

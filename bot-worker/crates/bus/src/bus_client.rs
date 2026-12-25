//! `src/bus/bus-client.ts`: hands one task to another Bot and waits for its
//! answer.
use std::cell::Cell;
use std::rc::Rc;

use bytes::Bytes;
pub use tb_core_api::BusDelegateInput;
use tb_core_api::BusTalkResponse;
use tb_js::{AbortController, JsError, Res, json, re, time, timer};

use crate::bus_config::{is_peer_allowed, load_bus_config};
use crate::bus_http::post_bus_turn;
use crate::bus_protocol::{
    BUS_PROTOCOL_ERROR, BusProtocolErrorInput, BusTalkRequest, bus_protocol_error, create_bus_talk_request_envelope, parse_bus_talk_response,
};
use crate::bus_registry::{lookup_instance, resolve_channel_root};
use crate::bus_server::MAX_BODY_BYTES;

/// A delegated turn runs a full engine turn on the remote instance, which
/// routinely exceeds 60s. The old 60s default silently aborted long /ask
/// /chain /verify /board runs (and, being retryable, risked re-running them
/// remotely). Default to 30min, overridable via CCTB_DELEGATION_TIMEOUT_MS for
/// operators who want a tighter cap.
pub const DEFAULT_DELEGATION_TIMEOUT_MS: u64 = 30 * 60_000;

pub fn resolve_default_delegation_timeout_ms() -> u64 {
    let raw = std::env::var_os("CCTB_DELEGATION_TIMEOUT_MS").map(|raw| raw.to_string_lossy().into_owned());
    parse_delegation_timeout_ms(raw.as_deref())
}

/// `raw` is the value of `CCTB_DELEGATION_TIMEOUT_MS`.
pub fn parse_delegation_timeout_ms(raw: Option<&str>) -> u64 {
    // `Number.parseInt(raw, 10)`
    let digits = raw.and_then(|raw| re!(r"^\s*\+?(\d+)").exec(raw));
    let parsed = digits.map_or(0.0, |digits| digits.at(1).parse::<f64>().unwrap_or(0.0));
    if parsed.is_finite() && parsed > 0.0 { parsed as u64 } else { DEFAULT_DELEGATION_TIMEOUT_MS }
}

/// A longer delay than this makes a JavaScript timer fire at once.
const TIMEOUT_MAX: u64 = i32::MAX as u64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AbortKind {
    Timeout,
    Cancelled,
}

struct Delegation {
    input: BusDelegateInput,
}

impl Delegation {
    fn error(&self, code: &str, retryable: bool, message: String) -> JsError {
        let from_instance = Some(self.input.target_instance.clone());
        bus_protocol_error(BusProtocolErrorInput { message, code: code.to_owned(), retryable, from_instance, protocol_version: None })
    }

    /// Without the name of the peer, which never took part.
    fn refused(&self, code: &str, retryable: bool, message: String) -> JsError {
        bus_protocol_error(BusProtocolErrorInput { message, code: code.to_owned(), retryable, ..BusProtocolErrorInput::default() })
    }

    fn cancelled(&self) -> JsError {
        self.error("cancelled", false, format!("Delegation to \"{}\" was cancelled", self.input.target_instance))
    }

    fn throw_if_cancelled(&self) -> Res {
        match &self.input.abort_signal {
            Some(signal) if signal.is_aborted() => Err(self.cancelled()),
            _ => Ok(()),
        }
    }

    async fn check_permission(&self) -> Res {
        let bus_config = load_bus_config(&self.input.state_dir).await;
        self.throw_if_cancelled()?;
        let Some(bus_config) = bus_config else {
            return Err(self.refused("bus_disabled", false, "Bus is not enabled on this instance".to_owned()));
        };
        if !is_peer_allowed(&bus_config, &self.input.target_instance) {
            let message = format!("Instance \"{}\" is not in the peer list", self.input.target_instance);
            return Err(self.refused("peer_not_allowed", false, message));
        }
        if self.input.depth >= bus_config.max_depth {
            let message = format!("Max delegation depth ({}) exceeded", bus_config.max_depth);
            return Err(self.refused("max_depth_exceeded", false, message));
        }
        Ok(())
    }

    fn invalid_response(&self) -> JsError {
        self.error("invalid_response", false, format!("Invalid bus response from \"{}\"", self.input.target_instance))
    }

    async fn talk(&self, url: &str, headers: &[(&'static str, String)], body: Bytes, controller: &AbortController) -> Res<BusTalkResponse> {
        let signal = controller.signal();
        let target = self.input.target_instance.as_str();
        for attempt in 0_u32.. {
            let response = post_bus_turn(url, headers, body.clone(), &signal).await?;
            let payload = json::parse(&response.body).map_err(|_| self.invalid_response())?;
            let parsed = parse_bus_talk_response(&payload).filter(|parsed| !parsed.success || (200..300).contains(&response.status));
            let Some(parsed) = parsed else { return Err(self.invalid_response()) };
            if parsed.success {
                return Ok(parsed);
            }
            // Only the HTTP admission gate proves this turn has not executed. An
            // engine can return the same code in an HTTP 200 response; never resend it.
            if response.status == 503
                && parsed.error_code.as_deref() == Some("server_busy")
                && parsed.retryable == Some(true)
                && parsed.from_instance.as_deref() == Some(target)
                && attempt < 3
            {
                time::sleep(200 * 2_u64.pow(attempt)).await;
                self.check_permission().await?;
                signal.throw_if_aborted()?;
                continue;
            }
            return Err(bus_protocol_error(BusProtocolErrorInput {
                message: parsed.error.unwrap_or_else(|| format!("Delegation to \"{target}\" failed")),
                code: parsed.error_code.unwrap_or_else(|| "unknown".to_owned()),
                retryable: parsed.retryable.unwrap_or(false),
                from_instance: Some(parsed.from_instance.unwrap_or_else(|| target.to_owned())),
                protocol_version: parsed.protocol_version,
            }));
        }
        unreachable!("the loop only ends with a result")
    }

    async fn run(self) -> Res<BusTalkResponse> {
        self.throw_if_cancelled()?;
        self.check_permission().await?;

        let input = &self.input;
        let target_name = input.target_instance.as_str();
        let envelope = create_bus_talk_request_envelope(BusTalkRequest {
            from_instance: input.from_instance.clone(),
            prompt: input.prompt.clone(),
            depth: input.depth + 1,
            ..BusTalkRequest::default()
        });
        let body = Bytes::from(json::stringify(&envelope.to_value()));

        // Reject oversized payloads locally (before the network round trip) so we don't
        // depend on the server's 413 flush racing a socket teardown — same non-retryable
        // semantics, no wasted connection.
        if body.len() > MAX_BODY_BYTES {
            let message = format!("Delegation to \"{target_name}\" exceeds the {MAX_BODY_BYTES}-byte request limit");
            return Err(self.error("request_too_large", false, message));
        }

        let channel_root = resolve_channel_root(&input.state_dir);
        // lookup_instance probes the bus port, so a returned entry means the
        // server is actually reachable. A redundant PID check here would only
        // add false positives (PID alive but bus dead) — ECONNREFUSED from the
        // POST below gives us a more accurate error anyway.
        let target = lookup_instance(&channel_root, target_name).await?;
        self.throw_if_cancelled()?;
        let Some(target) = target else {
            let message = format!("Instance \"{target_name}\" is not running or not registered on the bus");
            return Err(self.refused("instance_unavailable", true, message));
        };

        let url = format!("http://127.0.0.1:{}/api/talk", target.port);
        let controller = AbortController::new();
        let timeout_ms = input.timeout_ms.unwrap_or_else(resolve_default_delegation_timeout_ms);
        let abort_kind: Rc<Cell<Option<AbortKind>>> = Rc::default();
        let abort = |kind: AbortKind| {
            let (controller, abort_kind) = (controller.clone(), abort_kind.clone());
            move || {
                if !controller.signal().is_aborted() {
                    abort_kind.set(Some(kind));
                    controller.abort();
                }
            }
        };
        let delay = if (1..=TIMEOUT_MAX).contains(&timeout_ms) { timeout_ms } else { 1 };
        let _timeout = timer::set_timeout(delay, abort(AbortKind::Timeout));
        let on_abort = abort(AbortKind::Cancelled);
        let _listener = input.abort_signal.as_ref().map(|signal| signal.on_abort(move |_| on_abort()));

        let mut headers = vec![("content-type", "application/json".to_owned())];
        if !target.secret.is_empty() {
            headers.push(("authorization", format!("Bearer {}", target.secret)));
        }

        // The delay between attempts ends with the signal as well.
        let error = match controller.signal().race(self.talk(&url, &headers, body, &controller)).await {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        // Cancellation/deadline also cover response-body reads. Never turn a local
        // abort into an invalid-response or unavailable-service error.
        match abort_kind.get() {
            Some(AbortKind::Cancelled) => return Err(self.cancelled()),
            // Not retryable: the remote turn may still be running, so an automatic retry
            // would double-execute it. The operator can resend deliberately if needed.
            Some(AbortKind::Timeout) => {
                let message = format!("Delegation to \"{target_name}\" timed out after {} seconds", timeout_ms.div_ceil(1000));
                return Err(self.error("timeout", false, message));
            }
            None => {}
        }
        if error.is(BUS_PROTOCOL_ERROR) {
            return Err(error);
        }
        Err(match error.code() {
            Some("BUS_RESPONSE_TOO_LARGE") => {
                let message = format!("Response from \"{target_name}\" exceeds the 16 MiB limit; the task was not resent");
                self.error("response_too_large", false, message)
            }
            Some("ECONNREFUSED") => self.error("instance_unavailable", true, format!("Delegation to \"{target_name}\" could not reach the bus server")),
            // Only a refused connection proves the target never accepted this request.
            // A reset/malformed response may follow completed work: never auto-retry.
            _ => {
                let message =
                    format!("Connection to \"{target_name}\" was lost while waiting for the result; execution may have started and the task was not resent");
                self.error("connection_lost", false, message)
            }
        })
    }
}

pub async fn delegate_to_instance(input: BusDelegateInput) -> Res<BusTalkResponse> {
    Delegation { input }.run().await
}

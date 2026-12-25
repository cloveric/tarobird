//! Proof that a quota reading belongs to one account, without naming it.
use serde::Serialize;
use tb_engine_api::Engine;
use tb_js::string::len16;
use tb_js::{Res, bail, hash, json, re};

/// Internal Gateway-to-Hub capability for matching Host-verified account proofs
/// in memory. Private proofs never enter client-facing DTOs.
pub const ENGINE_QUOTA_ACCOUNT_MATCH_CAPABILITY: &str = "engines.quota.account-match.v1";

tb_js::schema! {
    pub fn quota_account_proof_request_schema() = tb_js::z::strict([
        ("scopeId", scope_identifier()), ("expectedRevision", scope_identifier()),
    ]);
    pub fn quota_account_proof_reply_schema() = tb_js::z::strict([
        ("scopeId", scope_identifier()), ("revision", scope_identifier()),
        ("accountKey", tb_js::z::string().regex("^[0-9a-f]{64}$", "").optional()),
    ]);
}

fn scope_identifier() -> tb_js::z::Schema {
    tb_js::z::string().min(1).max(128).regex("^[a-zA-Z0-9_.:-]+$", "")
}

/// Private, ephemeral evidence: never add this object to a client-protocol reply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaAccountProof {
    pub engine: Engine,
    pub account_key: String,
    pub scope_stamp: String,
}

fn digest(key: &[u8], values: &[&str]) -> Res<String> {
    if key.len() < 32 || values.iter().any(|value| value.is_empty() || len16(value) > 65_536) {
        bail!("scope_unverifiable");
    }
    Ok(hash::hmac_sha256_hex(key, json::stringify(values)))
}

/// Native identifiers carry no length/format contract (Codex 0.170.0 marks both
/// optional). Only a bounded, whitespace-free token is accepted as identity;
/// anything else is "not identified".
fn is_native_account_identifier(value: &str) -> bool {
    re!(r"^[\x21-\x7e]{1,512}$", "").test(value)
}

/// Valid only while the caller can still prove `scope_stamp` is current. A user
/// alone does not identify the billed workspace.
pub fn prove_quota_account(key: &[u8], engine: Engine, scope_stamp: &str, account_id: Option<&str>, user_id: Option<&str>) -> Res<Option<QuotaAccountProof>> {
    let (Some(account_id), Some(user_id)) = (account_id, user_id) else { return Ok(None) };
    if scope_stamp.is_empty() || !is_native_account_identifier(account_id) || !is_native_account_identifier(user_id) {
        return Ok(None);
    }
    let account_key = digest(key, &["quota-account-v1", engine.as_str(), account_id, user_id])?;
    Ok(Some(QuotaAccountProof { engine, account_key, scope_stamp: scope_stamp.to_owned() }))
}

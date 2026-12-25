//! `src/codex/deepseek-account-quota.ts`
use tb_engine_api::Engine;
use tb_js::json::{ValueExt, number_text};
use tb_js::string::trim;
use tb_js::{Res, Value, json, obj, re, time};

use crate::account_quota::{QUOTA_TTL_MS, quota_read_error, safe_snapshot, unavailable_quota};

const MAX_BALANCE_CHARS: usize = 80;
const MAX_WALLETS_PER_LIST: usize = 8;

/// An unsigned decimal or scientific balance ("0E-16", "12.5", "1e21") as the
/// plain decimal text the snapshot's schema accepts. `None` for other number
/// forms, negative values, and values that would only fit by turning a balance
/// into zero.
pub fn normalize_balance_decimal(raw: &str) -> Option<String> {
    let text = trim(raw);
    if text.is_empty() || text.len() > MAX_BALANCE_CHARS || !re!(r"^(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$").test(text) {
        return None;
    }
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    // Beyond a safe integer the original gives up; such a value never fits.
    let exponent = exponent.parse::<i64>().ok().filter(|exponent| exponent.unsigned_abs() < 1 << 53)?;
    let digits = format!("{int_part}{frac_part}");
    let Some(first) = digits.find(|digit| digit != '0') else { return Some("0.00".to_owned()) };
    let sig = digits[first..].trim_end_matches('0');
    // Digits before the decimal point; negative with zeros after it.
    let point = int_part.len() as i64 - first as i64 + exponent;
    let (whole, frac) = match usize::try_from(point) {
        Ok(point) if point >= sig.len() => {
            if point + 3 > MAX_BALANCE_CHARS {
                return None;
            }
            (format!("{sig:0<point$}"), String::new())
        }
        Ok(point) if point > 0 => (sig[..point].to_owned(), sig[point..].to_owned()),
        _ => {
            let zeros = point.unsigned_abs() as usize;
            if 2 + zeros >= MAX_BALANCE_CHARS {
                return None;
            }
            ("0".to_owned(), format!("{}{sig}", "0".repeat(zeros)))
        }
    };
    let cents = |frac: &str| format!("{whole}.{frac:0<2}");
    let formatted = cents(&frac);
    if formatted.len() <= MAX_BALANCE_CHARS {
        return Some(formatted);
    }
    let room = MAX_BALANCE_CHARS.checked_sub(whole.len() + 1).filter(|room| *room >= 2)?;
    let kept = frac[..room.min(frac.len())].trim_end_matches('0');
    // Never round a tiny balance down to zero.
    (whole != "0" || !kept.is_empty()).then(|| cents(kept))
}

fn map_wallets(wallets: &[Value], prefix: &str, now: i64, out: &mut Vec<Value>) -> Res {
    let invalid = || quota_read_error("invalid_response");
    if wallets.len() > MAX_WALLETS_PER_LIST {
        return Err(invalid());
    }
    let mut seen = Vec::new();
    for wallet in wallets {
        let currency = wallet.str_prop("currency").map(|currency| trim(currency).to_uppercase()).ok_or_else(invalid)?;
        if !re!(r"^[A-Za-z0-9._-]{1,16}$").test(&currency) {
            return Err(invalid());
        }
        let balance = match wallet.get("balance") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Number(number)) => number_text(number.as_f64().ok_or_else(invalid)?),
            _ => return Err(invalid()),
        };
        let amount = normalize_balance_decimal(&balance).ok_or_else(invalid)?;
        let id = format!("{prefix}_{}", currency.to_lowercase());
        if seen.contains(&id) {
            return Err(invalid());
        }
        out.push(json!({
            "id": id, "kind": "currency", "amount": amount, "unit": currency,
            "observedAt": time::iso(now), "expiresAt": time::iso(now + QUOTA_TTL_MS),
        }));
        seen.push(id);
    }
    Ok(())
}

/// The answer of DeepSeek Harness's `account.getBalance` as a `QuotaSnapshot`.
pub fn parse_deepseek_account_balance(outcome: Option<&Value>, now: i64, has_api_key: bool) -> Res<Value> {
    let invalid = || quota_read_error("invalid_response");
    let Some(outcome) = outcome.filter(|outcome| !outcome.is_null()) else {
        let (reason, auth_mode) = if has_api_key { ("mode_not_supported", "api_key") } else { ("login_required", "unknown") };
        return Ok(unavailable_quota(Engine::Deepseek, reason, now, auth_mode));
    };
    if outcome.str_prop("status") == Some("failed") {
        return Ok(unavailable_quota(Engine::Deepseek, "native_error", now, "subscription"));
    }
    if outcome.str_prop("status") != Some("ready") {
        return Err(invalid());
    }
    let recharge = outcome.arr_prop("value").ok_or_else(invalid)?;
    let bonus: &[Value] = match outcome.get("bonusWallets") {
        None | Some(Value::Null) => &[],
        Some(wallets) => wallets.as_array().ok_or_else(invalid)?,
    };
    let mut balances = Vec::new();
    map_wallets(recharge, "recharge", now, &mut balances)?;
    map_wallets(bonus, "bonus", now, &mut balances)?;
    let ready = !balances.is_empty();
    let pool = json!({
        "id": "deepseek_wallet", "label": "DeepSeek", "sharing": "shared", "availability": "unknown",
        "windows": [], "balances": balances, "constraints": [],
    });
    safe_snapshot(&obj! {
        "authMode": "subscription", "capability": json!({ "mode": "active" }), "state": if ready { "ready" } else { "unknown" },
        "availability": "unknown", "observedAt": time::iso(now), "lastAttemptAt": time::iso(now),
        "pools": if ready { vec![pool] } else { Vec::new() }, "constraints": json!([]), "help": "deepseek_balance",
    })
}

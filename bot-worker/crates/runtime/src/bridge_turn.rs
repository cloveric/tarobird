//! `src/runtime/bridge-turn.ts`: the budget of a Bot and the usage of its
//! turns.
use tb_engine_api::errors::failed_turn_usage;
use tb_engine_api::{AdapterUsage, Locale};
use tb_engine_kit::usage_pricing::PRICES_CHECKED;
use tb_js::string::to_fixed;
use tb_js::{JsError, Res, warn};
use tb_locale::host_t;
use tb_state::usage_store::{TurnUsage, UsageRecord, UsageStore};

use tb_config::instance_config::{ReadOptions, config_path, load_instance_config, read_validated_config_file};

/// `ExhaustedBudgetState`
#[derive(Clone, Debug, PartialEq)]
pub struct ExhaustedBudget {
    pub budget_usd: f64,
    pub usage: UsageRecord,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordedTurnUsage {
    pub usage: UsageRecord,
    pub reached_budget: bool,
}

/// Unreadable settings mean no budget; reading them has logged why.
pub async fn load_budget_usd(state_dir: &str) -> Option<f64> {
    load_instance_config(state_dir).await.budget_usd
}

pub async fn check_budget_availability(state_dir: &str, budget_usd: Option<f64>, locale: Locale) -> Res<Option<ExhaustedBudget>> {
    // A lenient snapshot can drop a malformed limit. Keep the stricter
    // limit if settings changed while the turn was waiting for admission.
    let options = ReadOptions { require_valid_budget: true, ..ReadOptions::default() };
    let live = read_validated_config_file(&config_path(state_dir), options).await?;
    let budget_usd = match (budget_usd, live.get("budgetUsd").and_then(tb_js::Value::as_f64)) {
        (Some(old), Some(current)) => old.min(current),
        (Some(limit), None) | (None, Some(limit)) => limit,
        (None, None) => return Ok(None),
    };
    let usage = UsageStore::new(state_dir).load().await?;
    let spent = usage.totals.total_cost_usd;
    if spent < budget_usd {
        return Ok(None);
    }
    let message = host_t!(locale, "预算已用尽：${0} / ${1}。请在主机上调整此 Bot 的预算配置后重试。", to_fixed(spent, 4), to_fixed(budget_usd, 2));
    Ok(Some(ExhaustedBudget { budget_usd, usage, message }))
}

/// Record the usage an engine attached to a failed turn
/// (`with_failed_turn_usage`). Best effort: a ledger write that fails must not
/// replace the turn's own error. Returns whether anything was recorded.
pub async fn record_failed_turn_usage(state_dir: &str, error: &JsError, budget_usd: Option<f64>) -> bool {
    let Some(usage) = failed_turn_usage(error) else { return false };
    match record_bridge_turn_usage(state_dir, Some(&usage), budget_usd).await {
        Ok(_) => true,
        Err(error) => {
            warn!("Failed to record the usage of a failed turn: {}", error.message());
            false
        }
    }
}

/// Without `usage` the turn is only counted.
pub async fn record_bridge_turn_usage(state_dir: &str, usage: Option<&AdapterUsage>, budget_usd: Option<f64>) -> Res<RecordedTurnUsage> {
    let store = UsageStore::new(state_dir);
    let Some(usage) = usage else {
        store.record_unmetered().await?;
        return Ok(RecordedTurnUsage { usage: store.load().await?, reached_budget: false });
    };
    store
        .record(TurnUsage {
            input_tokens: usage.input_tokens as f64,
            output_tokens: usage.output_tokens as f64,
            cached_tokens: usage.cached_tokens.map(|tokens| tokens as f64),
            cost_usd: usage.cost_usd,
            estimated_cost_usd: usage.estimated_cost_usd,
            estimate_rates_date: usage.estimated_cost_usd.map(|_| PRICES_CHECKED),
            unpriced: usage.unpriced,
        })
        .await?;
    let usage = store.load().await?;
    let reached_budget = budget_usd.is_some_and(|budget| usage.totals.total_cost_usd >= budget);
    Ok(RecordedTurnUsage { usage, reached_budget })
}

#[cfg(test)]
#[path = "bridge_turn_tests.rs"]
mod tests;

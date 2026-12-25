//! `src/codex/deepseek-goal-usage.ts`: the view of the durable projection the
//! harness plugin keeps. The projection itself runs inside the harness and
//! stays TypeScript.
use tb_js::{schema, z};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

schema! {
    pub fn deepseek_goal_usage_schema() = z::strict([
        ("goalId", z::string().min(1).nullable()),
        ("tokensUsed", z::number().int().nonnegative().max(MAX_SAFE_INTEGER)),
        ("error", z::literal("overflow").optional()),
    ]);
}

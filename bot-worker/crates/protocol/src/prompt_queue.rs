//! `src/client-protocol/prompt-queue.ts`
/// Host-owned, not the CLI's native experimental queue.
pub const PROMPT_QUEUE_CAPABILITY: &str = "prompt-queue.v1";
/// Workers claim ordinary direct-chat input only while holding its execution slot.
pub const PROMPT_QUEUE_PULL_CAPABILITY: &str = "prompt-queue.pull.v1";
/// The worker journals each promotion separately from the original message.
pub const QUEUE_STEER_CAPABILITY: &str = "prompt-queue.steer.v1";
pub const PROMPT_QUEUE_ENGINES: [&str; 8] = ["codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode"];

//! Which efforts the known Codex models offer.
use tb_engine_api::Effort;
use tb_js::string::trim;

pub const CODEX_MODEL_CHOICES: [&str; 12] = [
    "gpt-6-astra",
    "gpt-6.3-astra",
    "gpt-6.2-sol",
    "gpt-6.2-astra",
    "gpt-6.1-terra",
    "gpt-6.1-sol",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-5.5",
];

const CODEX_MODEL_MAX_EFFORT: [(&str, Effort); 15] = [
    ("gpt-6-astra", Effort::Ultra),
    // Verified by Codex CLI 0.177.3's model/list (it also lists "persistent",
    // which TaroBird does not offer yet).
    ("gpt-6.3-astra", Effort::Ultra),
    // Verified by Codex CLI 0.173.0's model/list.
    ("gpt-6.2-sol", Effort::Ultra),
    ("gpt-6.2-astra", Effort::Ultra),
    ("gpt-6.1-terra", Effort::Ultra),
    // Verified against Codex CLI 0.163.0's model catalog on 2026-10-20.
    ("gpt-6.1-sol", Effort::Ultra),
    ("gpt-6-sol", Effort::Ultra),
    ("gpt-6-luna", Effort::Max),
    ("gpt-5.6-sol", Effort::Ultra),
    ("gpt-5.6-terra", Effort::Ultra),
    ("gpt-5.6-luna", Effort::Max),
    ("gpt-5.5", Effort::Xhigh),
    ("gpt-5.4", Effort::Xhigh),
    ("gpt-5.4-mini", Effort::Xhigh),
    ("gpt-5.3-codex-spark", Effort::Xhigh),
];

/// Codex efforts that are modes rather than a rank above ultra; offered only on
/// the models listed here. Verified by Codex CLI 0.177.3's model/list.
const CODEX_MODEL_MODE_EFFORTS: [(&str, &[Effort]); 1] = [("gpt-6.3-astra", &[Effort::Persistent])];

fn rank(effort: Effort) -> Option<u8> {
    match effort {
        Effort::Low => Some(0),
        Effort::Medium => Some(1),
        Effort::High => Some(2),
        Effort::Xhigh => Some(3),
        Effort::Max => Some(4),
        Effort::Ultra => Some(5),
        Effort::Off | Effort::Minimal | Effort::Persistent => None,
    }
}

/// `None` for a model this table does not know.
pub fn known_codex_model_supports_effort(model: Option<&str>, effort: Effort) -> Option<bool> {
    if matches!(effort, Effort::Off | Effort::Minimal) {
        return Some(false);
    }
    let max = known_codex_model_max_effort(model);
    if effort == Effort::Persistent {
        let key = trim(model?).to_lowercase();
        let modes = CODEX_MODEL_MODE_EFFORTS.iter().find(|(known, _)| *known == key);
        return if modes.is_some_and(|(_, efforts)| efforts.contains(&effort)) { Some(true) } else { max.map(|_| false) };
    }
    max.map(|max| rank(effort) <= rank(max))
}

pub fn known_codex_model_max_effort(model: Option<&str>) -> Option<Effort> {
    let key = trim(model?).to_lowercase();
    CODEX_MODEL_MAX_EFFORT.iter().find(|(known, _)| *known == key).map(|(_, effort)| *effort)
}

/// Efforts a Codex model must be verified for before TaroBird offers them.
pub fn is_extended_codex_effort(effort: Option<Effort>) -> bool {
    matches!(effort, Some(Effort::Max | Effort::Ultra | Effort::Persistent))
}

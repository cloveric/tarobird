//! Shared aliases for native goal dispatch and historical reply provenance.
use tb_js::re;

pub fn is_goal_clear_action(action: &str, native_aliases: bool) -> bool {
    re!(r"^(clear|off|reset)$", "i").test(action) || native_aliases && re!(r"^(stop|cancel|none)$", "i").test(action)
}

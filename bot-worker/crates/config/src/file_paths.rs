//! `src/runtime/file-paths.ts`
use tb_js::re;

pub fn is_absolute_file_path(value: &str) -> bool {
    value.starts_with('/') || re!(r"^[A-Za-z]:[\\/]").test(value)
}

fn normalize_for_match(value: &str) -> String {
    value.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

pub fn is_static_placeholder_file_path(value: &str) -> bool {
    let normalized = normalize_for_match(value);
    re!(r"^\/(?:absolute|abs|example|path)(?:\/|$|\.)").test(&normalized)
        || normalized == "/path/to"
        || normalized.starts_with("/path/to/")
        || re!(r"^\/users\/[^/]+\/\.cctb\/example(?:\/|$)").test(&normalized)
}

/// A path that a model copied from an example instead of a real one.
pub fn is_likely_copied_placeholder_file_path(value: &str) -> bool {
    let normalized = normalize_for_match(value);
    if is_static_placeholder_file_path(&normalized) {
        return true;
    }
    let temporary = ["/tmp/", "/private/tmp/", "/var/tmp/", "/var/folders/"].iter().any(|root| normalized.starts_with(root))
        || normalized.starts_with(&format!("{}/", normalize_for_match(&tb_js::path::tmp())));
    temporary && re!("^(?:example|sample|placeholder|absolute|abs|path)(?:[._-]|$)").test(tb_engine_kit::paths::POSIX.basename(&normalized))
}

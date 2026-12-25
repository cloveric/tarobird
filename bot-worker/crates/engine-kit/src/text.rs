//! Text for people, in the languages of `tb-locale`.
use tb_locale::{Arg, Locale};

/// `hostT(locale, key, ...values)` with text values.
pub(crate) fn host_t(locale: Locale, key: &str, values: &[&str]) -> String {
    let values: Vec<_> = values.iter().map(|value| Arg::from(*value)).collect();
    tb_locale::host_t(locale, key, &values)
}

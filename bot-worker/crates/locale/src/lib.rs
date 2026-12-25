//! User-facing text, ported from `src/locales`, `src/runtime/locale.ts` and
//! `src/core/locale.ts`.
//!
//! The English and Japanese tables stay in one data file inside the program
//! and are searched where they are, so no table is built in memory. After a
//! change to `src/locales`, run `npx tsx bot-worker/vectors/locale.ts`; a test
//! fails until that is done.

pub mod background_task_header;
mod catalog;
pub mod core_locale;
pub mod locale;

use std::borrow::Cow;

pub use locale::{LocaleArg, format_placeholders, is_chinese_locale, normalize_locale};
pub use tb_engine_api::Locale;

/// One value for a `{0}` placeholder.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg<'a> {
    Text(Cow<'a, str>),
    /// `undefined`: the placeholder stays as written.
    Missing,
}

impl<'a> From<&'a str> for Arg<'a> {
    fn from(value: &'a str) -> Self {
        Self::Text(value.into())
    }
}
impl<'a> From<&'a String> for Arg<'a> {
    fn from(value: &'a String) -> Self {
        Self::Text(value.as_str().into())
    }
}
impl From<String> for Arg<'_> {
    fn from(value: String) -> Self {
        Self::Text(value.into())
    }
}
impl From<f64> for Arg<'_> {
    fn from(value: f64) -> Self {
        Self::Text(tb_js::json::number_text(value).into())
    }
}
impl<'a, T: Into<Arg<'a>>> From<Option<T>> for Arg<'a> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Missing, Into::into)
    }
}
macro_rules! integers {
    ($($kind:ty)*) => {
        $(impl From<$kind> for Arg<'_> {
            fn from(value: $kind) -> Self {
                Self::Text(value.to_string().into())
            }
        })*
    };
}
integers!(i32 i64 isize u8 u16 u32 u64 usize);

/// `hostT(locale, key, ...values)`: the message for a Chinese source text. A
/// missing or blank locale means Chinese, an unknown one English; text that
/// has no translation is returned as it is. The macro `host_t!` takes the
/// values without the list.
pub fn host_t(locale: impl LocaleArg, key: &str, values: &[Arg]) -> String {
    let language = match locale.tag() {
        Some(tag) if !tb_js::string::trim(tag).is_empty() => normalize_locale(tag, Locale::En),
        _ => Locale::Zh,
    };
    let text = match language {
        // Chinese display override for a disambiguated catalog key.
        Locale::Zh if key == "语言区块" => "语言",
        Locale::Zh => key,
        other => catalog::find(key).map_or(key, |found| if other == Locale::Ja { found.ja } else { found.en }),
    };
    if values.is_empty() { text.to_owned() } else { format_placeholders(text, values) }
}

/// `host_t!(locale, "已完成 {0} 项", count)`
#[macro_export]
macro_rules! host_t {
    ($locale:expr, $key:expr $(,)?) => { $crate::host_t($locale, $key, &[]) };
    ($locale:expr, $key:expr, $($value:expr),+ $(,)?) => {
        $crate::host_t($locale, $key, &[$($crate::Arg::from($value)),+])
    };
}

/// Every translated message as `(key, en, ja)`, for tests and checks.
pub fn messages() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    catalog::all().map(|found| (found.key, found.en, found.ja))
}

/// SHA-256 of the TypeScript sources the data file was made from.
pub fn source_digest() -> &'static [u8] {
    catalog::source_digest()
}

//! `src/runtime/locale.ts`
use tb_engine_api::Locale;
use tb_js::string::trim;
use tb_js::{Value, re, schema, z};

use crate::Arg;

pub struct Language {
    pub code: Locale,
    pub bcp47: &'static str,
    pub intl: &'static str,
    pub native_name: &'static str,
}

pub static SUPPORTED_LANGUAGES: [Language; 3] = [
    Language { code: Locale::Zh, bcp47: "zh-CN", intl: "zh-CN", native_name: "中文" },
    Language { code: Locale::En, bcp47: "en", intl: "en-US", native_name: "English" },
    Language { code: Locale::Ja, bcp47: "ja", intl: "ja-JP", native_name: "日本語" },
];

pub const SUPPORTED_LOCALES: [Locale; 3] = [Locale::Zh, Locale::En, Locale::Ja];

schema! {
    /// Schema for persisted/wire locale tags; accepts any valid BCP-47-like code.
    pub fn locale_schema() = z::string().trim().min(1).max(35);
}

/// Whatever a caller has as a locale: `Locale`, any text, a JSON value, or
/// `None` where the original passes `undefined`.
pub trait LocaleArg {
    fn tag(&self) -> Option<&str>;
}

impl LocaleArg for Locale {
    fn tag(&self) -> Option<&str> {
        Some(self.as_str())
    }
}
impl LocaleArg for str {
    fn tag(&self) -> Option<&str> {
        Some(self)
    }
}
impl LocaleArg for String {
    fn tag(&self) -> Option<&str> {
        Some(self)
    }
}
impl LocaleArg for Value {
    fn tag(&self) -> Option<&str> {
        self.as_str()
    }
}
impl<T: LocaleArg + ?Sized> LocaleArg for &T {
    fn tag(&self) -> Option<&str> {
        (**self).tag()
    }
}
impl<T: LocaleArg> LocaleArg for Option<T> {
    fn tag(&self) -> Option<&str> {
        self.as_ref()?.tag()
    }
}

fn base(tag: &str) -> Option<Locale> {
    Locale::from_name(&trim(tag).split(['-', '_']).next()?.to_lowercase())
}

/// Normalizes a raw locale or BCP-47 tag ("zh-CN", "ja_JP", "en-US") to a
/// supported language, or `fallback` when it is not recognised.
pub fn normalize_locale(raw: impl LocaleArg, fallback: Locale) -> Locale {
    raw.tag().and_then(base).unwrap_or(fallback)
}

/// True when two-language (Chinese/English) Host copy should use its Chinese
/// text. Mirrors `host_t`: a missing or empty locale stays Chinese, every other
/// non-Chinese locale (including "ja") gets the English text.
pub fn is_chinese_locale(locale: impl LocaleArg) -> bool {
    match locale.tag() {
        Some(tag) if !trim(tag).is_empty() => base(tag) == Some(Locale::Zh),
        _ => true,
    }
}

pub fn is_supported_locale(value: impl LocaleArg) -> bool {
    value.tag().and_then(Locale::from_name).is_some()
}

fn language(locale: &str) -> Option<&'static Language> {
    let code = base(locale)?;
    SUPPORTED_LANGUAGES.iter().find(|entry| entry.code == code)
}

pub fn locale_bcp47(locale: &str) -> &str {
    language(locale).map_or(locale, |entry| entry.bcp47)
}

pub fn locale_intl_tag(locale: &str) -> &str {
    language(locale).map_or(locale, |entry| entry.intl)
}

/// Fills `{0}`, `{1}`, …; a placeholder without a value stays as written.
pub fn format_placeholders(template: &str, values: &[Arg]) -> String {
    re!(r"\{(\d+)\}").replace_all_with(template, |caps| match caps.at(1).parse::<usize>().ok().and_then(|index| values.get(index)) {
        Some(Arg::Text(value)) => value.to_string(),
        _ => caps.at(0).to_owned(),
    })
}

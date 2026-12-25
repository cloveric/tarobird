use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Offset, TimeZone, Timelike, Utc};
use chrono_tz::Tz;

use crate::date_parser;
pub use crate::date_parser::days;

/// `Date.now()`
pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |age| age.as_millis() as i64)
}

/// `performance.now()`
pub fn monotonic_ms() -> f64 {
    use std::sync::LazyLock;
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64() * 1000.0
}

pub async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// `new Date(ms).toISOString()`
pub fn iso(ms: i64) -> String {
    match Utc.timestamp_millis_opt(ms).single() {
        Some(time) if (0..=9999).contains(&time.year()) => time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        Some(time) => format!("{}{:06}-{}", if time.year() < 0 { '-' } else { '+' }, time.year().abs(), time.format("%m-%dT%H:%M:%S%.3fZ")),
        None => "Invalid Date".to_owned(),
    }
}

pub fn now_iso() -> String {
    iso(now_ms())
}

/// `Date.parse(text)`, `None` for NaN. A date alone in ISO form is UTC; every
/// other text without an offset is in the time zone of this computer.
pub fn parse(text: &str) -> Option<i64> {
    date_parser::parse(text, |ms| offset_ms(&chrono::Local, ms))
}

/// `Date.parse(text)` on a computer in another time zone, whose clock changes
/// are known until 2099. `None` also for a name nobody knows.
pub fn parse_in(text: &str, zone: &str) -> Option<i64> {
    let zone: Tz = zone.parse().ok()?;
    date_parser::parse(text, |ms| offset_ms(&zone, ms))
}

/// The offset of the local time of `zone` at a time in UTC.
fn offset_ms(zone: &impl TimeZone, ms: i64) -> i64 {
    // `Date` reaches further than chrono. The calendar repeats every 400 years.
    const FAR: i64 = 8_000_000_000_000_000;
    const YEARS_16000_MS: i64 = 40 * 146_097 * 86_400_000;
    let near = if ms > FAR { ms - YEARS_16000_MS } else { ms.max(-FAR) };
    let offset = |time: DateTime<Utc>| zone.offset_from_utc_datetime(&time.naive_utc()).fix().local_minus_utc();
    DateTime::from_timestamp_millis(near).map_or(0, |time| i64::from(offset(time)) * 1000)
}

/// Wall-clock fields in a time zone, as `Intl.DateTimeFormat` reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 is Sunday.
    pub weekday: u32,
    pub offset_minutes: i32,
}

fn fields<Z: TimeZone>(time: DateTime<Z>) -> Parts {
    Parts {
        year: time.year(),
        month: time.month(),
        day: time.day(),
        hour: time.hour(),
        minute: time.minute(),
        second: time.second(),
        weekday: time.weekday().num_days_from_sunday(),
        offset_minutes: time.offset().fix().local_minus_utc() / 60,
    }
}

/// `None` for a name the time zone database does not know.
pub fn parts_in(ms: i64, zone: &str) -> Option<Parts> {
    let zone: Tz = zone.parse().ok()?;
    Some(fields(zone.timestamp_millis_opt(ms).single()?))
}

/// Wall-clock fields in the time zone of this computer.
pub fn parts_local(ms: i64) -> Option<Parts> {
    Some(fields(chrono::Local.timestamp_millis_opt(ms).single()?))
}

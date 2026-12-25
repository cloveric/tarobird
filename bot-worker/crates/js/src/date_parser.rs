//! `Date.parse` as V8 does it (`src/date/dateparser*.{h,cc}`): first the ISO
//! form of the standard as far as it goes, then the old parser, which takes
//! nearly everything that people and programs write. The names are V8's.
use crate::string;

/// `Date` reaches 100 million days to both sides of 1970.
const MAX_TIME_MS: i64 = 8_640_000_000_000_000;
const DAY_MS: i64 = 86_400_000;
/// Remaining digits of a longer number are skipped.
const MAX_SIGNIFICANT_DIGITS: usize = 9;

#[derive(Clone, Copy, PartialEq)]
enum Token {
    End,
    Number {
        value: i64,
        length: usize,
    },
    Symbol(u8),
    Space,
    /// Anything that has no meaning, also a text in parentheses.
    Unknown,
    Month(i64),
    /// Hours from UTC.
    Zone {
        hours: i64,
        length: usize,
    },
    /// The `T` before the time.
    TimeSeparator,
    /// Hours to add.
    AmPm(i64),
    /// A word nobody knows.
    Word,
}

impl Token {
    /// The value of a number written with exactly `length` digits.
    fn fixed(self, length: usize) -> Option<i64> {
        match self {
            Token::Number { value, length: found } if found == length => Some(value),
            _ => None,
        }
    }

    fn sign(self) -> Option<i64> {
        match self {
            Token::Symbol(b'+') => Some(1),
            Token::Symbol(b'-') => Some(-1),
            _ => None,
        }
    }

    fn is_z(self) -> bool {
        matches!(self, Token::Zone { length: 1, .. })
    }
}

/// The separators of lines and paragraphs count as letters for V8.
fn is_space(ch: char) -> bool {
    string::is_space(ch) && !matches!(ch, '\u{2028}' | '\u{2029}')
}

fn keyword(word: &str) -> Token {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let mut prefix = [0u8; 3];
    let mut length = 0;
    for ch in word.chars() {
        if let Some(slot) = prefix.get_mut(length) {
            *slot = u8::try_from(u32::from(ch) | 0x20).unwrap_or(0xff);
        }
        length += 1;
    }
    // Only the name of a month may be longer than its three letters.
    if let Some(month) = MONTHS.iter().position(|month| month.as_bytes() == prefix) {
        return Token::Month(month as i64 + 1);
    }
    let zone = |hours| Token::Zone { hours, length };
    match &prefix[..length.min(3)] {
        _ if length > 3 => Token::Word,
        b"am" => Token::AmPm(0),
        b"pm" => Token::AmPm(12),
        b"ut" | b"utc" | b"z" | b"gmt" => zone(0),
        b"cdt" | b"est" => zone(-5),
        b"cst" | b"mdt" => zone(-6),
        b"edt" => zone(-4),
        b"mst" | b"pdt" => zone(-7),
        b"pst" => zone(-8),
        b"t" => Token::TimeSeparator,
        _ => Token::Word,
    }
}

/// `DateStringTokenizer`, which always knows the next token.
struct Scanner<'t> {
    rest: &'t str,
    next: Token,
}

impl<'t> Scanner<'t> {
    fn new(text: &'t str) -> Self {
        // A NUL is the end of the input for V8.
        let mut scanner = Self { rest: text.split('\0').next().unwrap_or(""), next: Token::End };
        scanner.next();
        scanner
    }

    fn next(&mut self) -> Token {
        let scanned = self.scan();
        std::mem::replace(&mut self.next, scanned)
    }

    fn skip(&mut self, symbol: u8) -> bool {
        let found = self.next == Token::Symbol(symbol);
        if found {
            self.next();
        }
        found
    }

    fn take(&mut self, length: usize) -> &'t str {
        let (taken, rest) = self.rest.split_at(length);
        self.rest = rest;
        taken
    }

    fn scan(&mut self) -> Token {
        let Some(first) = self.rest.chars().next() else { return Token::End };
        match first {
            '0'..='9' => {
                let length = self.rest.bytes().take_while(u8::is_ascii_digit).count();
                let digits = self.take(length).trim_start_matches('0');
                let digits = &digits[..digits.len().min(MAX_SIGNIFICANT_DIGITS)];
                Token::Number { value: digits.parse().unwrap_or(0), length }
            }
            ':' | '-' | '+' | '.' | ')' => {
                self.take(1);
                Token::Symbol(first as u8)
            }
            _ if is_space(first) => {
                self.take(first.len_utf8());
                Token::Space
            }
            'A'.. => {
                let length = self.rest.find(|ch| ch < 'A' || is_space(ch)).unwrap_or(self.rest.len());
                keyword(self.take(length))
            }
            '(' => {
                let mut open = 0;
                let end = self.rest.find(|ch| {
                    open += i64::from(ch == '(') - i64::from(ch == ')');
                    open == 0
                });
                self.take(end.map_or(self.rest.len(), |end| end + 1));
                Token::Unknown
            }
            _ => {
                self.take(first.len_utf8());
                Token::Unknown
            }
        }
    }
}

/// The first three digits of a fraction. As in V8, zeros at its start count
/// for the length but not for the value.
fn read_milliseconds(mut value: i64, length: usize) -> i64 {
    match length {
        1 => value * 100,
        2 => value * 10,
        _ => {
            for _ in 3..length.min(MAX_SIGNIFICANT_DIGITS) {
                value /= 10;
            }
            value
        }
    }
}

#[derive(Default)]
struct DayComposer {
    parts: Vec<i64>,
    named_month: Option<i64>,
    is_iso_date: bool,
}

impl DayComposer {
    fn add(&mut self, value: i64) -> Option<()> {
        (self.parts.len() < 3).then(|| self.parts.push(value))
    }

    /// Year, month and day.
    fn write(&self) -> Option<(i64, i64, i64)> {
        let is_day = |value: i64| (1..=31).contains(&value);
        let first = *self.parts.first()?;
        // Day and month default to 1, and so does what may become the year.
        let (second, third) = (self.parts.get(1).copied().unwrap_or(1), self.parts.get(2).copied().unwrap_or(1));
        let (mut year, month, day) = match self.named_month {
            None if self.is_iso_date || !is_day(first) => (first, second, third),
            None => (third, first, second),
            Some(month) if !is_day(first) => (first, month, second),
            Some(month) => (second, month, first),
        };
        if !self.is_iso_date {
            year += match year {
                0..=49 => 2000,
                50..=99 => 1900,
                _ => 0,
            };
        }
        ((1..=12).contains(&month) && is_day(day)).then_some((year, month, day))
    }
}

fn is_minute(value: i64) -> bool {
    (0..=59).contains(&value)
}

#[derive(Default)]
struct TimeComposer {
    parts: Vec<i64>,
    hour_offset: Option<i64>,
}

impl TimeComposer {
    fn is_expecting(&self, value: i64) -> bool {
        match self.parts.len() {
            1 | 2 => is_minute(value),
            3 => (0..=999).contains(&value),
            _ => false,
        }
    }

    fn add(&mut self, value: i64) -> Option<()> {
        (self.parts.len() < 4).then(|| self.parts.push(value))
    }

    fn add_final(&mut self, value: i64) {
        self.add(value);
        self.parts.resize(4, 0);
    }

    /// Milliseconds since midnight.
    fn write(&self) -> Option<i64> {
        let part = |index: usize| self.parts.get(index).copied().unwrap_or(0);
        let (mut hour, minute, second, millisecond) = (part(0), part(1), part(2), part(3));
        if let Some(offset) = self.hour_offset {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + offset;
        }
        let is_time = (0..=23).contains(&hour) && is_minute(minute) && is_minute(second) && (0..=999).contains(&millisecond);
        // A 24th hour is allowed if minutes and seconds are zero.
        let is_midnight = (hour, minute, second, millisecond) == (24, 0, 0, 0);
        (is_time || is_midnight).then_some(((hour * 60 + minute) * 60 + second) * 1000 + millisecond)
    }
}

#[derive(Default)]
struct TimeZoneComposer {
    sign: Option<i64>,
    hour: Option<i64>,
    minute: Option<i64>,
}

impl TimeZoneComposer {
    fn set(&mut self, hours: i64) {
        *self = Self { sign: Some(if hours < 0 { -1 } else { 1 }), hour: Some(hours.abs()), minute: Some(0) };
    }

    fn is_expecting(&self, value: i64) -> bool {
        self.hour.is_some() && self.minute.is_none() && is_minute(value)
    }

    fn is_utc(&self) -> bool {
        self.hour == Some(0) && self.minute == Some(0)
    }

    /// The offset in milliseconds, `Some(None)` when the text names none.
    fn write(&self) -> Option<Option<i64>> {
        let Some(sign) = self.sign else { return Some(None) };
        // V8 counts in 32 bits here.
        let seconds = (self.hour.unwrap_or(0) * 3600 + self.minute.unwrap_or(0) * 60) as u32;
        i32::try_from(seconds).ok().map(|seconds| Some(sign * i64::from(seconds) * 1000))
    }
}

#[derive(Default)]
struct Parts {
    day: DayComposer,
    time: TimeComposer,
    zone: TimeZoneComposer,
}

impl Parts {
    /// Reads `[('-'|'+')yy]yyyy[-MM[-DD]][THH:mm[:ss[.sss]][Z|(+|-)hh:mm]]` as
    /// far as possible and returns the first token that does not belong to it.
    /// `None` after a `T` that is not followed by a time: this cannot be a
    /// date of the old form either.
    fn read_iso(&mut self, scanner: &mut Scanner) -> Option<Token> {
        if let Some(sign) = scanner.next.sign() {
            // Passed on to the old parser if it does not belong to a year.
            let sign_token = scanner.next();
            let Some(year) = scanner.next.fixed(6) else { return Some(sign_token) };
            scanner.next();
            if sign < 0 && year == 0 {
                return Some(sign_token);
            }
            self.day.add(sign * year);
        } else if let Some(year) = scanner.next.fixed(4) {
            scanner.next();
            self.day.add(year);
        } else {
            return Some(scanner.next());
        }
        for last in [12, 31] {
            if !scanner.skip(b'-') {
                break;
            }
            match scanner.next.fixed(2).filter(|value| (1..=last).contains(value)) {
                Some(value) => self.day.add(value),
                None => return Some(scanner.next()),
            };
            scanner.next();
        }

        if scanner.next != Token::TimeSeparator {
            if scanner.next != Token::End {
                return Some(scanner.next());
            }
        } else {
            scanner.next();
            let hour = scanner.next.fixed(2).filter(|hour| *hour <= 24)?;
            // 24:00[:00[.000]] is allowed, but no other time starting with 24.
            let (last, last_fraction) = if hour == 24 { (0, 0) } else { (59, i64::MAX) };
            self.time.add(hour);
            scanner.next();
            if !scanner.skip(b':') {
                return None;
            }
            self.time.add(scanner.next.fixed(2).filter(|minute| *minute <= last)?);
            scanner.next();
            if scanner.skip(b':') {
                self.time.add(scanner.next.fixed(2).filter(|second| *second <= last)?);
                scanner.next();
                if scanner.skip(b'.') {
                    // More or less than three digits are allowed.
                    match scanner.next() {
                        Token::Number { value, length } if value <= last_fraction => self.time.add(read_milliseconds(value, length)),
                        _ => return None,
                    };
                }
            }
            if scanner.next.is_z() {
                scanner.next();
                self.zone.set(0);
            } else if let Some(sign) = scanner.next.sign() {
                scanner.next();
                let (hour, minute) = match scanner.next.fixed(4) {
                    // hhmm
                    Some(value) => (value / 100, value % 100),
                    None => {
                        let hour = scanner.next.fixed(2)?;
                        scanner.next();
                        if !scanner.skip(b':') {
                            return None;
                        }
                        (hour, scanner.next.fixed(2)?)
                    }
                };
                scanner.next();
                if hour > 23 || !is_minute(minute) {
                    return None;
                }
                self.zone = TimeZoneComposer { sign: Some(sign), hour: Some(hour), minute: Some(minute) };
            }
            if scanner.next != Token::End {
                return None;
            }
        }
        // Without an offset, a date alone is UTC, and a date with a time is
        // local time.
        if self.zone.hour.is_none() && self.time.parts.is_empty() {
            self.zone.set(0);
        }
        self.day.is_iso_date = true;
        Some(Token::End)
    }

    /// The old parser: `None` for a text that is no date.
    fn read(&mut self, text: &str) -> Option<()> {
        let mut scanner = Scanner::new(text);
        let mut token = self.read_iso(&mut scanner)?;
        let mut has_read_number = !self.day.parts.is_empty();
        while token != Token::End {
            match token {
                Token::Number { value, .. } => {
                    has_read_number = true;
                    self.read_number(value, &mut scanner)?;
                }
                Token::AmPm(hours) if !self.time.parts.is_empty() => self.time.hour_offset = Some(hours),
                Token::Month(month) => {
                    self.day.named_month = Some(month);
                    scanner.skip(b'-');
                }
                Token::Zone { hours, .. } if has_read_number => self.zone.set(hours),
                Token::AmPm(_) | Token::Zone { .. } | Token::TimeSeparator | Token::Word => {
                    // Garbage words are illegal if a number has been read, and
                    // the first number has to be separated from them by
                    // whitespace or other punctuation.
                    if has_read_number || matches!(scanner.next, Token::Number { .. }) {
                        return None;
                    }
                }
                Token::Symbol(b'+' | b'-') if self.zone.is_utc() || !self.time.parts.is_empty() => {
                    self.zone.sign = token.sign();
                    has_read_number = true;
                    // The number may be missing.
                    let (value, length) = match scanner.next {
                        Token::Number { value, length } => {
                            scanner.next();
                            (value, length)
                        }
                        _ => (0, 0),
                    };
                    (self.zone.hour, self.zone.minute) = match length {
                        _ if scanner.next == Token::Symbol(b':') => (Some(value), None),
                        // GMT-8
                        1 | 2 => (Some(value), Some(0)),
                        // hhmm
                        3 | 4 => (Some(value / 100), Some(value % 100)),
                        // No need to accept time zones like GMT-12345.
                        _ => return None,
                    };
                }
                // A second offset, or a parenthesis that was never opened.
                Token::Symbol(b'+' | b'-' | b')') if has_read_number => return None,
                Token::Symbol(_) | Token::Space | Token::Unknown | Token::End => {}
            }
            token = scanner.next();
        }
        Some(())
    }

    fn read_number(&mut self, value: i64, scanner: &mut Scanner) -> Option<()> {
        if scanner.skip(b':') {
            if scanner.skip(b':') {
                // n + "::"
                if !self.time.parts.is_empty() {
                    return None;
                }
                self.time.add(value);
                self.time.add(0);
            } else {
                self.time.add(value)?;
                scanner.skip(b'.');
            }
        } else if scanner.skip(b'.') && self.time.is_expecting(value) {
            self.time.add(value);
            let Token::Number { value, length } = scanner.next() else { return None };
            self.time.add_final(read_milliseconds(value, length));
        } else if self.zone.is_expecting(value) {
            self.zone.minute = Some(value);
        } else if self.time.is_expecting(value) {
            self.time.add_final(value);
            // Behind a complete time: the end, whitespace, "Z", "+" or "-".
            let next = scanner.next;
            if next != Token::End && next != Token::Space && !next.is_z() && next.sign().is_none() {
                return None;
            }
        } else {
            self.day.add(value)?;
            scanner.skip(b'-');
        }
        Some(())
    }
}

/// The last year V8 counts days for, far beyond the range of a date.
const MAX_YEAR: i64 = 1_000_000;

/// Days since 1970 of a date. A month or day beyond the end carries over, as
/// `Date.UTC` does.
pub fn days(year: i64, month: i64, day: i64) -> i64 {
    let (year, month) = (year + (month - 1).div_euclid(12), (month - 1).rem_euclid(12) + 1);
    // Counting years from March puts the leap day at the end.
    let year = if month < 3 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let (era, year_of_era) = (year.div_euclid(400), year.rem_euclid(400));
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468
}

/// `yyyy-MM-ddTHH:mm:ssZ` and `yyyy-MM-ddTHH:mm:ss.SSSZ`, which is what
/// programs write. `None` for all others, valid or not.
fn canonical(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let form: &[u8] = match bytes.len() {
        20 => b"0000-00-00T00:00:00Z",
        24 => b"0000-00-00T00:00:00.000Z",
        _ => return None,
    };
    if !bytes.iter().zip(form).all(|(byte, form)| if *form == b'0' { byte.is_ascii_digit() } else { byte == form }) {
        return None;
    }
    let number = |from: usize, to: usize| bytes[from..to].iter().fold(0, |value, digit| value * 10 + i64::from(digit - b'0'));
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    let (hour, minute, second) = (number(11, 13), number(14, 16), number(17, 19));
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let ms = if bytes.len() == 24 { number(20, 23) } else { 0 };
    Some(days(year, month, day) * DAY_MS + ((hour * 60 + minute) * 60 + second) * 1000 + ms)
}

/// Local time to UTC. A time that the clock skips or has twice is read with
/// the offset before the change.
fn to_utc(local: i64, offset_ms: impl Fn(i64) -> i64) -> i64 {
    let before = local - offset_ms(local - DAY_MS);
    if offset_ms(before) == local - before {
        return before;
    }
    let after = local - offset_ms(local + DAY_MS);
    if offset_ms(after) == local - after { after } else { before }
}

/// `Date.parse(text)`, `None` for NaN. `offset_ms` is the offset of the local
/// time at a time in UTC.
pub fn parse(text: &str, offset_ms: impl Fn(i64) -> i64) -> Option<i64> {
    if let Some(ms) = canonical(text) {
        return Some(ms);
    }
    let mut parts = Parts::default();
    parts.read(text)?;
    let ((year, month, day), time, offset) = (parts.day.write()?, parts.time.write()?, parts.zone.write()?);
    if year.abs() > MAX_YEAR {
        return None;
    }
    // Days that the month does not have run over into the next one.
    let ms = days(year, month, day) * DAY_MS + time;
    let ms = match offset {
        Some(offset) => ms - offset,
        None if ms.abs() <= MAX_TIME_MS + 30 * DAY_MS => to_utc(ms, offset_ms),
        None => return None,
    };
    (ms.abs() <= MAX_TIME_MS).then_some(ms)
}

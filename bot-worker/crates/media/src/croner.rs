//! The next time of a cron expression, as the npm package `croner` 11 finds
//! it. Schedules are stored as expressions, so a job must run at exactly the
//! same moments as in the TypeScript background, also around the hours that
//! daylight saving skips or repeats.
//!
//! `new Cron(date text)`, a single run at a given date, is not supported:
//! one-off jobs of this program carry their date separately.
use tb_js::string::trim;
use tb_js::time::parts_local;
use tb_js::{JsError, Res, bail, re};
use tb_state::cron_timezone::{CronZone, resolve_cron_zone};

/// Positions in `Fields` and in `CronPattern::parts`.
const YEAR: usize = 0;
const MONTH: usize = 1;
const DAY: usize = 2;
const HOUR: usize = 3;
const MINUTE: usize = 4;
const SECOND: usize = 5;
const NAMES: [&str; 6] = ["year", "month", "day", "hour", "minute", "second"];
const SIZES: [usize; 6] = [10_000, 12, 31, 24, 60, 60];
const ANY_WEEKDAY: u8 = 63;
const LAST_WEEKDAY: u8 = 32;
const THREE_HOURS: i64 = 3 * 3_600_000;
const ONE_DAY: i64 = 86_400_000;

/// `[year, month from 0, day from 1, hour, minute, second]`
type Fields = [i64; 6];

pub struct CronPattern {
    parts: [Vec<bool>; 6],
    /// A bit for each occurrence in the month, `LAST_WEEKDAY` for the last.
    day_of_week: [u8; 7],
    nearest_weekdays: Vec<bool>,
    last_day_of_month: bool,
    last_weekday: bool,
    star_dom: bool,
    star_dow: bool,
    star_year: bool,
    use_and_logic: bool,
    is_fixed_time: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Field(usize),
    Weekday,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Self::Field(field) => NAMES[field],
            Self::Weekday => "dayOfWeek",
        }
    }
}

fn syntax<T>(message: impl std::fmt::Display) -> Res<T> {
    Err(JsError::type_error(format!("CronPattern: {message}")))
}

/// `parseInt(text, 10)`
fn parse_int(text: &str) -> Option<i64> {
    re!(r"^\s*[+-]?\d+").exec(text).and_then(|found| trim(found.at(0)).parse().ok())
}

fn replace_names(text: &str, names: &[(&str, &str)]) -> String {
    let mut text = text.to_owned();
    for (name, value) in names {
        while let Some(at) = text.to_ascii_lowercase().find(name) {
            text.replace_range(at..at + name.len(), value);
        }
    }
    text
}

const MONTHS: [(&str, &str); 12] = [
    ("jan", "1"),
    ("feb", "2"),
    ("mar", "3"),
    ("apr", "4"),
    ("may", "5"),
    ("jun", "6"),
    ("jul", "7"),
    ("aug", "8"),
    ("sep", "9"),
    ("oct", "10"),
    ("nov", "11"),
    ("dec", "12"),
];
const WEEKDAYS: [(&str, &str); 8] = [("-sun", "-7"), ("sun", "0"), ("mon", "1"), ("tue", "2"), ("wed", "3"), ("thu", "4"), ("fri", "5"), ("sat", "6")];

impl CronPattern {
    pub fn new(expression: &str) -> Res<Self> {
        if expression.find(':').is_some_and(|at| at > 0) {
            return syntax("a single date is not a schedule");
        }
        let nickname = match trim(expression).to_lowercase().as_str() {
            "@reboot" => return syntax("@reboot is not supported in this environment. This is an event-based trigger that requires system startup detection."),
            "@yearly" | "@annually" => Some("0 0 1 1 *"),
            "@monthly" => Some("0 0 1 * *"),
            "@weekly" => Some("0 0 * * 0"),
            "@daily" | "@midnight" => Some("0 0 * * *"),
            "@hourly" => Some("0 * * * *"),
            _ => None,
        };
        let expression = nickname.unwrap_or(expression);
        let mut entries: Vec<String> = re!(r"\S+").find_iter(expression).map(|found| found.at(0).replace('?', "*")).collect();
        if !(5..=7).contains(&entries.len()) {
            return syntax(format_args!("invalid configuration format ('{expression}'), exactly five, six, or seven space separated parts are required."));
        }
        if entries.len() == 5 {
            entries.insert(0, "0".to_owned());
        }
        if entries.len() == 6 {
            entries.push("*".to_owned());
        }
        let mut pattern = Self {
            parts: SIZES.map(|size| vec![false; size]),
            day_of_week: [0; 7],
            nearest_weekdays: vec![false; 31],
            last_day_of_month: false,
            last_weekday: false,
            star_dom: false,
            star_dow: false,
            star_year: false,
            use_and_logic: false,
            is_fixed_time: false,
        };
        if entries[3].eq_ignore_ascii_case("LW") {
            pattern.last_weekday = true;
            entries[3].clear();
        } else if entries[3].contains(['L', 'l']) {
            pattern.last_day_of_month = true;
            entries[3] = entries[3].replace(['L', 'l'], "");
        }
        pattern.star_dom = entries[3] == "*";
        pattern.star_year = entries[6] == "*";
        if entries[4].len() >= 3 {
            entries[4] = replace_names(&entries[4], &MONTHS);
        }
        if entries[5].len() >= 3 {
            entries[5] = replace_names(&entries[5], &WEEKDAYS);
        }
        if let Some(rest) = entries[5].strip_prefix('+') {
            pattern.use_and_logic = true;
            entries[5] = rest.to_owned();
            if entries[5].is_empty() {
                return syntax("Day-of-week field cannot be empty after '+' modifier.");
            }
        }
        pattern.star_dow = entries[5] == "*";
        for (index, entry) in entries.iter().enumerate() {
            let allowed = match index {
                3 => "WwLl",
                5 => "#Ll",
                _ => "",
            };
            if entry.chars().any(|ch| !ch.is_ascii_digit() && !"/*,-".contains(ch) && !allowed.contains(ch)) {
                return syntax(format_args!("configuration entry {index} ({entry}) contains illegal characters."));
            }
        }
        for (index, part) in
            [Part::Field(SECOND), Part::Field(MINUTE), Part::Field(HOUR), Part::Field(DAY), Part::Field(MONTH), Part::Weekday, Part::Field(YEAR)]
                .into_iter()
                .enumerate()
        {
            pattern.read_part(part, &entries[index])?;
        }
        let fixed = |text: &str, values: &[bool]| !text.contains(['*', '/']) && values.iter().filter(|set| **set).count() == 1;
        pattern.is_fixed_time =
            fixed(&entries[0], &pattern.parts[SECOND]) && fixed(&entries[1], &pattern.parts[MINUTE]) && fixed(&entries[2], &pattern.parts[HOUR]);
        Ok(pattern)
    }

    fn read_part(&mut self, part: Part, text: &str) -> Res {
        if text.is_empty() && !(part == Part::Field(DAY) && (self.last_day_of_month || self.last_weekday)) {
            return syntax(format_args!("configuration entry {} () is empty, check for trailing spaces.", part.name()));
        }
        if text == "*" {
            match part {
                Part::Field(field) => self.parts[field].fill(true),
                Part::Weekday => self.day_of_week = [ANY_WEEKDAY; 7],
            }
            return Ok(());
        }
        if text.contains(',') {
            return text.split(',').try_for_each(|item| self.read_part(part, item));
        }
        if text.is_empty() {
            return Ok(());
        }
        let offset = if matches!(part, Part::Field(DAY | MONTH)) { -1 } else { 0 };
        let (range, stepping) = (text.contains('-'), text.contains('/'));
        if (range || stepping) && text.contains(['W', 'w']) {
            let place = if !stepping {
                "a range"
            } else if range {
                "ranges with stepping"
            } else {
                "parts with stepping"
            };
            return syntax(format_args!("Syntax error, W is not allowed in {place}."));
        }
        let (value, nth) = extract_nth(text, part)?;
        let size = match part {
            Part::Field(field) => SIZES[field],
            Part::Weekday => 7,
        } as i64;
        let number =
            |digits: &str, what: &str| parse_int(digits).ok_or_else(|| JsError::type_error(format!("CronPattern: Syntax error, illegal {what} (NaN)")));
        let (from, to, step) = if range && stepping {
            let Some(found) = re!(r"^(\d+)-(\d+)\/(\d+)$").exec(value) else {
                return syntax(format_args!("Syntax error, illegal range with stepping: '{text}'"));
            };
            (number(found.at(1), "lower range")? + offset, number(found.at(2), "upper range")? + offset, number(found.at(3), "stepping:")?)
        } else if range {
            let Some((from, to)) = value.split_once('-').filter(|(_, to)| !to.contains('-')) else {
                return syntax(format_args!("Syntax error, illegal range: '{text}'"));
            };
            (number(from, "lower range")? + offset, number(to, "upper range")? + offset, 1)
        } else if stepping {
            let Some((prefix, step)) = value.split_once('/').filter(|(_, step)| !step.contains('/')) else {
                return syntax(format_args!("Syntax error, illegal stepping: '{text}'"));
            };
            if prefix != "*" {
                let kind = if prefix.is_empty() { "missing" } else { "numeric" };
                return syntax(format_args!(
                    "Syntax error, stepping with {kind} prefix ('{text}') is not allowed. Use wildcard (*/step) or range (min-max/step) instead."
                ));
            }
            (0, size - 1, number(step, "stepping:")?)
        } else {
            let nearest = value.contains(['W', 'w']);
            if nearest && part != Part::Field(DAY) {
                return syntax("Nearest weekday modifier (W) only allowed in day-of-month.");
            }
            let Some(value) = parse_int(value) else {
                return syntax(format_args!("{} is not a number: '{text}'", if nearest { "nearestWeekdays" } else { part.name() }));
            };
            let value = value + offset;
            if nearest {
                let Some(slot) = usize::try_from(value).ok().and_then(|value| self.nearest_weekdays.get_mut(value)) else {
                    return self.invalid("nearestWeekdays", value);
                };
                *slot = true;
                return Ok(());
            }
            return self.set(part, value, nth);
        };
        if from > to {
            return syntax(format_args!("From value is larger than to value: '{text}'"));
        }
        if step == 0 {
            return syntax("Syntax error, illegal stepping: 0");
        }
        if stepping && step > size {
            return syntax(format_args!("Syntax error, steps cannot be greater than maximum value of part ({size})"));
        }
        let mut value = from;
        while value <= to {
            // `*/n` in the year field starts at 0, which is no year.
            if !(stepping && !range && part == Part::Field(YEAR) && value == 0) {
                self.set(part, value, nth)?;
            }
            value += step;
        }
        Ok(())
    }

    fn invalid(&self, name: &str, value: i64) -> Res {
        Err(JsError::class(
            &["RangeError"],
            format!("CronPattern: Invalid value for {name}: {value}{}", if name == "year" { " (supported range: 1-9999)" } else { "" }),
        ))
    }

    fn set(&mut self, part: Part, value: i64, nth: Nth<'_>) -> Res {
        match part {
            Part::Weekday => {
                let index = if value == 7 { 0 } else { value };
                let Some(day) = usize::try_from(index).ok().and_then(|index| self.day_of_week.get_mut(index)) else { return self.invalid(part.name(), index) };
                match nth {
                    Nth::Every => *day = ANY_WEEKDAY,
                    Nth::Last => *day |= LAST_WEEKDAY,
                    Nth::Number(text) => match text.parse::<u32>() {
                        Ok(nth @ 1..=5) => *day |= 1 << (nth - 1),
                        _ => return syntax(format_args!("nth weekday out of range, should be 1-5 or L. Value: {text}, Type: string")),
                    },
                }
            }
            Part::Field(field) => {
                let first = i64::from(field == YEAR);
                let Some(slot) = usize::try_from(value).ok().filter(|_| value >= first).and_then(|index| self.parts[field].get_mut(index)) else {
                    return self.invalid(part.name(), value);
                };
                *slot = true;
            }
        }
        Ok(())
    }

    fn matches_day(&self, listed: bool, day: i64, date: &Fields) -> bool {
        let (year, month) = (date[YEAR], date[MONTH]);
        let last = last_day_of_month(year, month);
        let mut result = listed || (1..=31).any(|wanted| self.nearest_weekdays[wanted as usize - 1] && nearest_weekday(year, month, wanted) == Some(day));
        if self.last_weekday {
            let weekday = weekday(year, month, last);
            result |= day
                == if weekday == 0 {
                    last - 2
                } else if weekday == 6 {
                    last - 1
                } else {
                    last
                };
        }
        result |= self.last_day_of_month && day == last;
        if !self.star_dow {
            let mask = self.day_of_week[weekday(year, month, day) as usize];
            let occurrence = (day - 1) / 7;
            let on_weekday = mask != 0 && (mask & (1 << occurrence) != 0 || mask & LAST_WEEKDAY != 0 && day + 7 > last);
            // A day of the month and a weekday together mean either of them.
            result = if !self.use_and_logic && !self.star_dom { result || on_weekday } else { result && on_weekday };
        }
        result
    }

    /// Whether the field matches at this value or a later one of the same
    /// parent; the value is stored.
    fn find_field(&self, date: &mut Fields, field: usize, offset: i64) -> Found {
        let before = date[field];
        for index in (before + offset).max(0)..SIZES[field] as i64 {
            let mut matched = self.parts[field][index as usize];
            if field == DAY {
                matched = self.matches_day(matched, index - offset, date);
            }
            if matched {
                date[field] = index - offset;
                return if before == date[field] { Found::Same } else { Found::Later };
            }
        }
        Found::None
    }

    /// Moves to the first matching date at or after this one.
    fn seek(&self, date: &mut Fields) -> Option<()> {
        let first_year = date[YEAR];
        // From the month down to the second; its parent is one position before.
        let mut field = MONTH;
        loop {
            if self.star_year && (date[YEAR] - first_year).abs() > 400 {
                return None;
            }
            if field == MONTH && !self.star_year && !self.parts[YEAR].get(usize::try_from(date[YEAR]).ok()?).copied()? {
                let next = (date[YEAR] + 1..10_000).find(|year| self.parts[YEAR][*year as usize])?;
                *date = [next, 0, 1, 0, 0, 0];
            }
            let offset = if field == DAY { -1 } else { 0 };
            let found = self.find_field(date, field, offset);
            if found != Found::Same {
                for (lower, value) in date.iter_mut().enumerate().skip(field + 1) {
                    *value = i64::from(lower == DAY);
                }
                if found == Found::None {
                    date[field - 1] += 1;
                    date[field] = -offset;
                    normalize(date);
                    field = MONTH;
                    continue;
                }
                if normalize(date) {
                    // Only a day past the end of the month gets here.
                    field = (field - 1).max(MONTH);
                    continue;
                }
            }
            if field == SECOND {
                return Some(());
            }
            if date[YEAR] >= if self.star_year { 3000 } else { 10_000 } {
                return None;
            }
            field += 1;
        }
    }

    fn matches(&self, date: &Fields) -> bool {
        (self.star_year || usize::try_from(date[YEAR]).ok().and_then(|year| self.parts[YEAR].get(year)).copied().unwrap_or(false))
            && (MONTH..=SECOND).all(|field| {
                let offset = if field == DAY { -1 } else { 0 };
                let listed = usize::try_from(date[field] + offset).ok().and_then(|index| self.parts[field].get(index)).copied();
                listed.is_some_and(|listed| if field == DAY { self.matches_day(listed, date[DAY], date) } else { listed })
            })
    }

    /// The moment this local time stands for, if it is after `after`.
    fn run_at(&self, date: &Fields, after: i64, zone: Option<Zone<'_>>) -> Res<Option<i64>> {
        let later = |ms: &i64| *ms > after;
        Ok(match instants(date, zone)? {
            Instants::One(ms) => Some(ms).filter(later),
            // A fixed time of day runs once although the hour comes twice.
            Instants::Two(first, _) if self.is_fixed_time => Some(first).filter(later),
            Instants::Two(first, second) => [first, second].into_iter().find(later),
            // A fixed time of day that was skipped runs when the clock resumes.
            Instants::Gap(..) if !self.is_fixed_time => None,
            Instants::Gap(before, resumed) => {
                let start = offset_change(before, resumed, zone)?;
                let local = local_fields(start, zone)?;
                (local[..HOUR] == date[..HOUR] && later(&start)).then_some(start)
            }
        })
    }

    fn walk(&self, from: Fields, after: i64, zone: Option<Zone<'_>>, include_start: bool) -> Res<Option<i64>> {
        let mut date = from;
        if !include_start || !self.matches(&date) {
            date[SECOND] += 1;
            normalize(&mut date);
            if self.seek(&mut date).is_none() {
                return Ok(None);
            }
        }
        loop {
            if let Some(found) = self.run_at(&date, after, zone)? {
                return Ok(Some(found));
            }
            date[SECOND] += 1;
            normalize(&mut date);
            if self.seek(&mut date).is_none() {
                return Ok(None);
            }
        }
    }

    /// The first run after the moment `after`; the local time zone when `zone`
    /// is absent. Fails for an unknown zone.
    pub fn next_after(&self, after: i64, zone: Option<&str>) -> Res<Option<i64>> {
        let zone = zone.filter(|zone| !zone.is_empty()).map(Zone::new).transpose()?;
        let start = local_fields(after, zone)?;
        let found = self.walk(start, after, zone, false)?;
        if self.is_fixed_time {
            return Ok(found);
        }
        // In the first pass through a repeated hour the clock jumps back
        // before the search has seen the times of the second pass.
        let Instants::Two(_, second) = instants(&start, zone)? else { return Ok(found) };
        if after >= second {
            return Ok(found);
        }
        let whole = after.div_euclid(1000) * 1000;
        let change = offset_change(whole, whole + ONE_DAY, zone)?;
        if found.is_some_and(|found| found < change) {
            return Ok(found);
        }
        let again = self.walk(local_fields(change, zone)?, change - 1, zone, true)?;
        Ok(match (found, again) {
            (Some(found), Some(again)) => Some(found.min(again)),
            (found, again) => found.or(again),
        })
    }
}

/// `new Cron(expression, { paused: true, timezone }).nextRun(after)`
pub fn next_run(expression: &str, zone: Option<&str>, after: i64) -> Res<Option<i64>> {
    CronPattern::new(expression)?.next_after(after, zone)
}

#[derive(Clone, Copy)]
enum Nth<'a> {
    Every,
    Number(&'a str),
    Last,
}

fn extract_nth(text: &str, part: Part) -> Res<(&str, Nth<'_>)> {
    if let Some((value, nth)) = text.split_once('#') {
        if part != Part::Weekday {
            bail!("CronPattern: nth (#) only allowed in day-of-week field");
        }
        let nth = nth.split('#').next().unwrap_or("");
        let nth = match nth {
            "" => Nth::Every,
            "L" | "l" => Nth::Last,
            number => Nth::Number(number),
        };
        return Ok((value, nth));
    }
    match text.strip_suffix(['L', 'l']) {
        Some(_) if part != Part::Weekday => bail!("CronPattern: L modifier only allowed in day-of-week field (use L alone for day-of-month)"),
        Some(value) => Ok((value, Nth::Last)),
        None => Ok((text, Nth::Every)),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Found {
    Same,
    Later,
    None,
}

/// Days since 1970 of a date, with January as month 0.
fn days(year: i64, month: i64, day: i64) -> i64 {
    tb_js::time::days(year, month + 1, day)
}

fn weekday(year: i64, month: i64, day: i64) -> i64 {
    (days(year, month, day) + 4).rem_euclid(7)
}

fn last_day_of_month(year: i64, month: i64) -> i64 {
    days(year, month + 1, 1) - days(year, month, 1)
}

fn nearest_weekday(year: i64, month: i64, day: i64) -> Option<i64> {
    let last = last_day_of_month(year, month);
    if day > last {
        return None;
    }
    Some(match weekday(year, month, day) {
        0 if day == last => day - 2,
        0 => day + 1,
        6 if day == 1 => day + 2,
        6 => day - 1,
        _ => day,
    })
}

/// `Date.UTC(…)`
fn utc(date: &Fields) -> i64 {
    (((days(date[YEAR], date[MONTH], date[DAY]) * 24 + date[HOUR]) * 60 + date[MINUTE]) * 60 + date[SECOND]) * 1000
}

fn from_utc(ms: i64) -> Fields {
    let (day, seconds) = (ms.div_euclid(ONE_DAY), ms.rem_euclid(ONE_DAY) / 1000);
    let shifted = day + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let month = (shifted_month + 2) % 12;
    let year = year_of_era + era * 400 + i64::from(month < 2);
    [year, month, of_year - (153 * shifted_month + 2) / 5 + 1, seconds / 3600, seconds / 60 % 60, seconds % 60]
}

/// Carries values that are too large into the next field. True if it had to.
fn normalize(date: &mut Fields) -> bool {
    let fits = (0..12).contains(&date[MONTH])
        && (1..=last_day_of_month(date[YEAR], date[MONTH])).contains(&date[DAY])
        && (0..24).contains(&date[HOUR])
        && (0..60).contains(&date[MINUTE])
        && (0..60).contains(&date[SECOND]);
    if !fits {
        *date = from_utc(utc(date));
    }
    !fits
}

/// A time zone under the name it was given.
#[derive(Clone, Copy)]
struct Zone<'a> {
    name: &'a str,
    zone: CronZone,
}

impl<'a> Zone<'a> {
    fn new(name: &'a str) -> Res<Self> {
        resolve_cron_zone(name).map(|zone| Self { name, zone }).ok_or_else(|| no_date(name))
    }
}

fn no_date(zone: &str) -> JsError {
    JsError::type_error(format!(
        "CronDate: Failed to convert date to timezone '{zone}'. This may happen with invalid timezone names or dates. Original error: toTZ: Invalid timezone '{zone}' or date. Please provide a valid IANA timezone (e.g., 'America/New_York', 'Europe/Stockholm'). Original error: Invalid time zone specified: {zone}"
    ))
}

fn local_fields(ms: i64, zone: Option<Zone<'_>>) -> Res<Fields> {
    let parts = match zone {
        Some(zone) => zone.zone.parts(ms),
        None => parts_local(ms),
    };
    let parts = parts.ok_or_else(|| no_date(zone.map_or("local", |zone| zone.name)))?;
    Ok([i64::from(parts.year), i64::from(parts.month) - 1, i64::from(parts.day), i64::from(parts.hour), i64::from(parts.minute), i64::from(parts.second)])
}

/// Milliseconds that local time is ahead of UTC.
fn offset(ms: i64, zone: Option<Zone<'_>>) -> Res<i64> {
    Ok(utc(&local_fields(ms, zone)?) - ms.div_euclid(1000) * 1000)
}

enum Instants {
    One(i64),
    /// The clock was turned back: this local time came twice.
    Two(i64, i64),
    /// The clock was turned forward over this local time. The two moments lie
    /// before and after the change.
    Gap(i64, i64),
}

fn instants(date: &Fields, zone: Option<Zone<'_>>) -> Res<Instants> {
    let local = utc(date);
    let guess = local - offset(local, zone)?;
    let shown = local_fields(guess, zone)?;
    if shown == *date {
        let ahead = utc(&shown) - guess;
        let earlier = guess - (offset(guess - THREE_HOURS, zone)? - ahead);
        if earlier < guess && local_fields(earlier, zone)? == *date {
            return Ok(Instants::Two(earlier, guess));
        }
        let later = guess + (ahead - offset(guess + THREE_HOURS, zone)?);
        return Ok(if later > guess && local_fields(later, zone)? == *date { Instants::Two(guess, later) } else { Instants::One(guess) });
    }
    let other = local - (utc(&shown) - guess);
    Ok(if local_fields(other, zone)? == *date { Instants::One(other) } else { Instants::Gap(guess.min(other), guess.max(other)) })
}

/// The second at which the offset stops being the one at `from`.
fn offset_change(mut from: i64, mut to: i64, zone: Option<Zone<'_>>) -> Res<i64> {
    let before = offset(from, zone)?;
    while to - from > 1000 {
        let middle = from + (to - from) / 2000 * 1000;
        if offset(middle, zone)? == before { from = middle } else { to = middle }
    }
    Ok(to)
}

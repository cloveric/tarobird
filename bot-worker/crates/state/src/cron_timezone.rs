//! Time zones of scheduled jobs, by the names `Intl.DateTimeFormat` accepts.
use chrono_tz::{TZ_VARIANTS, Tz};
use tb_js::string::trim;
use tb_js::time::{self, Parts};

const FALLBACK_CRON_TIMEZONE: &str = "UTC";

/// `name>zone` for each name that Node resolves to another one, or that only
/// ICU knows. `SystemV/*` names keep their name in Node; they stand here for
/// the present rules of the same region.
const ALIASES: &str = "
ACT>Australia/Darwin AET>Australia/Sydney AGT>America/Buenos_Aires ART>Africa/Cairo AST>America/Anchorage
Africa/Asmara>Africa/Asmera Africa/Timbuktu>Africa/Bamako America/Argentina/Buenos_Aires>America/Buenos_Aires
America/Argentina/Catamarca>America/Catamarca America/Argentina/ComodRivadavia>America/Catamarca
America/Argentina/Cordoba>America/Cordoba America/Argentina/Jujuy>America/Jujuy
America/Argentina/Mendoza>America/Mendoza America/Atikokan>America/Coral_Harbour America/Atka>America/Adak
America/Ensenada>America/Tijuana America/Fort_Wayne>America/Indianapolis
America/Indiana/Indianapolis>America/Indianapolis America/Kentucky/Louisville>America/Louisville
America/Knox_IN>America/Indiana/Knox America/Montreal>America/Toronto America/Nipigon>America/Toronto
America/Nuuk>America/Godthab America/Pangnirtung>America/Iqaluit America/Porto_Acre>America/Rio_Branco
America/Rainy_River>America/Winnipeg America/Rosario>America/Cordoba America/Santa_Isabel>America/Tijuana
America/Shiprock>America/Denver America/Thunder_Bay>America/Toronto America/Virgin>America/St_Thomas
America/Yellowknife>America/Edmonton Antarctica/South_Pole>Antarctica/McMurdo Asia/Ashkhabad>Asia/Ashgabat
Asia/Choibalsan>Asia/Ulaanbaatar Asia/Chongqing>Asia/Shanghai Asia/Chungking>Asia/Shanghai Asia/Dacca>Asia/Dhaka
Asia/Harbin>Asia/Shanghai Asia/Ho_Chi_Minh>Asia/Saigon Asia/Istanbul>Europe/Istanbul Asia/Kashgar>Asia/Urumqi
Asia/Kathmandu>Asia/Katmandu Asia/Kolkata>Asia/Calcutta Asia/Macao>Asia/Macau Asia/Tel_Aviv>Asia/Jerusalem
Asia/Thimbu>Asia/Thimphu Asia/Ujung_Pandang>Asia/Makassar Asia/Ulan_Bator>Asia/Ulaanbaatar Asia/Yangon>Asia/Rangoon
Atlantic/Faroe>Atlantic/Faeroe Atlantic/Jan_Mayen>Arctic/Longyearbyen Australia/ACT>Australia/Sydney
Australia/Canberra>Australia/Sydney Australia/Currie>Australia/Hobart Australia/LHI>Australia/Lord_Howe
Australia/NSW>Australia/Sydney Australia/North>Australia/Darwin Australia/Queensland>Australia/Brisbane
Australia/South>Australia/Adelaide Australia/Tasmania>Australia/Hobart Australia/Victoria>Australia/Melbourne
Australia/West>Australia/Perth Australia/Yancowinna>Australia/Broken_Hill BET>America/Sao_Paulo BST>Asia/Dhaka
Brazil/Acre>America/Rio_Branco Brazil/DeNoronha>America/Noronha Brazil/East>America/Sao_Paulo
Brazil/West>America/Manaus CAT>Africa/Maputo CET>Europe/Brussels CNT>America/St_Johns CST>America/Chicago
CTT>Asia/Shanghai Canada/Atlantic>America/Halifax Canada/Central>America/Winnipeg
Canada/East-Saskatchewan>America/Regina Canada/Eastern>America/Toronto Canada/Mountain>America/Edmonton
Canada/Newfoundland>America/St_Johns Canada/Pacific>America/Vancouver Canada/Saskatchewan>America/Regina
Canada/Yukon>America/Whitehorse Chile/Continental>America/Santiago Chile/EasterIsland>Pacific/Easter
Cuba>America/Havana EAT>Africa/Nairobi ECT>Europe/Paris EET>Europe/Athens EST>America/Panama Egypt>Africa/Cairo
Eire>Europe/Dublin Etc/GMT>UTC Etc/GMT+0>UTC Etc/GMT-0>UTC Etc/GMT0>UTC Etc/Greenwich>UTC Etc/UCT>UTC Etc/UTC>UTC
Etc/Universal>UTC Etc/Zulu>UTC Europe/Belfast>Europe/London Europe/Kyiv>Europe/Kiev Europe/Nicosia>Asia/Nicosia
Europe/Tiraspol>Europe/Chisinau Europe/Uzhgorod>Europe/Kiev Europe/Zaporozhye>Europe/Kiev GB>Europe/London
GB-Eire>Europe/London GMT>UTC GMT+0>UTC GMT-0>UTC GMT0>UTC Greenwich>UTC HST>Pacific/Honolulu Hongkong>Asia/Hong_Kong
IET>America/Indianapolis IST>Asia/Calcutta Iceland>Atlantic/Reykjavik Iran>Asia/Tehran Israel>Asia/Jerusalem
JST>Asia/Tokyo Jamaica>America/Jamaica Japan>Asia/Tokyo Kwajalein>Pacific/Kwajalein Libya>Africa/Tripoli
MET>Europe/Brussels MIT>Pacific/Apia MST>America/Phoenix Mexico/BajaNorte>America/Tijuana
Mexico/BajaSur>America/Mazatlan Mexico/General>America/Mexico_City NET>Asia/Yerevan NST>Pacific/Auckland
NZ>Pacific/Auckland NZ-CHAT>Pacific/Chatham Navajo>America/Denver PLT>Asia/Karachi PNT>America/Phoenix
PRC>Asia/Shanghai PRT>America/Puerto_Rico PST>America/Los_Angeles Pacific/Chuuk>Pacific/Truk
Pacific/Johnston>Pacific/Honolulu Pacific/Kanton>Pacific/Enderbury Pacific/Pohnpei>Pacific/Ponape
Pacific/Samoa>Pacific/Pago_Pago Pacific/Yap>Pacific/Truk Poland>Europe/Warsaw Portugal>Europe/Lisbon ROC>Asia/Taipei
ROK>Asia/Seoul SST>Pacific/Guadalcanal Singapore>Asia/Singapore SystemV/AST4>America/Puerto_Rico
SystemV/AST4ADT>America/Halifax SystemV/CST6>America/Regina SystemV/CST6CDT>America/Chicago
SystemV/EST5>America/Panama SystemV/EST5EDT>America/New_York SystemV/HST10>Pacific/Honolulu
SystemV/MST7>America/Phoenix SystemV/MST7MDT>America/Denver SystemV/PST8>Pacific/Pitcairn
SystemV/PST8PDT>America/Los_Angeles SystemV/YST9>Pacific/Gambier SystemV/YST9YDT>America/Anchorage
Turkey>Europe/Istanbul UCT>UTC US/Alaska>America/Anchorage US/Aleutian>America/Adak US/Arizona>America/Phoenix
US/Central>America/Chicago US/East-Indiana>America/Indianapolis US/Eastern>America/New_York US/Hawaii>Pacific/Honolulu
US/Indiana-Starke>America/Indiana/Knox US/Michigan>America/Detroit US/Mountain>America/Denver
US/Pacific>America/Los_Angeles US/Pacific-New>America/Los_Angeles US/Samoa>Pacific/Pago_Pago Universal>UTC
VST>Asia/Saigon W-SU>Europe/Moscow WET>Europe/Lisbon Zulu>UTC";

/// Zones that stopped changing their clocks in 2026, after the database that
/// `chrono-tz` contains: their last change, and the minutes east of UTC since
/// then. Node has the newer one. To be removed with a newer `chrono-tz`.
const SETTLED: [(&[&str], i64, i32); 4] = [
    (&["Africa/Casablanca", "Africa/El_Aaiun"], 1_789_866_000_000, 0),
    (&["America/Vancouver", "Canada/Pacific"], 1_772_964_000_000, -420),
    (&["America/Edmonton", "America/Inuvik", "America/Yellowknife", "Canada/Mountain"], 1_772_960_400_000, -360),
    (&["America/Winnipeg", "America/Rainy_River", "Canada/Central"], 1_772_956_800_000, -300),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CronZone {
    /// A zone of the time zone database, by the name `chrono-tz` and
    /// `tb_js::time::parts_in` know.
    Named(&'static str),
    /// Minutes east of UTC, written as `+08:00`.
    Offset(i32),
}

impl CronZone {
    /// The wall clock of this zone at a moment.
    pub fn parts(self, ms: i64) -> Option<Parts> {
        match self {
            Self::Named(name) => match SETTLED.iter().find(|(names, since, _)| ms >= *since && names.contains(&name)) {
                Some((_, _, minutes)) => Self::Offset(*minutes).parts(ms),
                None => time::parts_in(ms, name),
            },
            Self::Offset(minutes) => {
                let shifted = time::parts_in(ms.checked_add(i64::from(minutes) * 60_000)?, "UTC")?;
                Some(Parts { offset_minutes: minutes, ..shifted })
            }
        }
    }
}

fn aliases() -> impl Iterator<Item = (&'static str, &'static str)> {
    ALIASES.split_ascii_whitespace().filter_map(|pair| pair.split_once('>'))
}

fn database_name(name: &str) -> Option<&'static str> {
    let exact = name.parse::<Tz>().ok().map(Tz::name);
    exact.or_else(|| TZ_VARIANTS.iter().map(|zone| zone.name()).find(|zone| zone.eq_ignore_ascii_case(name)))
}

fn fixed_offset(name: &str) -> Option<i32> {
    let caps = tb_js::re!(r"^([+\-\u2212])([01]\d|2[0-3])(?::?([0-5]\d))?$").exec(name)?;
    let number = |group| caps.get(group).map_or(Some(0), |digits| digits.parse::<i32>().ok());
    let minutes = number(2)? * 60 + number(3)?;
    Some(if caps.at(1) == "+" { minutes } else { -minutes })
}

/// The zone behind a stored name. `None` exactly where `Intl.DateTimeFormat`
/// throws. Names differ from those of `tb_js::time::parts_in`: any letter case,
/// offsets such as `+08:00`, and old Java names such as `JST` are accepted.
pub fn resolve_cron_zone(timezone: &str) -> Option<CronZone> {
    if let Some(minutes) = fixed_offset(timezone) {
        return Some(CronZone::Offset(minutes));
    }
    let named = database_name(timezone);
    named.or_else(|| aliases().find(|(name, _)| name.eq_ignore_ascii_case(timezone)).and_then(|(_, zone)| database_name(zone))).map(CronZone::Named)
}

/// The trimmed name, unchanged, when it is a time zone.
pub fn normalize_cron_timezone(value: Option<&str>) -> Option<String> {
    let timezone = trim(value?);
    resolve_cron_zone(timezone).map(|_| timezone.to_owned())
}

/// `Intl.DateTimeFormat().resolvedOptions().timeZone`: ICU looks at `TZ` first,
/// where it accepts some spellings that are no time zone names by themselves.
fn system_timezone(tz: Option<&str>) -> Option<String> {
    let canonical =
        |name: &str| aliases().find(|(alias, _)| *alias == name).map(|(_, zone)| zone).or_else(|| name.parse::<Tz>().ok().map(Tz::name)).map(str::to_owned);
    // Not an Olson name: digits in the middle, a comma, or more than two digits.
    if let Some(tz) = tz.filter(|tz| cfg!(not(windows)) && tb_js::re!(r"^[^0-9,]*[0-9]{0,2}$").test(tz)) {
        let name = tz.strip_prefix(':').unwrap_or(tz);
        let name = name.strip_prefix("posix/").or_else(|| name.strip_prefix("right/")).unwrap_or(name);
        if let Some(caps) = tb_js::re!(r"^GMT([+-])(\d{1,2})$").exec(name).filter(|caps| !caps.at(2).trim_start_matches('0').is_empty()) {
            return Some(format!("{}{:0>2}:00", caps.at(1), caps.at(2)));
        }
        return canonical(name);
    }
    canonical(&iana_time_zone::get_timezone().ok()?)
}

pub fn resolve_default_cron_timezone() -> String {
    resolve_default_cron_timezone_from(|name| std::env::var(name).ok())
}

pub fn resolve_default_cron_timezone_from(env: impl Fn(&str) -> Option<String>) -> String {
    let named = |name: &str| normalize_cron_timezone(env(name).as_deref());
    named("CCTB_TIMEZONE")
        .or_else(|| named("TZ"))
        .or_else(|| normalize_cron_timezone(system_timezone(env("TZ").as_deref()).as_deref()))
        .unwrap_or_else(|| FALLBACK_CRON_TIMEZONE.to_owned())
}

/// Formats an ISO timestamp as wall-clock time in the given cron timezone, e.g.
/// "2026-06-01 13:00 (Asia/Shanghai)". Falls back to the default cron timezone
/// when none is given, and returns the raw value for an unparseable date. Used
/// so reminder confirmations and `/cron list` show local time, never raw UTC
/// like "2026-06-01T05:00:00.000Z" (which reads 8h off for a UTC+8 user).
pub fn format_in_cron_timezone(iso: &str, timezone: Option<&str>) -> String {
    let timezone = normalize_cron_timezone(timezone).unwrap_or_else(resolve_default_cron_timezone);
    match time::parse(iso).and_then(|ms| resolve_cron_zone(&timezone)?.parts(ms)) {
        Some(Parts { year, month, day, hour, minute, .. }) => format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02} ({timezone})"),
        None => iso.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_local_wall_clock_and_leaves_bad_dates_alone() {
        let at = |zone| format_in_cron_timezone("2026-06-01T05:00:00.000Z", zone);
        assert_eq!(at(Some("Asia/Shanghai")), "2026-06-01 13:00 (Asia/Shanghai)");
        assert_eq!(at(Some("America/New_York")), "2026-06-01 01:00 (America/New_York)");
        assert_eq!(at(Some(" UTC ")), "2026-06-01 05:00 (UTC)");
        assert_eq!(at(Some("-03:30")), "2026-06-01 01:30 (-03:30)");
        assert!(tb_js::re!(r"^\d{4}-\d{2}-\d{2} \d{2}:\d{2} \(.+\)$").test(&at(None)));
        assert_eq!(format_in_cron_timezone("not-a-date", Some("Asia/Shanghai")), "not-a-date");
    }

    /// Recorded from Node 24 with the time zone database 2026e.
    #[test]
    fn zones_that_stopped_changing_their_clocks_keep_the_time_node_shows() {
        assert_eq!(chrono_tz::IANA_TZDB_VERSION, "2025b", "SETTLED may not be needed any more");
        let at = |iso, zone| format_in_cron_timezone(iso, Some(zone)).split(" (").next().unwrap_or("").to_owned();
        for (zone, before, winter) in [
            ("America/Vancouver", "2026-01-15 09:00", "2026-12-25 10:00"),
            ("Canada/Pacific", "2026-01-15 09:00", "2026-12-25 10:00"),
            ("America/Edmonton", "2026-01-15 10:00", "2026-12-25 11:00"),
            ("canada/central", "2026-01-15 11:00", "2026-12-25 12:00"),
            ("Africa/Casablanca", "2026-01-15 18:00", "2026-12-25 17:00"),
            ("America/Los_Angeles", "2026-01-15 09:00", "2026-12-25 09:00"),
        ] {
            assert_eq!((at("2026-01-15T17:00:00.000Z", zone), at("2026-12-25T17:00:00.000Z", zone)), (before.to_owned(), winter.to_owned()), "{zone}");
        }
        // The last change happens at exactly that moment.
        for (names, since, minutes) in SETTLED {
            for name in names {
                let offset = |ms| CronZone::Named(name).parts(ms).unwrap().offset_minutes;
                assert!(offset(since - 1) != minutes && offset(since) == minutes, "{name}");
            }
        }
    }

    #[test]
    fn every_alias_leads_to_a_zone() {
        assert!(aliases().count() > 180);
        for (name, zone) in aliases() {
            assert!(resolve_cron_zone(name).is_some() && database_name(zone) == Some(zone), "{name}");
        }
    }

    /// Recorded from Node 24 on a computer set to Asia/Shanghai.
    #[test]
    #[cfg(not(windows))]
    fn the_default_follows_the_environment_as_icu_reads_it() {
        let system = iana_time_zone::get_timezone().unwrap();
        for (tz, expected) in [
            ("Foo/Bar", "UTC"),
            (":America/New_York", "America/New_York"),
            ("UTC+3", "UTC"),
            ("", "UTC"),
            ("EST5EDT4", &*system),
            ("posix/Asia/Tokyo", "Asia/Tokyo"),
            ("right/Asia/Tokyo", "Asia/Tokyo"),
            ("Asia/Kolkata", "Asia/Kolkata"),
            (":Asia/Kolkata", "Asia/Calcutta"),
            ("asia/tokyo", "asia/tokyo"),
            ("GMT+8", "+08:00"),
            ("<+08>-8", &*system),
            ("CST-8", "UTC"),
            ("MST7MDT", "MST7MDT"),
            ("Etc/Unknown", "UTC"),
        ] {
            assert_eq!(resolve_default_cron_timezone_from(|name| (name == "TZ").then(|| tz.to_owned())), expected, "{tz}");
        }
        let env = |name: &str| Some(if name == "TZ" { "UTC" } else { "Asia/Tokyo" }.to_owned());
        assert_eq!(resolve_default_cron_timezone_from(env), "Asia/Tokyo");
    }
}

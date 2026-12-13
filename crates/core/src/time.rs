//! Time: nanoseconds since the Unix epoch, UTC, and the calendar math to read and show it.

use std::time::{SystemTime, UNIX_EPOCH};

/// Nanoseconds since 1970-01-01 UTC.
pub type Ts = i64;

pub const SECOND: Ts = 1_000_000_000;
pub const MINUTE: Ts = 60 * SECOND;
pub const HOUR: Ts = 60 * MINUTE;
pub const DAY: Ts = 24 * HOUR;
/// A Julian year, for annualizing.
pub const YEAR: Ts = DAY * 36525 / 100;

pub fn now() -> Ts {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos() as Ts)
}

/// Days since 1970-01-01 of a date in the proleptic Gregorian calendar (Howard Hinnant's
/// algorithm).
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let (month, day) = (month as i64, day as i64);
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date `days` after 1970-01-01: year, month and day.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// Midnight UTC of `2015-01-31`.
pub fn parse_date(text: &str) -> Option<Ts> {
    let mut parts = text.trim().splitn(3, '-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    // 2015-02-31 would quietly be March 3rd.
    (civil_from_days(days) == (year, month, day)).then_some(days * DAY)
}

/// `2015-01-31`.
pub fn fmt_date(ts: Ts) -> String {
    let (year, month, day) = civil_from_days(ts.div_euclid(DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

/// `2015-01-31 14:30`, UTC.
pub fn fmt_ts(ts: Ts) -> String {
    let minutes = ts.rem_euclid(DAY) / MINUTE;
    format!("{} {:02}:{:02}", fmt_date(ts), minutes / 60, minutes % 60)
}

/// A bar's length.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Interval {
    M1,
    M5,
    M15,
    M30,
    H1,
    D1,
    W1,
}

impl Interval {
    pub const ALL: [Interval; 7] = [
        Interval::M1,
        Interval::M5,
        Interval::M15,
        Interval::M30,
        Interval::H1,
        Interval::D1,
        Interval::W1,
    ];

    pub fn nanos(self) -> Ts {
        match self {
            Interval::M1 => MINUTE,
            Interval::M5 => 5 * MINUTE,
            Interval::M15 => 15 * MINUTE,
            Interval::M30 => 30 * MINUTE,
            Interval::H1 => HOUR,
            Interval::D1 => DAY,
            Interval::W1 => 7 * DAY,
        }
    }

    /// `1m`, `1h`, `1d`, `1wk`: Yahoo's names, used in paths and the catalog too.
    pub fn name(self) -> &'static str {
        match self {
            Interval::M1 => "1m",
            Interval::M5 => "5m",
            Interval::M15 => "15m",
            Interval::M30 => "30m",
            Interval::H1 => "1h",
            Interval::D1 => "1d",
            Interval::W1 => "1wk",
        }
    }

    pub fn parse(name: &str) -> Option<Interval> {
        Interval::ALL.into_iter().find(|i| i.name() == name)
    }

    pub fn from_nanos(nanos: Ts) -> Option<Interval> {
        Interval::ALL.into_iter().find(|i| i.nanos() == nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_matches_known_dates() {
        for (date, days) in [
            ((1970, 1, 1), 0),
            ((2000, 3, 1), 11_017),
            ((2024, 2, 29), 19_782),
            ((1969, 12, 31), -1),
            ((1900, 1, 1), -25_567),
        ] {
            assert_eq!(days_from_civil(date.0, date.1, date.2), days, "{date:?}");
            assert_eq!(civil_from_days(days), date);
        }
        // Every day of 1600..2400 round-trips.
        for days in -135_000..156_000 {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }

    #[test]
    fn dates_parse_and_print() {
        let ts = parse_date("2015-01-31").unwrap();
        assert_eq!(ts, 1_422_662_400 * SECOND);
        assert_eq!(fmt_date(ts), "2015-01-31");
        assert_eq!(fmt_ts(ts + 14 * HOUR + 30 * MINUTE), "2015-01-31 14:30");
        assert_eq!(fmt_ts(-MINUTE), "1969-12-31 23:59");
        for bad in ["2015-02-31", "2015-13-01", "2015-1", "x", ""] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn intervals_have_names() {
        for interval in Interval::ALL {
            assert_eq!(Interval::parse(interval.name()), Some(interval));
            assert_eq!(Interval::from_nanos(interval.nanos()), Some(interval));
        }
    }
}

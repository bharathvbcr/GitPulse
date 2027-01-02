// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Words for dates, counts and sizes. The strings are those of
//! `src/lib/format.ts`, thresholds and empty fallbacks included.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use jiff::{tz::TimeZone, Timestamp};

static ZONE: OnceLock<TimeZone> = OnceLock::new();

/// Writes dates in the person's time zone from now on. The app calls it once,
/// before it draws; without it dates are in UTC and say so, which is what tests
/// see on any machine.
pub fn use_local_time() {
    let _ = ZONE.set(TimeZone::system());
}

/// The seconds a zone is ahead of UTC at a moment.
fn ahead(zone: &TimeZone, at: i64) -> i64 {
    Timestamp::from_second(at).map_or(0, |moment| i64::from(zone.to_offset(moment).seconds()))
}

/// `at` moved so that its UTC date and clock are those of the person's zone.
pub fn local_seconds(at: i64) -> i64 {
    at + ZONE.get().map_or(0, |zone| ahead(zone, at))
}

/// Seconds since 1970, as Git counts them.
pub fn now_seconds() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |since| since.as_secs() as i64)
}

/// "5m ago". Empty for a date that is not known.
pub fn relative_time(at: i64, now: i64) -> String {
    if at == 0 {
        return String::new();
    }
    let gone = (now - at).max(0);
    match gone {
        0..=59 => "just now".to_string(),
        60..=3_599 => format!("{}m ago", gone / 60),
        3_600..=86_399 => format!("{}h ago", gone / 3_600),
        86_400..=2_591_999 => format!("{}d ago", gone / 86_400),
        _ => format!("{}mo ago", gone / 2_592_000),
    }
}

/// The year, month and day of a count of days since 1970-01-01.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's algorithm: years start in March, so a leap day is last.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_from_march + 2) / 5 + 1) as u32;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The inverse of [`civil_from_days`].
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_from_march = i64::from((month + 9) % 12);
    let day_of_year = (153 * month_from_march + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `2026-12-31`, in the zone of [`use_local_time`]. Empty for a date that is not known.
pub fn date(at: i64) -> String {
    if at == 0 {
        return String::new();
    }
    let (year, month, day) = civil_from_days(local_seconds(at).div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

/// `2026-12-31 23:59`, and ` UTC` when that is not the person's own zone.
pub fn date_time(at: i64) -> String {
    if at == 0 {
        return String::new();
    }
    let seconds = local_seconds(at).rem_euclid(86_400);
    let (hour, minute) = (seconds / 3_600, seconds % 3_600 / 60);
    let zone = if ZONE.get().is_some() { "" } else { " UTC" };
    format!("{} {hour:02}:{minute:02}{zone}", date(at))
}

/// Seconds since 1970 of an RFC 3339 date such as GitHub's
/// `2026-12-31T23:59:00Z`, with or without an offset or a fraction.
pub fn parse_rfc3339(text: &str) -> Option<i64> {
    let text = text.trim();
    let (day, clock) = text.split_once(['T', 't', ' '])?;
    let mut parts = day.splitn(3, '-');
    let (year, month, day) = (
        parts.next()?.parse::<i64>().ok()?,
        parts.next()?.parse::<u32>().ok()?,
        parts.next()?.parse::<u32>().ok()?,
    );
    let (clock, offset) = match clock.find(['Z', 'z', '+', '-']) {
        Some(at) => (&clock[..at], &clock[at..]),
        None => (clock, "Z"),
    };
    let mut parts = clock.splitn(3, ':');
    let hour = parts.next()?.parse::<i64>().ok()?;
    let minute = parts.next()?.parse::<i64>().ok()?;
    let second = match parts.next() {
        Some(second) => second.split('.').next()?.parse::<i64>().ok()?,
        None => 0,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let shift = match offset.as_bytes().first()? {
        b'Z' | b'z' => 0,
        sign => {
            let (hours, minutes) = offset[1..].split_once(':')?;
            let minutes = hours.parse::<i64>().ok()? * 60 + minutes.parse::<i64>().ok()?;
            minutes * if *sign == b'-' { -60 } else { 60 }
        }
    };
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second - shift)
}

pub fn short_hash(hash: &str) -> &str {
    hash.get(..7).unwrap_or(hash)
}

/// "1 repository", "3 repositories".
pub fn plural(count: usize, one: &str, many: &str) -> String {
    let word = if count == 1 { one } else { many };
    format!("{} {word}", grouped(count as u64))
}

/// `12,345`.
pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// "1.5 MB", in steps of 1024.
pub fn bytes(count: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = count as f64;
    let mut unit = 0;
    while size >= 1024. && unit + 1 < UNITS.len() {
        size /= 1024.;
        unit += 1;
    }
    if unit == 0 {
        format!("{count} B")
    } else if size >= 100. {
        format!("{size:.0} {}", UNITS[unit])
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

/// "1h 02m", "3m 20s", "12s".
pub fn duration(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3_599 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3_600, seconds % 3_600 / 60),
    }
}

/// An error without its closing full stops, for a sentence that adds its own.
pub fn without_trailing_period(message: &str) -> &str {
    message.trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zone_moves_the_clock_by_its_offset_on_that_day() {
        let zone = jiff::tz::TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let january = super::parse_rfc3339("2026-01-15T12:00:00Z").unwrap();
        let july = super::parse_rfc3339("2026-07-15T12:00:00Z").unwrap();
        assert_eq!(super::ahead(&zone, january), -5 * 3_600);
        assert_eq!(super::ahead(&zone, july), -4 * 3_600);
    }

    #[test]
    fn relative_times_step_like_the_typescript() {
        let now = 1_000_000_000;
        for (ago, words) in [
            (0, "just now"),
            (59, "just now"),
            (60, "1m ago"),
            (3_600, "1h ago"),
            (86_400, "1d ago"),
            (2_592_000, "1mo ago"),
            (-50, "just now"),
        ] {
            assert_eq!(relative_time(now - ago, now), words);
        }
        assert_eq!(relative_time(0, now), "");
    }

    #[test]
    fn dates_go_both_ways() {
        for days in (-800_000..800_000).step_by(97) {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
        assert_eq!(date_time(1_798_761_540), "2026-12-31 23:59 UTC");
        assert_eq!(parse_rfc3339("2026-12-31T23:59:00Z"), Some(1_798_761_540));
        assert_eq!(
            parse_rfc3339("2027-01-01T05:29:00.123+05:30"),
            Some(1_798_761_540)
        );
        assert_eq!(parse_rfc3339("yesterday"), None);
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
    }

    #[test]
    fn counts_and_sizes() {
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(grouped(999), "999");
        assert_eq!(plural(1, "file", "files"), "1 file");
        assert_eq!(plural(0, "file", "files"), "0 files");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(duration(3_720), "1h 02m");
        assert_eq!(without_trailing_period("It failed. "), "It failed");
    }
}

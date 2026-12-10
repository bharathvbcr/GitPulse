//! Zero-dependency 5-field cron expression parser and next-occurrence calculator.
//!
//! Supports standard POSIX 5-field expressions (`minute hour day-of-month month
//! day-of-week`) in UTC plus named schedule presets (`@hourly`, `@daily`,
//! `@weekdays`, `@weekly`). Expressions are validated strictly before storage so
//! invalid schedules never silently stall the background daemon.

use std::fmt;

/// Named presets matching Waylode's Routines UI and Conductor/Codex schedules.
pub const PRESET_HOURLY: &str = "@hourly";
pub const PRESET_DAILY: &str = "@daily";
pub const PRESET_WEEKDAYS: &str = "@weekdays";
pub const PRESET_WEEKLY: &str = "@weekly";

/// Maximum search horizon when computing the next occurrence (4 years in minutes).
const MAX_SEARCH_MINUTES: u64 = 4 * 366 * 24 * 60;

/// Parsed 5-field cron schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    raw: String,
    minutes: [bool; 60],
    hours: [bool; 24],
    days_of_month: [bool; 32], // 1..=31
    months: [bool; 13],        // 1..=12
    days_of_week: [bool; 7],   // 0=Sun..=6=Sat
    dom_any: bool,
    dow_any: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronError {
    pub message: String,
}

impl CronError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CronError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CronError {}

/// Expands known `@preset` aliases into canonical 5-field cron expressions.
pub fn expand_preset(expr: &str) -> &str {
    match expr.trim() {
        PRESET_HOURLY => "0 * * * *",
        PRESET_DAILY => "0 2 * * *",
        PRESET_WEEKDAYS => "0 9 * * 1-5",
        PRESET_WEEKLY => "0 9 * * 1",
        other => other,
    }
}

impl CronSchedule {
    /// Parses and validates a 5-field cron expression or `@preset`.
    pub fn parse(expr: &str) -> Result<Self, CronError> {
        if expr.chars().any(char::is_control) {
            return Err(CronError::new(
                "cron expression must not contain control characters",
            ));
        }
        let trimmed = expr.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err(CronError::new("cron expression must be 1..=128 characters"));
        }
        let expanded = expand_preset(trimmed);
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(CronError::new(format!(
                "expected 5 cron fields (minute hour dom month dow), got {}",
                parts.len()
            )));
        }

        let mut minutes = [false; 60];
        parse_field(parts[0], 0, 59, &mut minutes, false)?;

        let mut hours = [false; 24];
        parse_field(parts[1], 0, 23, &mut hours, false)?;

        let mut days_of_month = [false; 32];
        let dom_any = parts[2] == "*";
        parse_field(parts[2], 1, 31, &mut days_of_month, false)?;

        let mut months = [false; 13];
        parse_field(parts[3], 1, 12, &mut months, false)?;

        let mut days_of_week = [false; 7];
        let dow_any = parts[4] == "*";
        parse_field(parts[4], 0, 7, &mut days_of_week, true)?;

        Ok(Self {
            raw: trimmed.to_string(),
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week,
            dom_any,
            dow_any,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Computes the next UTC Unix timestamp (in seconds) strictly after `after_unix_secs`.
    pub fn next_after(&self, after_unix_secs: i64) -> Result<i64, CronError> {
        let base_secs = after_unix_secs.max(0) as u64;
        // Start at the next whole minute boundary strictly after `after_unix_secs`.
        let mut candidate_min = (base_secs / 60) + 1;
        let limit = candidate_min.saturating_add(MAX_SEARCH_MINUTES);

        while candidate_min <= limit {
            let dt = unix_minutes_to_utc(candidate_min);
            if !self.months[dt.month as usize] {
                candidate_min += 24 * 60;
                candidate_min -= (candidate_min % (24 * 60)).min(candidate_min);
                continue;
            }
            let dom_match = self.days_of_month[dt.day as usize];
            let dow_match = self.days_of_week[dt.weekday as usize];
            let day_ok = match (self.dom_any, self.dow_any) {
                (true, true) => true,
                (false, true) => dom_match,
                (true, false) => dow_match,
                (false, false) => dom_match || dow_match,
            };
            if !day_ok {
                let mins_into_day = u64::from(dt.hour) * 60 + u64::from(dt.minute);
                candidate_min += (24 * 60) - mins_into_day;
                continue;
            }
            if !self.hours[dt.hour as usize] {
                candidate_min += 60 - u64::from(dt.minute);
                continue;
            }
            if self.minutes[dt.minute as usize] {
                return i64::try_from(candidate_min.saturating_mul(60))
                    .map_err(|_| CronError::new("computed next wake timestamp overflowed"));
            }
            candidate_min += 1;
        }

        Err(CronError::new(
            "cron expression has no matching time within the next 4 years",
        ))
    }
}

fn parse_field(
    field: &str,
    min: usize,
    max: usize,
    out: &mut [bool],
    wrap_sunday_seven: bool,
) -> Result<(), CronError> {
    if field.is_empty() {
        return Err(CronError::new("empty cron field"));
    }
    let mut matched_any = false;
    for item in field.split(',') {
        if item.is_empty() {
            return Err(CronError::new(format!(
                "empty list segment in cron field '{field}'"
            )));
        }
        let (range_part, step) = match item.split_once('/') {
            Some((lhs, rhs)) => {
                let step: usize = rhs.parse().map_err(|_| {
                    CronError::new(format!("invalid step '{rhs}' in cron field '{field}'"))
                })?;
                if step == 0 {
                    return Err(CronError::new(format!(
                        "step must be positive in cron field '{field}'"
                    )));
                }
                (lhs, step)
            }
            None => (item, 1),
        };

        let (start, end) = if range_part == "*" {
            let effective_max = if wrap_sunday_seven { 6 } else { max };
            (min, effective_max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = parse_num(a, min, max, field)?;
            let end = parse_num(b, min, max, field)?;
            if start > end {
                return Err(CronError::new(format!(
                    "inverted range '{range_part}' in cron field '{field}'"
                )));
            }
            (start, end)
        } else {
            let val = parse_num(range_part, min, max, field)?;
            let end = if item.contains('/') {
                if wrap_sunday_seven {
                    6
                } else {
                    max
                }
            } else {
                val
            };
            (val, end)
        };

        let mut v = start;
        while v <= end {
            let idx = if wrap_sunday_seven && v == 7 { 0 } else { v };
            if idx < out.len() {
                out[idx] = true;
                matched_any = true;
            }
            v = v.saturating_add(step);
        }
    }
    if !matched_any {
        return Err(CronError::new(format!(
            "cron field '{field}' matched no values"
        )));
    }
    Ok(())
}

fn parse_num(raw: &str, min: usize, max: usize, field: &str) -> Result<usize, CronError> {
    let val: usize = raw
        .parse()
        .map_err(|_| CronError::new(format!("invalid number '{raw}' in cron field '{field}'")))?;
    if val < min || val > max {
        return Err(CronError::new(format!(
            "value {val} out of range {min}..={max} in cron field '{field}'"
        )));
    }
    Ok(val)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UtcDateTime {
    year: i32,
    month: u8,   // 1..=12
    day: u8,     // 1..=31
    hour: u8,    // 0..=23
    minute: u8,  // 0..=59
    weekday: u8, // 0=Sun..=6=Sat
}

/// Howard Hinnant's civil-from-days algorithm: exact Gregorian UTC conversion
/// with zero external crate dependencies.
fn unix_minutes_to_utc(unix_minutes: u64) -> UtcDateTime {
    let days = (unix_minutes / (24 * 60)) as i64;
    let rem = (unix_minutes % (24 * 60)) as u32;
    let hour = (rem / 60) as u8;
    let minute = (rem % 60) as u8;
    // 1970-01-01 was a Thursday (weekday 4).
    let weekday = ((days + 4).rem_euclid(7)) as u8;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = (y + i64::from(m <= 2)) as i32;

    UtcDateTime {
        year,
        month: m as u8,
        day: d as u8,
        hour,
        minute,
        weekday,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_presets_and_computes_next_wake() {
        // 2026-01-05T08:30:00Z (Monday) = 1767601800
        let mon_0830 = 1_767_601_800i64;

        let hourly = CronSchedule::parse("@hourly").unwrap();
        let next_h = hourly.next_after(mon_0830).unwrap();
        assert_eq!(next_h, 1_767_603_600); // 09:00:00Z

        let weekdays = CronSchedule::parse("@weekdays").unwrap();
        let next_wd = weekdays.next_after(mon_0830).unwrap();
        assert_eq!(next_wd, 1_767_603_600); // Mon 09:00:00Z

        // 2026-01-09T10:00:00Z (Friday) -> next weekday 09:00 is Monday 2026-01-12T09:00:00Z
        let fri_1000 = 1_767_952_800i64;
        let next_mon = weekdays.next_after(fri_1000).unwrap();
        let dt = unix_minutes_to_utc((next_mon / 60) as u64);
        assert_eq!(
            (dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.weekday),
            (2026, 1, 12, 9, 0, 1)
        );
    }

    #[test]
    fn parses_daily_2am_and_custom_steps() {
        // 2026-01-05T01:45:00Z -> next 02:00:00Z is +15 minutes.
        let base = 1_767_577_500i64;
        let daily = CronSchedule::parse("0 2 * * *").unwrap();
        assert_eq!(daily.next_after(base).unwrap(), base + 15 * 60);

        let every_15 = CronSchedule::parse("*/15 * * * *").unwrap();
        assert_eq!(every_15.next_after(base).unwrap(), base + 15 * 60);
    }

    #[test]
    fn rejects_malformed_cron_expressions() {
        for bad in [
            "",
            "* * *",
            "60 * * * *",
            "* 24 * * *",
            "*/0 * * * *",
            "10-5 * * * *",
            "0 2 * * *\n",
            "not-a-cron",
        ] {
            assert!(
                CronSchedule::parse(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }
}

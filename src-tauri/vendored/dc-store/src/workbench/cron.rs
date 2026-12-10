//! Zero-dependency 5-field UTC cron parser and schedule evaluator.
//!
//! Shared by `dc-store` (validating `routines.put` and initializing
//! `next_run_at`) and the desktop host scheduler (evaluating due ticks and
//! collapsing missed intervals after machine sleep).
//!
//! Supported syntax (standard 5-field cron: `minute hour dom month dow`):
//! - `*` (any value)
//! - `*/step` (step over full range)
//! - `N` (single integer)
//! - `A-B` (inclusive range)
//! - `A-B/step` (stepped inclusive range)
//! - Comma-separated lists of the above
//! - Day of week accepts `0`..`7` where both `0` and `7` mean Sunday.

/// Canonical schedule presets supported by workbench routines.
pub const SCHEDULE_PRESETS: [&str; 5] = ["hourly", "daily", "weekdays", "weekly", "custom"];

/// Maximum missed intervals counted in a single wake evaluation to guarantee
/// bounded CPU work even after months of inactivity.
pub const MAX_MISSED_SCAN: u64 = 10_000;

/// Returns the canonical 5-field cron expression for a named preset, or `None`
/// for `"custom"` or unknown presets.
pub fn preset_cron(preset: &str) -> Option<&'static str> {
    match preset {
        "hourly" => Some("0 * * * *"),
        "daily" => Some("0 9 * * *"),
        "weekdays" => Some("0 9 * * 1-5"),
        "weekly" => Some("0 9 * * 1"),
        _ => None,
    }
}

/// Parsed 5-field cron schedule using bitmasks for O(1) matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    minutes: u64,   // bits 0..=59
    hours: u32,     // bits 0..=23
    doms: u32,      // bits 1..=31
    months: u16,    // bits 1..=12
    dows: u8,       // bits 0..=6 (0 = Sunday)
    dom_wild: bool, // true if dom field was `*`
    dow_wild: bool, // true if dow field was `*`
}

/// Result of evaluating a due schedule against the current wall-clock time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueEvaluation {
    /// Total scheduled fire times in `[scheduled_at, now]`.
    pub due_count: u64,
    /// The next scheduled fire time strictly greater than `now`.
    pub next_run_at: i64,
}

impl CronSchedule {
    /// Parses a standard 5-field cron expression (`minute hour dom month dow`).
    pub fn parse(expr: &str) -> Result<Self, String> {
        let trimmed = expr.trim();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!(
                "cron expression must have 5 whitespace-separated fields (got {})",
                parts.len()
            ));
        }
        let minutes = parse_field(parts[0], 0, 59, false)?;
        let hours = parse_field(parts[1], 0, 23, false)? as u32;
        let dom_wild = parts[2] == "*";
        let doms = parse_field(parts[2], 1, 31, false)? as u32;
        let months = parse_field(parts[3], 1, 12, false)? as u16;
        let dow_wild = parts[4] == "*";
        let dows = parse_field(parts[4], 0, 7, true)? as u8;

        Ok(Self {
            minutes,
            hours,
            doms,
            months,
            dows,
            dom_wild,
            dow_wild,
        })
    }

    /// Returns whether the UTC timestamp broken into `(year, month, day, hour, minute, dow)`
    /// matches this schedule. Standard Vixie cron semantics: if both DOM and DOW
    /// are restricted (neither is `*`), either matching satisfies the day.
    fn matches_day(&self, month: u32, day: u32, dow: u32) -> bool {
        if (self.months & (1u16 << month)) == 0 {
            return false;
        }
        let dom_match = (self.doms & (1u32 << day)) != 0;
        let dow_match = (self.dows & (1u8 << dow)) != 0;
        if !self.dom_wild && !self.dow_wild {
            dom_match || dow_match
        } else {
            dom_match && dow_match
        }
    }

    /// Computes the next fire timestamp (Unix seconds, UTC, minute-aligned)
    /// strictly greater than `after_unix_secs`.
    pub fn next_after(&self, after_unix_secs: i64) -> Option<i64> {
        // Start at the next whole minute strictly after `after_unix_secs`.
        let start_min = after_unix_secs.div_euclid(60).checked_add(1)?;
        let mut day_num = start_min.div_euclid(1440);
        let mut min_of_day = start_min.rem_euclid(1440) as u32;

        // Search up to 8 years (covers leap years like Feb 29).
        let max_days = 366 * 8;
        for _ in 0..max_days {
            let (year, month, day) = civil_from_days(day_num);
            let dow = (day_num + 4).rem_euclid(7) as u32; // 1970-01-01 was Thursday (4)
            let _ = year;
            if self.matches_day(month, day, dow) {
                let start_hour = min_of_day / 60;
                let start_minute = min_of_day % 60;
                for hour in start_hour..24 {
                    if (self.hours & (1u32 << hour)) == 0 {
                        continue;
                    }
                    let first_min = if hour == start_hour { start_minute } else { 0 };
                    for minute in first_min..60 {
                        if (self.minutes & (1u64 << minute)) != 0 {
                            let total_mins = day_num
                                .checked_mul(1440)?
                                .checked_add(i64::from(hour * 60 + minute))?;
                            return total_mins.checked_mul(60);
                        }
                    }
                }
            }
            day_num = day_num.checked_add(1)?;
            min_of_day = 0;
        }
        None
    }

    /// Evaluates how many scheduled intervals fell in `[scheduled_at, now]` and
    /// computes the next scheduled run strictly after `now`.
    pub fn evaluate_due(&self, scheduled_at: i64, now: i64) -> Option<DueEvaluation> {
        if scheduled_at > now {
            return Some(DueEvaluation {
                due_count: 0,
                next_run_at: scheduled_at,
            });
        }
        let mut count: u64 = 1;
        let mut cursor = scheduled_at;
        while count < MAX_MISSED_SCAN {
            let next = self.next_after(cursor)?;
            if next > now {
                return Some(DueEvaluation {
                    due_count: count,
                    next_run_at: next,
                });
            }
            count += 1;
            cursor = next;
        }
        let next_run_at = self.next_after(now)?;
        Some(DueEvaluation {
            due_count: count,
            next_run_at,
        })
    }
}

/// Resolves a preset + optional custom cron string into a validated expression
/// and parsed [`CronSchedule`].
pub fn resolve_schedule(
    preset: &str,
    custom_expr: Option<&str>,
) -> Result<(String, CronSchedule), String> {
    let expr = if preset == "custom" {
        let raw = custom_expr
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "custom schedule preset requires a cron_expr".to_string())?;
        raw.to_owned()
    } else if let Some(canonical) = preset_cron(preset) {
        canonical.to_owned()
    } else {
        return Err(format!(
            "unsupported schedule_preset '{preset}'; expected hourly, daily, weekdays, weekly, or custom"
        ));
    };
    let schedule = CronSchedule::parse(&expr)?;
    // Verify the schedule can actually match at least one future date (e.g. rejects Feb 31).
    if schedule.next_after(0).is_none() {
        return Err("cron expression never matches any calendar date".into());
    }
    Ok((expr, schedule))
}

fn parse_field(field: &str, min: u32, max: u32, wrap_seven_to_zero: bool) -> Result<u64, String> {
    if field.is_empty() {
        return Err("empty cron field".into());
    }
    let mut mask: u64 = 0;
    for part in field.split(',') {
        if part.is_empty() {
            return Err(format!("empty list item in cron field '{field}'"));
        }
        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let s: u32 = rhs
                    .parse()
                    .map_err(|_| format!("invalid step '{rhs}' in cron field '{field}'"))?;
                if s == 0 {
                    return Err(format!("step must be >= 1 in cron field '{field}'"));
                }
                (lhs, s)
            }
            None => (part, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, if wrap_seven_to_zero { 6 } else { max })
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = parse_num(a, min, max)?;
            let end = parse_num(b, min, max)?;
            if start > end {
                return Err(format!("inverted range '{range_part}' in cron field '{field}'"));
            }
            (start, end)
        } else {
            let val = parse_num(range_part, min, max)?;
            if part.contains('/') {
                (val, if wrap_seven_to_zero { 6 } else { max })
            } else {
                (val, val)
            }
        };
        let mut current = start;
        while current <= end {
            let bit = if wrap_seven_to_zero && current == 7 {
                0
            } else {
                current
            };
            mask |= 1u64 << bit;
            match current.checked_add(step) {
                Some(next) => current = next,
                None => break,
            }
        }
    }
    if mask == 0 {
        return Err(format!("cron field '{field}' matched no values"));
    }
    Ok(mask)
}

fn parse_num(raw: &str, min: u32, max: u32) -> Result<u32, String> {
    let val: u32 = raw
        .parse()
        .map_err(|_| format!("invalid number '{raw}' in cron expression"))?;
    if val < min || val > max {
        return Err(format!(
            "cron value {val} out of range {min}..={max}"
        ));
    }
    Ok(val)
}

/// Howard Hinnant's civil-from-days algorithm: converts days since 1970-01-01
/// into `(year, month 1..=12, day 1..=31)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_presets_and_computes_next_ticks() {
        // 2026-01-05 is Monday 08:30:00 UTC -> 1767601800
        let mon_0830 = 1_767_601_800;
        let (_, hourly) = resolve_schedule("hourly", None).unwrap();
        assert_eq!(hourly.next_after(mon_0830), Some(mon_0830 + 30 * 60));

        let (_, weekdays) = resolve_schedule("weekdays", None).unwrap();
        // Same day 09:00 UTC
        assert_eq!(weekdays.next_after(mon_0830), Some(mon_0830 + 30 * 60));

        // Friday 2026-01-09 09:00 UTC -> next weekday is Monday 2026-01-12 09:00 UTC (+3 days)
        let fri_0900 = mon_0830 + 30 * 60 + 4 * 86_400;
        assert_eq!(weekdays.next_after(fri_0900), Some(fri_0900 + 3 * 86_400));
    }

    #[test]
    fn evaluates_missed_intervals_after_sleep() {
        let sched = CronSchedule::parse("0 * * * *").unwrap();
        let start = 1_767_600_000; // 08:00 UTC
        // Machine wakes 3h15m later at 11:15 UTC -> missed 08:00, 09:00, 10:00, 11:00 = 4 intervals
        let wake = start + 3 * 3600 + 15 * 60;
        let eval = sched.evaluate_due(start, wake).unwrap();
        assert_eq!(eval.due_count, 4);
        assert_eq!(eval.next_run_at, start + 4 * 3600);
    }

    #[test]
    fn rejects_invalid_and_impossible_cron_expressions() {
        assert!(CronSchedule::parse("* * *").is_err());
        assert!(CronSchedule::parse("60 * * * *").is_err());
        assert!(CronSchedule::parse("*/0 * * * *").is_err());
        assert!(resolve_schedule("custom", Some("0 0 31 2 *")).is_err());
        assert!(resolve_schedule("custom", None).is_err());
        assert!(resolve_schedule("bogus", None).is_err());
    }

    #[test]
    fn sunday_accepts_zero_and_seven() {
        let a = CronSchedule::parse("0 9 * * 0").unwrap();
        let b = CronSchedule::parse("0 9 * * 7").unwrap();
        assert_eq!(a.next_after(1_767_601_800), b.next_after(1_767_601_800));
    }
}

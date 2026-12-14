//! Pure-Rust Mermaid Gantt Chart (`gantt`) IR parser and timeline SVG renderer.
//!
//! Supports ISO and non-ISO `dateFormat` patterns (`YYYY-MM-DD`, `DD-MM-YYYY`,
//! `DD/MM/YYYY`, `MM/DD/YYYY`, `YYYY/MM/DD`, `DD.MM.YYYY`, `YYYYMMDD`, …),
//! `excludes` directives (`weekends`, weekday names, and specific excluded dates),
//! `after` dependencies (including multi-dependency lists), milestones, and
//! `done`/`active`/`crit` statuses.

use std::collections::HashMap;

use super::frontend::{preprocess, strip_prefix_ci};
use super::ir::{GanttExcludes, GanttIr, GanttTask, GanttTaskStatus};
use super::svg::{clean_label, estimate_text_width, SvgBuilder};
use super::{MermaidError, MAX_NODES};

pub fn parse(source: &str) -> Result<GanttIr, MermaidError> {
    let pre = preprocess(source)?;
    parse_lines(&pre.lines)
}

pub(crate) fn parse_lines(lines: &[String]) -> Result<GanttIr, MermaidError> {
    let mut iter = lines.iter().map(String::as_str);
    let header = iter
        .next()
        .ok_or_else(|| MermaidError::Parse("empty gantt chart".into()))?;
    if !header.eq_ignore_ascii_case("gantt") {
        return Err(MermaidError::Parse(format!(
            "expected `gantt` header, found `{header}`"
        )));
    }

    let mut title = String::new();
    let mut date_format = String::from("YYYY-MM-DD");
    let mut excludes = GanttExcludes::default();
    let mut current_section = String::new();
    let mut tasks: Vec<GanttTask> = Vec::new();
    let mut task_ends: HashMap<String, i64> = HashMap::new();
    let mut last_end: Option<i64> = None;

    for line in iter {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = strip_prefix_ci(line, "title ") {
            title = clean_label(rest);
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "dateformat ") {
            let fmt = rest.trim();
            if !fmt.is_empty() {
                date_format = fmt.to_owned();
            }
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "excludes ") {
            parse_excludes(rest, &date_format, &mut excludes);
            continue;
        }
        if lower.starts_with("axisformat ")
            || lower.starts_with("includes ")
            || lower.starts_with("tickinterval ")
            || lower.starts_with("weekday ")
            || lower.starts_with("todaymarker ")
        {
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "section ") {
            current_section = clean_label(rest);
            continue;
        }

        // Task line: `Task Name : [tags,] [id,] [start,] [duration|end]`
        let Some((name_raw, spec_raw)) = line.split_once(':') else {
            return Err(MermaidError::Parse(format!(
                "invalid gantt task `{line}` (expected `Name : spec`)"
            )));
        };
        let name = clean_label(name_raw);
        if name.is_empty() {
            return Err(MermaidError::Parse(format!(
                "empty gantt task name in `{line}`"
            )));
        }
        if tasks.len() >= MAX_NODES {
            return Err(MermaidError::BudgetExceeded(format!(
                "gantt chart exceeds maximum of {MAX_NODES} tasks"
            )));
        }

        let tokens: Vec<&str> = spec_raw
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return Err(MermaidError::Parse(format!(
                "gantt task `{name}` has empty schedule specification"
            )));
        }

        let mut status = GanttTaskStatus::Normal;
        let mut id: Option<String> = None;
        let mut start_day: Option<i64> = None;
        let mut end_day_explicit: Option<i64> = None;
        let mut working_duration: Option<i64> = None;

        for tok in tokens {
            let t_lower = tok.to_ascii_lowercase();
            match t_lower.as_str() {
                "done" => {
                    if status == GanttTaskStatus::Normal {
                        status = GanttTaskStatus::Done;
                    }
                    continue;
                }
                "active" => {
                    if status != GanttTaskStatus::Crit {
                        status = GanttTaskStatus::Active;
                    }
                    continue;
                }
                "crit" => {
                    status = GanttTaskStatus::Crit;
                    continue;
                }
                "milestone" => {
                    status = GanttTaskStatus::Milestone;
                    continue;
                }
                _ => {}
            }

            if let Some(dep_raw) = strip_prefix_ci(tok, "after ") {
                let mut latest_dep: Option<i64> = None;
                for dep_id in dep_raw.split_whitespace() {
                    if let Some(&dep_end) = task_ends.get(dep_id) {
                        latest_dep = Some(latest_dep.map_or(dep_end, |cur| cur.max(dep_end)));
                    } else {
                        return Err(MermaidError::Parse(format!(
                            "gantt task `{name}` references unknown task `{dep_id}`"
                        )));
                    }
                }
                if let Some(dep_start) = latest_dep {
                    start_day = Some(dep_start);
                }
                continue;
            }

            if let Some(day) = parse_date_with_format(tok, &date_format) {
                if start_day.is_none() {
                    start_day = Some(day);
                } else {
                    end_day_explicit = Some(day);
                }
                continue;
            }

            if let Some(dur) = parse_duration_days(tok) {
                working_duration = Some(dur);
                continue;
            }

            // Otherwise treat as task id
            if id.is_none() {
                id = Some(tok.to_owned());
            }
        }

        let mut start = start_day.or(last_end).unwrap_or(0);
        if excludes.has_any() && status != GanttTaskStatus::Milestone {
            start = next_non_excluded_day(start, &excludes);
        }

        let calendar_dur = if status == GanttTaskStatus::Milestone {
            0
        } else if let Some(explicit_end) = end_day_explicit {
            (explicit_end - start).max(1)
        } else {
            let work_days = working_duration.unwrap_or(3).max(1);
            if excludes.has_any() {
                let end = advance_working_days(start, work_days, &excludes);
                (end - start).max(1)
            } else {
                work_days
            }
        };

        let end = start + calendar_dur;
        if let Some(ref task_id) = id {
            task_ends.insert(task_id.clone(), end);
        }
        last_end = Some(if calendar_dur == 0 { start + 1 } else { end });

        tasks.push(GanttTask {
            id,
            name,
            section: current_section.clone(),
            status,
            start_day: start,
            duration_days: calendar_dur,
        });
    }

    if tasks.is_empty() {
        return Err(MermaidError::Parse("gantt chart contains no tasks".into()));
    }

    Ok(GanttIr {
        title,
        date_format,
        excludes,
        tasks,
    })
}

pub fn render(source: &str) -> Result<String, MermaidError> {
    let ir = parse(source)?;
    Ok(layout(&ir))
}

pub(crate) fn render_lines(lines: &[String]) -> Result<String, MermaidError> {
    let ir = parse_lines(lines)?;
    Ok(layout(&ir))
}

fn parse_excludes(rest: &str, date_format: &str, excludes: &mut GanttExcludes) {
    for part in rest
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match part.to_ascii_lowercase().as_str() {
            "weekends" => {
                excludes.weekdays[0] = true; // Sunday
                excludes.weekdays[6] = true; // Saturday
            }
            "sunday" | "sun" => excludes.weekdays[0] = true,
            "monday" | "mon" => excludes.weekdays[1] = true,
            "tuesday" | "tue" => excludes.weekdays[2] = true,
            "wednesday" | "wed" => excludes.weekdays[3] = true,
            "thursday" | "thu" => excludes.weekdays[4] = true,
            "friday" | "fri" => excludes.weekdays[5] = true,
            "saturday" | "sat" => excludes.weekdays[6] = true,
            _ => {
                if let Some(day) = parse_date_with_format(part, date_format) {
                    if !excludes.dates.contains(&day) {
                        excludes.dates.push(day);
                    }
                }
            }
        }
    }
}

fn next_non_excluded_day(mut day: i64, excludes: &GanttExcludes) -> i64 {
    // Cap at 366 steps so a degenerate "exclude all 7 weekdays" cannot loop forever.
    for _ in 0..366 {
        if !excludes.is_excluded(day) {
            return day;
        }
        day += 1;
    }
    day
}

fn advance_working_days(start: i64, working_days: i64, excludes: &GanttExcludes) -> i64 {
    let mut counted = 0i64;
    let max_steps = (working_days * 8).max(366);
    for day in start..start + max_steps {
        if !excludes.is_excluded(day) {
            counted += 1;
            if counted >= working_days {
                return day + 1;
            }
        }
    }
    start + working_days
}

/// Parses a date token according to the chart's `dateFormat`, with fallback to
/// standard ISO `YYYY-MM-DD`.
fn parse_date_with_format(tok: &str, date_format: &str) -> Option<i64> {
    // Strip optional time portion (e.g. `2026-01-05 09:00` or `2026-01-05T09:00`).
    let date_part = tok.split([' ', 'T']).next().unwrap_or(tok).trim();
    let fmt_date = date_format
        .split([' ', 'T'])
        .next()
        .unwrap_or(date_format)
        .trim();

    if let Some(day) = parse_by_pattern(date_part, fmt_date) {
        return Some(day);
    }
    parse_iso_date(date_part)
}

fn parse_by_pattern(date_str: &str, fmt: &str) -> Option<i64> {
    let upper = fmt.to_ascii_uppercase();
    // Compact YYYYMMDD
    if upper == "YYYYMMDD" && date_str.len() == 8 && date_str.bytes().all(|b| b.is_ascii_digit()) {
        let y: i64 = date_str[0..4].parse().ok()?;
        let m: i64 = date_str[4..6].parse().ok()?;
        let d: i64 = date_str[6..8].parse().ok()?;
        return validate_and_convert(y, m, d);
    }

    // Determine separator in format (`-`, `/`, `.`)
    let sep = if upper.contains('/') {
        '/'
    } else if upper.contains('.') {
        '.'
    } else if upper.contains('-') {
        '-'
    } else {
        return None;
    };

    let fmt_parts: Vec<&str> = upper.split(sep).collect();
    let val_parts: Vec<&str> = date_str.split(sep).collect();
    if fmt_parts.len() != 3 || val_parts.len() != 3 {
        return None;
    }

    let mut year: Option<i64> = None;
    let mut month: Option<i64> = None;
    let mut day: Option<i64> = None;

    for (fp, vp) in fmt_parts.iter().zip(val_parts.iter()) {
        let num: i64 = vp.parse().ok()?;
        if fp.starts_with('Y') {
            let y = if fp.len() == 2 && num < 100 {
                2000 + num
            } else {
                num
            };
            year = Some(y);
        } else if fp.starts_with('M') {
            month = Some(num);
        } else if fp.starts_with('D') {
            day = Some(num);
        } else {
            return None;
        }
    }

    validate_and_convert(year?, month?, day?)
}

fn validate_and_convert(y: i64, m: i64, d: i64) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || !(1..=9999).contains(&y) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

/// Parses `YYYY-MM-DD` into a monotonic civil day number (Howard Hinnant algorithm).
fn parse_iso_date(s: &str) -> Option<i64> {
    let mut parts = s.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    validate_and_convert(y, m, d)
}

pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

fn format_day_label(day: i64, has_real_dates: bool) -> String {
    if !has_real_dates {
        return format!("Day {}", day + 1);
    }
    let (_y, m, d) = civil_from_days(day);
    format!("{m:02}-{d:02}")
}

fn parse_duration_days(s: &str) -> Option<i64> {
    let lower = s.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix('d') {
        return num.parse::<i64>().ok().map(|v| v.max(1));
    }
    if let Some(num) = lower.strip_suffix('w') {
        return num.parse::<i64>().ok().map(|v| (v * 7).max(1));
    }
    if let Some(num) = lower.strip_suffix('h') {
        return num.parse::<i64>().ok().map(|v| ((v + 23) / 24).max(1));
    }
    None
}

pub fn layout(ir: &GanttIr) -> String {
    let title = &ir.title;
    let tasks = &ir.tasks;
    let min_day = tasks.iter().map(|t| t.start_day).min().unwrap_or(0);
    let max_day = tasks
        .iter()
        .map(|t| t.start_day + t.duration_days.max(1))
        .max()
        .unwrap_or(min_day + 1);
    let span_days = (max_day - min_day).max(1);
    let has_real_dates = min_day > 1000;

    let label_col_w = tasks
        .iter()
        .map(|t| estimate_text_width(&t.name, 12.0) + 32.0)
        .fold(160.0_f64, f64::max)
        .min(260.0);

    let pad_x = 24.0;
    let top_title_h = if title.is_empty() { 16.0 } else { 42.0 };
    let axis_h = 28.0;
    let row_h = 34.0;
    let section_h = 24.0;
    let chart_w = 460.0_f64;
    let total_w = pad_x + label_col_w + chart_w + pad_x;

    enum VisualRow<'a> {
        Section(&'a str),
        Task(&'a GanttTask),
    }
    let mut rows: Vec<VisualRow<'_>> = Vec::new();
    let mut prev_section = "";
    for t in tasks {
        if !t.section.is_empty() && t.section.as_str() != prev_section {
            rows.push(VisualRow::Section(&t.section));
            prev_section = &t.section;
        }
        rows.push(VisualRow::Task(t));
    }

    let body_h: f64 = rows
        .iter()
        .map(|r| match r {
            VisualRow::Section(_) => section_h,
            VisualRow::Task(_) => row_h,
        })
        .sum();
    let chart_top = top_title_h + axis_h;
    let total_h = chart_top + body_h + 20.0;

    let mut svg = SvgBuilder::new(
        total_w,
        total_h,
        if title.is_empty() {
            format!("Gantt chart with {} tasks", tasks.len())
        } else {
            format!("Gantt chart: {title}")
        },
    );

    if !title.is_empty() {
        svg.text(
            total_w / 2.0,
            22.0,
            title,
            "middle",
            "md-label md-label-bold",
        );
    }

    let chart_x = pad_x + label_col_w;
    svg.rect(chart_x, chart_top, chart_w, body_h, 4.0, "md-gantt-bg");

    let ticks = 5usize;
    for t in 0..=ticks {
        let frac = (t as f64) / (ticks as f64);
        let x = chart_x + frac * chart_w;
        svg.line(x, chart_top, x, chart_top + body_h, "md-gantt-grid");
        let day = min_day + ((span_days as f64) * frac).round() as i64;
        let lbl = format_day_label(day, has_real_dates);
        svg.text(x, chart_top - 12.0, &lbl, "middle", "md-edge-label");
    }

    let mut y = chart_top;
    for row in rows {
        match row {
            VisualRow::Section(sec) => {
                svg.rect(
                    pad_x,
                    y,
                    total_w - pad_x * 2.0,
                    section_h,
                    3.0,
                    "md-gantt-section",
                );
                svg.text(
                    pad_x + 10.0,
                    y + section_h / 2.0,
                    sec,
                    "start",
                    "md-subgraph-title",
                );
                y += section_h;
            }
            VisualRow::Task(task) => {
                let cy = y + row_h / 2.0;
                svg.text(pad_x + 8.0, cy, &task.name, "start", "md-er-name");

                let start_frac = ((task.start_day - min_day) as f64) / (span_days as f64);
                let bx = chart_x + start_frac * chart_w;

                if task.status == GanttTaskStatus::Milestone {
                    let s = 8.0;
                    svg.polygon(
                        &[(bx, cy - s), (bx + s, cy), (bx, cy + s), (bx - s, cy)],
                        "md-gantt-crit",
                    );
                } else {
                    let dur_frac = (task.duration_days as f64) / (span_days as f64);
                    let bw = (dur_frac * chart_w).max(12.0);
                    let bar_class = match task.status {
                        GanttTaskStatus::Done => "md-gantt-done",
                        GanttTaskStatus::Active => "md-gantt-active",
                        GanttTaskStatus::Crit => "md-gantt-crit",
                        GanttTaskStatus::Normal | GanttTaskStatus::Milestone => "md-gantt-bar",
                    };
                    svg.rect(bx, y + 7.0, bw, row_h - 14.0, 4.0, bar_class);
                }
                y += row_h;
            }
        }
    }

    svg.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_non_iso_date_format_and_excludes_weekends() {
        // 2026-01-02 is Friday. A 3-working-day task excluding weekends spans
        // Fri (Jan 2), Mon (Jan 5), Tue (Jan 6) => calendar duration = 5 days (Jan 2..Jan 7).
        let src = "\
gantt
    title Sprint Plan
    dateFormat DD-MM-YYYY
    excludes weekends
    section Core
    Design :done, d1, 02-01-2026, 3d
    Build  :active, b1, after d1, 2d
";
        let ir = parse(src).expect("non-ISO dateFormat and excludes should parse");
        assert_eq!(ir.date_format, "DD-MM-YYYY");
        assert!(ir.excludes.weekdays[0] && ir.excludes.weekdays[6]);
        let jan2 = days_from_civil(2026, 1, 2);
        let jan7 = days_from_civil(2026, 1, 7);
        assert_eq!(ir.tasks[0].start_day, jan2);
        assert_eq!(ir.tasks[0].duration_days, 5);
        assert_eq!(ir.tasks[1].start_day, jan7);
        assert_eq!(ir.tasks[1].duration_days, 2);
    }

    #[test]
    fn parses_slash_date_format_and_specific_excluded_date() {
        let src = "\
gantt
    dateFormat YYYY/MM/DD
    excludes 2026/03/03
    Task A :a1, 2026/03/02, 2d
";
        let ir = parse(src).expect("slash dateFormat should parse");
        let mar2 = days_from_civil(2026, 3, 2);
        assert_eq!(ir.tasks[0].start_day, mar2);
        // Mar 2 (work day 1), Mar 3 (excluded), Mar 4 (work day 2) => 3 calendar days
        assert_eq!(ir.tasks[0].duration_days, 3);
    }
}

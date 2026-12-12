//! Pure-Rust Mermaid Gantt Chart (`gantt`) parser and timeline SVG renderer.

use std::collections::HashMap;

use super::svg::{clean_label, estimate_text_width, SvgBuilder};
use super::{MermaidError, MAX_NODES};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskStatus {
    Normal,
    Done,
    Active,
    Crit,
    Milestone,
}

#[derive(Clone, Debug)]
struct Task {
    name: String,
    section: String,
    status: TaskStatus,
    start_day: i64,
    duration_days: i64,
}

pub fn render(source: &str) -> Result<String, MermaidError> {
    let mut lines = source
        .lines()
        .map(strip_comment)
        .map(str::trim)
        .filter(|l| !l.is_empty());

    let header = lines
        .next()
        .ok_or_else(|| MermaidError::Parse("empty gantt chart".into()))?;
    if !header.eq_ignore_ascii_case("gantt") {
        return Err(MermaidError::Parse(format!(
            "expected `gantt` header, found `{header}`"
        )));
    }

    let mut title = String::new();
    let mut current_section = String::new();
    let mut tasks: Vec<Task> = Vec::new();
    let mut task_ends: HashMap<String, i64> = HashMap::new();
    let mut last_end: Option<i64> = None;

    for line in lines {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = strip_prefix_ci(line, "title ") {
            title = clean_label(rest);
            continue;
        }
        if lower.starts_with("dateformat ")
            || lower.starts_with("axisformat ")
            || lower.starts_with("excludes ")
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

        let mut status = TaskStatus::Normal;
        let mut id: Option<String> = None;
        let mut start_day: Option<i64> = None;
        let mut duration_days: Option<i64> = None;

        for tok in tokens {
            let t_lower = tok.to_ascii_lowercase();
            match t_lower.as_str() {
                "done" => {
                    if status == TaskStatus::Normal {
                        status = TaskStatus::Done;
                    }
                    continue;
                }
                "active" => {
                    if status != TaskStatus::Crit {
                        status = TaskStatus::Active;
                    }
                    continue;
                }
                "crit" => {
                    status = TaskStatus::Crit;
                    continue;
                }
                "milestone" => {
                    status = TaskStatus::Milestone;
                    continue;
                }
                _ => {}
            }

            if let Some(dep_raw) = strip_prefix_ci(tok, "after ") {
                let dep_id = dep_raw.split_whitespace().next().unwrap_or("");
                if let Some(&dep_end) = task_ends.get(dep_id) {
                    start_day = Some(dep_end);
                } else {
                    return Err(MermaidError::Parse(format!(
                        "gantt task `{name}` references unknown task `{dep_id}`"
                    )));
                }
                continue;
            }

            if let Some(day) = parse_iso_date(tok) {
                if start_day.is_none() {
                    start_day = Some(day);
                } else if let Some(s) = start_day {
                    duration_days = Some((day - s).max(1));
                }
                continue;
            }

            if let Some(dur) = parse_duration_days(tok) {
                duration_days = Some(dur);
                continue;
            }

            // Otherwise treat as task id
            if id.is_none() {
                id = Some(tok.to_owned());
            }
        }

        let start = start_day.or(last_end).unwrap_or(0);
        let dur = if status == TaskStatus::Milestone {
            0
        } else {
            duration_days.unwrap_or(3).max(1)
        };
        let end = start + dur.max(1);
        if let Some(task_id) = id {
            task_ends.insert(task_id, start + dur);
        }
        last_end = Some(end);

        tasks.push(Task {
            name,
            section: current_section.clone(),
            status,
            start_day: start,
            duration_days: dur,
        });
    }

    if tasks.is_empty() {
        return Err(MermaidError::Parse("gantt chart contains no tasks".into()));
    }

    Ok(draw_gantt(&title, &tasks))
}

fn strip_comment(line: &str) -> &str {
    match line.find("%%") {
        Some(pos) => &line[..pos],
        None => line,
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Parses `YYYY-MM-DD` into a monotonic civil day number (Howard Hinnant algorithm).
fn parse_iso_date(s: &str) -> Option<i64> {
    let mut parts = s.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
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

fn draw_gantt(title: &str, tasks: &[Task]) -> String {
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

    // Count visual rows including section headers.
    enum VisualRow<'a> {
        Section(&'a str),
        Task(&'a Task),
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

    // Chart background & vertical grid lines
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

    // Rows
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

                if task.status == TaskStatus::Milestone {
                    let s = 8.0;
                    svg.polygon(
                        &[(bx, cy - s), (bx + s, cy), (bx, cy + s), (bx - s, cy)],
                        "md-gantt-crit",
                    );
                } else {
                    let dur_frac = (task.duration_days as f64) / (span_days as f64);
                    let bw = (dur_frac * chart_w).max(12.0);
                    let bar_class = match task.status {
                        TaskStatus::Done => "md-gantt-done",
                        TaskStatus::Active => "md-gantt-active",
                        TaskStatus::Crit => "md-gantt-crit",
                        TaskStatus::Normal | TaskStatus::Milestone => "md-gantt-bar",
                    };
                    svg.rect(bx, y + 7.0, bw, row_h - 14.0, 4.0, bar_class);
                }
                y += row_h;
            }
        }
    }

    svg.finish()
}

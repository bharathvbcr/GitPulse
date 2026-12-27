// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What stands beside the code: which lines changed, who last changed each,
//! where language findings are, and where a line went in another version.
//!
//! The rules match `src/lib/files/margin` in the app. All of it is bounded:
//! past a limit the answer is `None` or `exact: false`, never a partial result
//! that looks whole. Lines are zero-based and ranges end-exclusive.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use crate::guards::GuardFinding;

/// The longest file that is compared.
pub const MAX_DIFF_LINES: usize = 80_000;
/// Edits looked for between lines both versions have. Work and memory grow
/// with its square.
pub const MAX_DIFF_EDITS: usize = 1_200;

// ------------------------------------------------------------------ line diff

/// An empty side is a pure insertion or deletion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineHunk {
    pub base: Range<usize>,
    pub lines: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineDiff {
    /// In order, never touching each other.
    pub hunks: Vec<LineHunk>,
    /// False when the versions differ too much to line up: one hunk then
    /// covers all of the difference.
    pub exact: bool,
}

/// An editor holds a CRLF file without its `\r`, and marking every line of it
/// as changed would say nothing about the edit.
fn bare(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// `None` when either side is over [`MAX_DIFF_LINES`].
pub fn diff_lines(base: &[impl AsRef<str>], text: &[impl AsRef<str>]) -> Option<LineDiff> {
    if base.len() > MAX_DIFF_LINES || text.len() > MAX_DIFF_LINES {
        return None;
    }
    let old = |at: usize| bare(base[at].as_ref());
    let new = |at: usize| bare(text[at].as_ref());
    let (mut from, mut base_end, mut end) = (0, base.len(), text.len());
    while from < base_end && from < end && old(from) == new(from) {
        from += 1;
    }
    while base_end > from && end > from && old(base_end - 1) == new(end - 1) {
        base_end -= 1;
        end -= 1;
    }
    let whole = LineHunk {
        base: from..base_end,
        lines: from..end,
    };
    if whole.base.is_empty() || whole.lines.is_empty() {
        let same = whole.base.is_empty() && whole.lines.is_empty();
        return Some(LineDiff {
            hunks: if same { Vec::new() } else { vec![whole] },
            exact: true,
        });
    }

    // Only lines both versions have can match, so the rest need no search.
    // That keeps a file rewritten from top to bottom cheap.
    let mut ids: HashMap<&str, (usize, bool)> = HashMap::new();
    for at in whole.base.clone() {
        let next = ids.len();
        ids.entry(old(at)).or_insert((next, false));
    }
    let mut new_side: Vec<(usize, usize)> = Vec::new();
    for at in whole.lines.clone() {
        if let Some((id, shared)) = ids.get_mut(new(at)) {
            *shared = true;
            new_side.push((*id, at));
        }
    }
    let old_side: Vec<(usize, usize)> = whole
        .base
        .clone()
        .filter_map(|at| match ids.get(old(at)) {
            Some((id, true)) => Some((*id, at)),
            _ => None,
        })
        .collect();
    let Some(pairs) = match_pairs(&old_side, &new_side) else {
        return Some(LineDiff {
            hunks: vec![whole],
            exact: false,
        });
    };

    let mut hunks = Vec::new();
    let (mut base_next, mut next) = (from, from);
    let end_pair = (base_end, end);
    for (base_to, to) in pairs.into_iter().chain([end_pair]) {
        if base_to > base_next || to > next {
            hunks.push(LineHunk {
                base: base_next..base_to,
                lines: next..to,
            });
        }
        (base_next, next) = (base_to + 1, to + 1);
    }
    Some(LineDiff { hunks, exact: true })
}

/// Myers' greedy search over `(line id, line)`: the lines that match, in order.
/// `None` past [`MAX_DIFF_EDITS`].
fn match_pairs(a: &[(usize, usize)], b: &[(usize, usize)]) -> Option<Vec<(usize, usize)>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let limit = (n + m).min(MAX_DIFF_EDITS as isize);
    if (n - m).abs() > limit {
        return None;
    }
    let offset = limit + 1;
    let at = |k: isize| (offset + k) as usize;
    let mut reach = vec![0isize; (2 * limit + 3) as usize];
    let goes_down = |reach: &[isize], shift: isize, d: isize, k: isize| {
        k == -d || (k != d && reach[(shift + k - 1) as usize] < reach[(shift + k + 1) as usize])
    };
    // Row `d` holds diagonals `-d - 1 ..= d + 1` as they were before step `d`.
    let mut trail: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'search: for d in 0..=limit {
        trail.push(reach[at(-d - 1)..=at(d + 1)].to_vec());
        for k in (-d..=d).step_by(2) {
            let mut x = if goes_down(&reach, offset, d, k) {
                reach[at(k + 1)]
            } else {
                reach[at(k - 1)] + 1
            };
            while x < n && x - k < m && a[x as usize].0 == b[(x - k) as usize].0 {
                x += 1;
            }
            reach[at(k)] = x;
            if x >= n && x - k >= m {
                found = Some(d);
                break 'search;
            }
        }
    }
    let mut pairs = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..=found?).rev() {
        let before = &trail[d as usize];
        let k = x - y;
        let (from, start) = if d == 0 {
            ((0, 0), 0)
        } else if goes_down(before, d + 1, d, k) {
            let from_x = before[(d + 1 + k + 1) as usize];
            ((from_x, from_x - (k + 1)), from_x)
        } else {
            let from_x = before[(d + 1 + k - 1) as usize];
            ((from_x, from_x - (k - 1)), from_x + 1)
        };
        while x > start {
            x -= 1;
            y -= 1;
            pairs.push((a[x as usize].1, b[y as usize].1));
        }
        (x, y) = from;
    }
    pairs.reverse();
    Some(pairs)
}

// --------------------------------------------------------------------- changes

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// For `Deleted`, `lines` is empty: the lines were before `lines.start`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeMark {
    pub kind: ChangeKind,
    pub lines: Range<usize>,
    pub base: Range<usize>,
}

/// Marks, and whether the two versions could be lined up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marks<T> {
    pub marks: Vec<T>,
    pub exact: bool,
}

/// Lines without the empty one that follows a final line break.
pub fn body_length(lines: &[impl AsRef<str>]) -> usize {
    match lines.last() {
        Some(last) if last.as_ref().is_empty() => lines.len() - 1,
        _ => lines.len(),
    }
}

/// What changed from `base`, or `None` when a side is too long to compare.
pub fn change_marks(
    base: &[impl AsRef<str>],
    text: &[impl AsRef<str>],
) -> Option<Marks<ChangeMark>> {
    // Nothing before is not one empty line before: every line is then added,
    // none modified.
    let diff = if body_length(base) == 0 {
        diff_lines(&base[..0], &text[..body_length(text)])?
    } else {
        diff_lines(base, text)?
    };
    let marks = diff
        .hunks
        .into_iter()
        .map(|hunk| ChangeMark {
            kind: if hunk.base.is_empty() {
                ChangeKind::Added
            } else if hunk.lines.is_empty() {
                ChangeKind::Deleted
            } else {
                ChangeKind::Modified
            },
            lines: hunk.lines,
            base: hunk.base,
        })
        .collect();
    Some(Marks {
        marks,
        exact: diff.exact,
    })
}

/// The line a mark is drawn on: a deletion at the very end has none of its own.
fn drawn_line(mark: &ChangeMark, line_count: usize) -> usize {
    mark.lines.start.min(line_count.saturating_sub(1))
}

/// The mark that is drawn on `line`, by index.
pub fn change_at(marks: &[ChangeMark], line: usize, line_count: usize) -> Option<usize> {
    let from = marks.partition_point(|mark| mark.lines.end < line);
    marks[from..]
        .iter()
        .take(3)
        .position(|mark| mark.lines.contains(&line) || drawn_line(mark, line_count) == line)
        .map(|at| from + at)
}

/// The next or previous mark from `line`, wrapping; `None` with no marks.
pub fn step_change(
    marks: &[ChangeMark],
    line: usize,
    forward: bool,
    line_count: usize,
) -> Option<usize> {
    let last = marks.len().checked_sub(1)?;
    let at = |mark: &ChangeMark| drawn_line(mark, line_count);
    Some(if forward {
        marks.iter().position(|mark| at(mark) > line).unwrap_or(0)
    } else {
        marks
            .iter()
            .rposition(|mark| at(mark) < line)
            .unwrap_or(last)
    })
}

fn line_range(lines: &Range<usize>) -> String {
    if lines.len() == 1 {
        format!("line {}", lines.start + 1)
    } else {
        format!("lines {} to {}", lines.start + 1, lines.end)
    }
}

/// "Changed lines 3 to 5", which is also what a screen reader says.
pub fn describe_change(mark: &ChangeMark) -> String {
    match mark.kind {
        ChangeKind::Added => format!("Added {}", line_range(&mark.lines)),
        ChangeKind::Modified => format!("Changed {}", line_range(&mark.lines)),
        ChangeKind::Deleted => {
            let count = mark.base.len();
            let lines = if count == 1 { "line" } else { "lines" };
            if mark.lines.start == 0 {
                format!("{count} {lines} deleted at the start")
            } else {
                format!("{count} {lines} deleted after line {}", mark.lines.start)
            }
        }
    }
}

/// Earlier lines shown for one mark before the rest are only counted.
pub const MAX_PREVIOUS_LINES: usize = 12;

/// The first lines a change replaced, and how many more there were.
pub fn previous_lines<'a>(base: &'a [impl AsRef<str>], mark: &ChangeMark) -> (Vec<&'a str>, usize) {
    let end = mark.base.end.min(base.len());
    let start = mark.base.start.min(end);
    let shown = end.min(start + MAX_PREVIOUS_LINES);
    let lines = base[start..shown].iter().map(|line| bare(line.as_ref()));
    (lines.collect(), end - shown)
}

// ----------------------------------------------------------------------- blame

/// Who last changed one line of a committed version.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlameLine {
    /// All zeros for a line Git has not seen in a commit.
    pub commit: String,
    pub author: String,
    /// Author time in seconds; 0 or less when unknown.
    pub timestamp: i64,
    pub content: String,
    /// The commit and path this line's commit started from, unless it added
    /// the file.
    pub previous: Option<(String, String)>,
}

impl BlameLine {
    fn is_committed(&self) -> bool {
        self.commit.bytes().any(|byte| byte != b'0')
    }
}

/// Consecutive lines last changed by one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameRun {
    pub lines: Range<usize>,
    /// Index of the commit's first line here in the blame; `None` for lines no
    /// commit has yet.
    pub source: Option<usize>,
}

/// Blame for the text on screen. Blame describes a committed version; a line
/// that version lacks was written since, so it belongs to no commit yet. Lines
/// that cannot be lined up get no run: no claim is made about them.
pub fn blame_runs(blame: &[BlameLine], text: &[impl AsRef<str>]) -> Option<Marks<BlameRun>> {
    let count = body_length(text);
    let contents: Vec<&str> = blame.iter().map(|line| line.content.as_str()).collect();
    let diff = diff_lines(&contents, &text[..count])?;
    let mut runs: Vec<BlameRun> = Vec::new();
    let mut add = |lines: Range<usize>, source: Option<usize>| {
        let commit = |source: Option<usize>| source.map(|at| blame[at].commit.as_str());
        match runs.last_mut() {
            Some(last)
                if last.lines.end == lines.start && commit(last.source) == commit(source) =>
            {
                last.lines.end = lines.end;
            }
            _ => runs.push(BlameRun { lines, source }),
        }
    };
    let (mut at, mut base) = (0, 0);
    let end = LineHunk {
        base: blame.len()..blame.len(),
        lines: count..count,
    };
    for hunk in diff.hunks.iter().chain([&end]) {
        while at < hunk.lines.start {
            let line = blame.get(base).filter(|line| line.is_committed());
            add(at..at + 1, line.map(|_| base));
            at += 1;
            base += 1;
        }
        if !hunk.lines.is_empty() && diff.exact {
            add(hunk.lines.clone(), None);
        }
        (at, base) = (hunk.lines.end, hunk.base.end);
    }
    Some(Marks {
        marks: runs,
        exact: diff.exact,
    })
}

/// The run `line` is in, by index.
pub fn run_at(runs: &[BlameRun], line: usize) -> Option<usize> {
    let at = runs.partition_point(|run| run.lines.end <= line);
    runs.get(at).filter(|run| run.lines.contains(&line))?;
    Some(at)
}

const DAY: i64 = 86_400;

/// How long ago a line was changed; the app's blame page uses the same bands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgeBand {
    /// Within 7 days.
    Fresh,
    /// Within 30 days.
    Recent,
    /// Within 90 days.
    Settled,
    Old,
}

/// `None` without a usable date: an undated line is not old, and one dated in
/// the future is not fresh.
pub fn age_band(timestamp: i64, now: i64) -> Option<AgeBand> {
    if timestamp <= 0 || timestamp > now {
        return None;
    }
    let age = now - timestamp;
    Some(if age <= 7 * DAY {
        AgeBand::Fresh
    } else if age <= 30 * DAY {
        AgeBand::Recent
    } else if age <= 90 * DAY {
        AgeBand::Settled
    } else {
        AgeBand::Old
    })
}

impl AgeBand {
    /// Newer is wider, so age does not rest on colour alone.
    pub fn strip_width(self) -> u8 {
        match self {
            Self::Fresh => 6,
            Self::Recent => 5,
            Self::Settled => 4,
            Self::Old => 3,
        }
    }
}

/// "3 d", "5 mo", "2 y": short enough to stand beside a line.
pub fn short_age(timestamp: i64, now: i64) -> String {
    if timestamp <= 0 {
        return "no date".to_string();
    }
    let minutes = (now - timestamp).div_euclid(60);
    let (hours, days) = (minutes / 60, minutes / (60 * 24));
    match minutes {
        ..1 => "now".to_string(),
        1..60 => format!("{minutes} min"),
        _ if hours < 24 => format!("{hours} h"),
        _ if days < 30 => format!("{days} d"),
        _ if days < 365 => format!("{} mo", days / 30),
        _ => format!("{} y", days / 365),
    }
}

/// "2026-12-25 14:03 UTC". This crate has no time zones, so it names the one
/// it uses.
pub fn date_time(timestamp: i64) -> String {
    if timestamp <= 0 {
        return "unknown date".to_string();
    }
    let minutes = timestamp.rem_euclid(DAY) / 60;
    // Days since 0000-03-01, so a leap day ends its year (Hinnant's algorithm).
    let days = timestamp.div_euclid(DAY) + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let (month, turn) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    format!(
        "{:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        era * 400 + year + turn,
        minutes / 60,
        minutes % 60
    )
}

pub fn describe_run(run: &BlameRun, blame: &[BlameLine], now: i64) -> String {
    let place = line_range(&run.lines);
    match run.source.and_then(|at| blame.get(at)) {
        Some(line) => format!(
            "{}, {}, {place}",
            line.author,
            short_age(line.timestamp, now)
        ),
        None => format!("Not committed yet, {place}"),
    }
}

// ------------------------------------------------------------ language findings

/// How bad a language finding is, mildest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Style,
    Warning,
    Error,
}

impl Severity {
    pub fn of(finding: &GuardFinding) -> Self {
        match finding.severity.as_str() {
            "error" => Self::Error,
            "warning" => Self::Warning,
            _ => Self::Style,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::Warning => "Warning",
            Self::Style => "Style",
        }
    }
}

/// The worst severity on each line.
pub fn guard_lines(findings: &[GuardFinding]) -> BTreeMap<usize, Severity> {
    let mut lines = BTreeMap::new();
    for finding in findings {
        let severity = Severity::of(finding);
        lines
            .entry(finding.line.saturating_sub(1))
            .and_modify(|worst: &mut Severity| *worst = severity.max(*worst))
            .or_insert(severity);
    }
    lines
}

/// "2 errors, 1 warning", worst first.
pub fn guard_summary(findings: &[GuardFinding]) -> String {
    let names = [
        (Severity::Error, "error"),
        (Severity::Warning, "warning"),
        (Severity::Style, "style note"),
    ];
    let mut parts = Vec::new();
    for (severity, name) in names {
        match findings
            .iter()
            .filter(|finding| Severity::of(finding) == severity)
            .count()
        {
            0 => {}
            1 => parts.push(format!("1 {name}")),
            count => parts.push(format!("{count} {name}s")),
        }
    }
    parts.join(", ")
}

// -------------------------------------------------------------- whole-file view

/// Places told apart down the overview.
const BUCKETS: usize = 160;
/// The smallest mark that still shows, as a part of the height.
const MIN_TICK: f32 = 0.009;

/// One mark in the overview; `top` and `height` are parts of its height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tick<K> {
    pub top: f32,
    pub height: f32,
    pub kind: K,
}

/// The changes down the whole file. Where additions and deletions share a
/// place it is shown as modified: calling it one or the other would be wrong.
pub fn change_ticks(marks: &[ChangeMark], line_count: usize) -> Vec<Tick<ChangeKind>> {
    if line_count == 0 {
        return Vec::new();
    }
    let step = line_count.div_ceil(BUCKETS);
    let mut buckets: Vec<Option<ChangeKind>> = vec![None; line_count.div_ceil(step)];
    for mark in marks {
        let from = drawn_line(mark, line_count);
        let last = mark.lines.end.clamp(from + 1, line_count) - 1;
        for bucket in &mut buckets[from / step..=last / step] {
            *bucket = Some(match *bucket {
                Some(kind) if kind != mark.kind => ChangeKind::Modified,
                _ => mark.kind,
            });
        }
    }
    let total = line_count as f32;
    buckets
        .into_iter()
        .enumerate()
        .filter_map(|(at, kind)| {
            let start = at * step;
            let end = (start + step).min(line_count);
            Some(Tick {
                top: start as f32 / total,
                height: ((end - start) as f32 / total).max(MIN_TICK),
                kind: kind?,
            })
        })
        .collect()
}

/// The findings down the whole file, the worst winning where they share a place.
pub fn problem_ticks(lines: &BTreeMap<usize, Severity>, line_count: usize) -> Vec<Tick<Severity>> {
    if line_count == 0 {
        return Vec::new();
    }
    let step = line_count.div_ceil(BUCKETS);
    let mut worst: BTreeMap<usize, Severity> = BTreeMap::new();
    for (&line, &severity) in lines {
        let bucket = worst.entry(line.min(line_count - 1) / step);
        let kept = bucket.or_insert(severity);
        *kept = severity.max(*kept);
    }
    worst
        .into_iter()
        .map(|(bucket, kind)| Tick {
            top: (bucket * step) as f32 / line_count as f32,
            height: MIN_TICK,
            kind,
        })
        .collect()
}

/// The part in view as `(top, height)`, or `None` when all of it is.
pub fn viewport_band(top_row: f32, rows_in_view: f32, rows: usize) -> Option<(f32, f32)> {
    let total = rows as f32;
    if rows == 0 || rows_in_view <= 0. || rows_in_view >= total {
        return None;
    }
    let height = (rows_in_view / total).max(0.02);
    Some(((top_row / total).clamp(0., 1. - height), height))
}

/// The top row that puts the place at `ratio` in the middle of the view.
/// Aiming at the last mark has to show it, which putting it on top would not.
pub fn row_for_ratio(ratio: f32, rows_in_view: f32, rows: usize) -> f32 {
    let total = rows as f32;
    (ratio.clamp(0., 1.) * total - rows_in_view / 2.).clamp(0., (total - rows_in_view).max(0.))
}

// ------------------------------------------------------------- between versions

/// How far around a line its twin in the other version is looked for.
const NEAR_LINES: usize = 400;

/// The line of `to` a reader at `line` of `from` should land on: the nearest
/// with the same text, tried for the line itself and then for those just below
/// it, so a blank or changed top line does not lose the place.
pub fn nearest_line(from: &[impl AsRef<str>], to: &[impl AsRef<str>], line: usize) -> usize {
    for (ahead, text) in from.iter().skip(line).take(8).enumerate() {
        let text = text.as_ref().trim();
        // A brace or an empty line is everywhere and says nothing about place.
        if text.len() < 4 {
            continue;
        }
        let here = line + ahead;
        let twin = (0..=NEAR_LINES)
            .flat_map(|away| [here.checked_sub(away), Some(here + away)])
            .flatten()
            .find(|&at| {
                to.get(at)
                    .is_some_and(|other| other.as_ref().trim() == text)
            });
        if let Some(at) = twin {
            return at.saturating_sub(ahead);
        }
    }
    line.min(to.len().saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<&str> {
        text.split('\n').collect()
    }

    fn marks_of(base: &str, text: &str) -> Vec<ChangeMark> {
        change_marks(&split(base), &split(text))
            .expect("within the limit")
            .marks
    }

    fn kinds(marks: &[ChangeMark]) -> Vec<(ChangeKind, Range<usize>)> {
        marks.iter().map(|m| (m.kind, m.lines.clone())).collect()
    }

    /// Rebuilds the text from the base and the hunks, which is what makes a
    /// diff right.
    fn replay<'a>(base: &[&'a str], text: &[&'a str], diff: &LineDiff) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut at = 0;
        for hunk in &diff.hunks {
            assert!(hunk.base.start >= at);
            out.extend(&base[at..hunk.base.start]);
            assert_eq!(out.len(), hunk.lines.start);
            out.extend(&text[hunk.lines.clone()]);
            at = hunk.base.end;
        }
        out.extend(&base[at..]);
        out
    }

    /// The longest common subsequence by the slow, obvious method.
    fn common(a: &[&str], b: &[&str]) -> usize {
        let mut row = vec![0; b.len() + 1];
        for line in a {
            let mut next = vec![0];
            for (j, other) in b.iter().enumerate() {
                next.push(if line == other {
                    row[j] + 1
                } else {
                    row[j + 1].max(next[j])
                });
            }
            row = next;
        }
        row[b.len()]
    }

    #[test]
    fn a_diff_finds_an_addition_a_change_and_a_deletion() {
        let diff = diff_lines(
            &["a", "b", "c", "d", "e", "f"],
            &["a", "new", "b", "C", "d", "f"],
        )
        .expect("diff");
        let hunk = |base, lines| LineHunk { base, lines };
        assert!(diff.exact);
        assert_eq!(
            diff.hunks,
            [hunk(1..1, 1..2), hunk(2..3, 3..4), hunk(4..5, 5..5)]
        );
    }

    #[test]
    fn a_line_ending_is_not_a_change() {
        let same = diff_lines(&["a\r", "b\r", ""], &["a", "b", ""]).expect("diff");
        assert_eq!(same.hunks, []);
        let one = diff_lines(&["a\r", "x\r", "b\r"], &["a", "y", "b"]).expect("diff");
        assert_eq!(one.hunks.len(), 1);
    }

    #[test]
    fn a_diff_is_right_and_minimal_on_random_edits() {
        let mut seed = 7u64;
        let mut random = |below: u64| {
            seed = (seed * 1_103_515_245 + 12_345) % 2_147_483_648;
            (seed >> 8) % below
        };
        for _ in 0..2_000 {
            let mut lines = || -> Vec<&str> {
                let count = random(14);
                (0..count)
                    .map(|_| ["a", "b", "c", "d", "e"][random(5) as usize])
                    .collect()
            };
            let (base, text) = (lines(), lines());
            let diff = diff_lines(&base, &text).expect("diff");
            assert!(diff.exact);
            assert_eq!(replay(&base, &text, &diff), text);
            let gone: usize = diff.hunks.iter().map(|hunk| hunk.base.len()).sum();
            assert_eq!(base.len() - gone, common(&base, &text), "{base:?} {text:?}");
        }
    }

    #[test]
    fn a_diff_says_when_it_gave_up() {
        let long = vec!["a"; MAX_DIFF_LINES + 1];
        assert_eq!(diff_lines(&long, &["a"]), None);
        assert_eq!(diff_lines(&["a"], &long), None);

        let count = MAX_DIFF_EDITS * 2;
        let middle: Vec<String> = (0..count).map(|i| i.to_string()).collect();
        let around = |middle: Vec<String>| {
            let mut all = vec!["top".to_string()];
            all.extend(middle);
            all.push("end".to_string());
            all
        };
        let reversed = middle.iter().rev().cloned().collect();
        let diff = diff_lines(&around(middle), &around(reversed)).expect("diff");
        assert!(!diff.exact);
        assert_eq!(diff.hunks.len(), 1);
        assert_eq!(diff.hunks[0].lines, 1..count + 1);
    }

    #[test]
    fn a_long_file_with_every_other_line_rewritten_lines_up() {
        let base: Vec<String> = (0..20_000).map(|i| format!("line {i}")).collect();
        let text: Vec<String> = base
            .iter()
            .enumerate()
            .map(|(i, line)| match i % 2 {
                0 => line.clone(),
                _ => format!("{line} edited"),
            })
            .collect();
        let diff = diff_lines(&base, &text).expect("diff");
        assert!(diff.exact);
        assert_eq!(diff.hunks.len(), 10_000);
    }

    #[test]
    fn marks_name_each_kind() {
        use ChangeKind::{Added, Deleted, Modified};
        assert_eq!(
            kinds(&marks_of("a\nb\nc\nd\n", "a\nnew\nb\nC\n")),
            [(Added, 1..2), (Modified, 3..4)]
        );
        assert_eq!(
            marks_of("a\nb\nc\n", "a\nc\n"),
            [ChangeMark {
                kind: Deleted,
                lines: 1..1,
                base: 1..2
            }]
        );
        // Not the empty end after a last line break, and nothing for nothing.
        assert_eq!(kinds(&marks_of("", "a\nb\n")), [(Added, 0..2)]);
        assert_eq!(marks_of("", ""), []);
    }

    #[test]
    fn a_mark_says_what_it_is() {
        let say = |base: &str, text: &str| describe_change(&marks_of(base, text)[0]);
        assert_eq!(say("b", "a\nb"), "Added line 1");
        assert_eq!(
            say("1\n2\nx\ny\nz\n3", "1\n2\na\nb\nc\n3"),
            "Changed lines 3 to 5"
        );
        assert_eq!(say("1\n2\n3\n4", "1\n2"), "2 lines deleted after line 2");
        assert_eq!(say("1\n2", "2"), "1 line deleted at the start");
    }

    #[test]
    fn earlier_lines_are_bounded_and_the_rest_counted() {
        let base: Vec<String> = (0..40).map(|i| format!("{i}\r")).collect();
        let mark = ChangeMark {
            kind: ChangeKind::Modified,
            lines: 0..1,
            base: 2..40,
        };
        let (lines, more) = previous_lines(&base, &mark);
        assert_eq!((lines.len(), lines[0]), (MAX_PREVIOUS_LINES, "2"));
        assert_eq!(more, 38 - MAX_PREVIOUS_LINES);
    }

    #[test]
    fn changes_are_stepped_through_and_found_by_line() {
        // The last mark is a deletion past the last line, drawn on it.
        let marks = marks_of("a\nb\nc\nd\ne", "A\nb\nc\nd");
        assert_eq!(marks.len(), 2);
        let step = |line, forward| step_change(&marks, line, forward, 4);
        assert_eq!(step(0, true), Some(1));
        assert_eq!(step(3, true), Some(0));
        assert_eq!(step(3, false), Some(0));
        assert_eq!(step(0, false), Some(1));
        assert_eq!(step_change(&[], 0, true, 4), None);
        let at: Vec<_> = (0..4).map(|line| change_at(&marks, line, 4)).collect();
        assert_eq!(at, [Some(0), None, None, Some(1)]);
    }

    fn blamed(commit: &str, content: &str) -> BlameLine {
        BlameLine {
            commit: commit.to_string(),
            author: commit.to_uppercase(),
            timestamp: 1,
            content: content.to_string(),
            previous: None,
        }
    }

    #[test]
    fn blame_moves_with_its_lines_and_claims_nothing_new() {
        let blame = [
            blamed("a", "one"),
            blamed("a", "two"),
            blamed("b", "three"),
            blamed("a", "four"),
        ];
        let shape = |text: &str| -> Vec<(Range<usize>, Option<&str>)> {
            blame_runs(&blame, &split(text))
                .expect("runs")
                .marks
                .into_iter()
                .map(|run| (run.lines, run.source.map(|at| blame[at].commit.as_str())))
                .collect()
        };
        assert_eq!(
            shape("one\ntwo\nthree\nfour\n"),
            [(0..2, Some("a")), (2..3, Some("b")), (3..4, Some("a"))]
        );
        assert_eq!(
            shape("new\none\ntwo\nTHREE\nfour\n"),
            [
                (0..1, None),
                (1..3, Some("a")),
                (3..4, None),
                (4..5, Some("a"))
            ]
        );
        assert_eq!(shape("one\nfour"), [(0..2, Some("a"))]);

        let runs = blame_runs(&blame, &split("x\none")).expect("runs").marks;
        assert_eq!(
            describe_run(&runs[0], &blame, 9),
            "Not committed yet, line 1"
        );
        assert_eq!(describe_run(&runs[1], &blame, 200), "A, 3 min, line 2");
        assert_eq!([run_at(&runs, 1), run_at(&runs, 2)], [Some(1), None]);
    }

    #[test]
    fn gits_own_uncommitted_lines_have_no_commit() {
        let blame = [blamed(&"0".repeat(40), "one"), blamed("a", "two")];
        let runs = blame_runs(&blame, &["one", "two"]).expect("runs").marks;
        assert_eq!(runs[0].source, None);
        assert_eq!(runs[1].source, Some(1));
    }

    #[test]
    fn lines_that_do_not_line_up_get_no_blame() {
        let mut blame = vec![blamed("b", "top")];
        blame.extend((0..3_000).map(|i| blamed("a", &i.to_string())));
        let mut text = vec!["top".to_string()];
        text.extend((0..3_000).rev().map(|i: i32| i.to_string()));
        let found = blame_runs(&blame, &text).expect("runs");
        assert!(!found.exact);
        assert_eq!(found.marks.len(), 1);
        assert_eq!(found.marks[0].lines, 0..1);
    }

    #[test]
    fn age_is_a_band_and_a_width() {
        let now = 400 * DAY;
        let width = |days: i64| age_band(now - days * DAY, now).map(AgeBand::strip_width);
        assert_eq!(
            [width(1), width(20), width(60), width(300)],
            [Some(6), Some(5), Some(4), Some(3)]
        );
        assert_eq!([width(-1), width(400)], [None, None]);
        let now = 1_000_000_000;
        let ages = [10, 300, 10_800, 180_000, 5_400_000, 34_000_000];
        assert_eq!(
            ages.map(|ago| short_age(now - ago, now)),
            ["now", "5 min", "3 h", "2 d", "2 mo", "1 y"]
        );
        assert_eq!(short_age(0, now), "no date");
        assert_eq!(short_age(now + 500, now), "now");
    }

    #[test]
    fn dates_are_right_around_leap_days() {
        for (at, date) in [
            (1, "1970-01-01 00:00 UTC"),
            (951_782_400, "2000-02-29 00:00 UTC"),
            (951_868_800, "2000-03-01 00:00 UTC"),
            (1_735_689_599, "2024-12-31 23:59 UTC"),
            (1_798_207_380, "2026-12-25 14:03 UTC"),
            (0, "unknown date"),
        ] {
            assert_eq!(date_time(at), date);
        }
    }

    #[test]
    fn the_worst_finding_of_a_line_wins() {
        let finding = |line: usize, severity: &str| GuardFinding {
            rule: String::new(),
            severity: severity.to_string(),
            message: String::new(),
            line,
            start: 0,
            end: 0,
            fix: None,
        };
        let found = [
            finding(1, "error"),
            finding(1, "style"),
            finding(4, "style"),
            finding(4, "warning"),
            finding(9, "error"),
        ];
        let lines = guard_lines(&found);
        assert_eq!(lines.get(&0), Some(&Severity::Error));
        assert_eq!(lines.get(&3), Some(&Severity::Warning));
        assert_eq!(guard_summary(&found), "2 errors, 1 warning, 2 style notes");
        assert_eq!(guard_summary(&[]), "");

        let ticks = problem_ticks(&lines, 320);
        // Two lines share a place in 320 lines.
        assert_eq!(ticks.len(), 3);
        assert_eq!((ticks[0].top, ticks[0].kind), (0., Severity::Error));
        assert_eq!(problem_ticks(&lines, 1).len(), 1, "all on one line");
        assert_eq!(problem_ticks(&lines, 0), []);
    }

    #[test]
    fn the_overview_covers_the_file_once() {
        let marks = marks_of("a\nb\nc\nd\ne", "a\nnew\nB\nc\nd");
        let ticks = change_ticks(&marks, 5);
        let seen: Vec<_> = ticks.iter().map(|tick| (tick.top, tick.kind)).collect();
        assert_eq!(
            seen,
            [
                (0.2, ChangeKind::Modified),
                (0.4, ChangeKind::Modified),
                (0.8, ChangeKind::Deleted)
            ]
        );
        // An addition and a deletion in one place are a rewrite.
        let near = |kind, lines| ChangeMark {
            kind,
            lines,
            base: 0..1,
        };
        let marks = [
            near(ChangeKind::Added, 0..1),
            near(ChangeKind::Deleted, 5..5),
        ];
        let ticks = change_ticks(&marks, 16_000);
        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks[0].kind, ChangeKind::Modified);
        assert_eq!(change_ticks(&marks, 0), []);
    }

    #[test]
    fn the_overview_shows_and_finds_the_view() {
        assert_eq!(viewport_band(0., 50., 40), None);
        assert_eq!(viewport_band(50., 50., 200), Some((0.25, 0.25)));
        assert_eq!(row_for_ratio(0.5, 20., 200), 90.);
        assert_eq!(row_for_ratio(1., 20., 200), 180.);
        assert_eq!(row_for_ratio(-3., 20., 200), 0.);
        assert_eq!(row_for_ratio(1., 20., 5), 0.);
    }

    #[test]
    fn a_reader_keeps_the_place_between_versions() {
        let from = ["fn one() {", "}", "", "fn two() {", "    body", "}"];
        let to = ["// new", "// new", "fn one() {", "}", "", "fn two() {"];
        assert_eq!(nearest_line(&from, &to, 0), 2);
        // The blank line itself says nothing; the one after it does.
        assert_eq!(nearest_line(&from, &to, 2), 4);
        assert_eq!(nearest_line(&["gone entirely"], &to, 0), 0);
        assert_eq!(nearest_line(&from, &["short"], 5), 0);
        assert_eq!(nearest_line(&from, &[] as &[&str], 5), 0);
    }
}

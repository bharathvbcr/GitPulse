// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How old the lines of a file are. Ported from
//! `src/lib/metrics/blameTimeline.ts`, with days in UTC and times in seconds.

use std::collections::{HashMap, HashSet};

use waylode_gpui_views::kit::format::{civil_from_days, days_from_civil};

use crate::wire::BlameLine;

const DAY: i64 = 86_400;
pub const MAX_PERIODS: usize = 48;
pub const MAX_TICKS: usize = 160;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AgeBand {
    Fresh,
    Recent,
    Settled,
    Old,
}

impl AgeBand {
    pub const ALL: [Self; 4] = [Self::Fresh, Self::Recent, Self::Settled, Self::Old];

    pub fn label(self) -> &'static str {
        match self {
            Self::Fresh => "< 7d",
            Self::Recent => "< 30d",
            Self::Settled => "< 90d",
            Self::Old => "Older",
        }
    }

    pub fn of_seconds(age: i64) -> Self {
        match age {
            ..=604_800 => Self::Fresh,
            604_801..=2_592_000 => Self::Recent,
            2_592_001..=7_776_000 => Self::Settled,
            _ => Self::Old,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Extra {
    Uncommitted,
    Future,
    Undated,
}

impl Extra {
    const ALL: [Self; 3] = [Self::Uncommitted, Self::Future, Self::Undated];

    pub fn label(self) -> &'static str {
        match self {
            Self::Uncommitted => "Uncommitted",
            Self::Future => "Future-dated",
            Self::Undated => "Undated",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Uncommitted => {
                "Worktree-only lines. They have no commit, so no commit date to place on the axis."
            }
            Self::Future => {
                "Lines whose author date is later than now, which a skewed clock can produce. Counted here rather than placed in a period that has not happened."
            }
            Self::Undated => {
                "Committed lines whose author timestamp is missing or unusable, so their age is unknown."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Granularity {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl Granularity {
    const ALL: [Self; 5] = [
        Self::Day,
        Self::Week,
        Self::Month,
        Self::Quarter,
        Self::Year,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Day => "daily",
            Self::Week => "weekly",
            Self::Month => "monthly",
            Self::Quarter => "quarterly",
            Self::Year => "yearly",
        }
    }

    /// The start of the period `steps` after the one `at` is in.
    fn start(self, at: i64, steps: i64) -> i64 {
        let days = at.div_euclid(DAY);
        let (year, month, _) = civil_from_days(days);
        let month = i64::from(month) - 1;
        let of_month = |months: i64| {
            days_from_civil(months.div_euclid(12), months.rem_euclid(12) as u32 + 1, 1)
        };
        DAY * match self {
            Self::Day => days + steps,
            // 1970-01-01 was a Thursday; weeks start on Monday.
            Self::Week => days - (days + 3).rem_euclid(7) + 7 * steps,
            Self::Month => of_month(year * 12 + month + steps),
            Self::Quarter => of_month(year * 12 + month - month % 3 + 3 * steps),
            Self::Year => of_month((year + steps) * 12),
        }
    }

    fn name(self, start: i64) -> String {
        let (year, month, day) = civil_from_days(start.div_euclid(DAY));
        let name = MONTHS[month as usize - 1];
        match self {
            Self::Day => format!("{day} {name} {year}"),
            Self::Week => format!("Week of {day} {name} {year}"),
            Self::Month => format!("{name} {year}"),
            Self::Quarter => format!("Q{} {year}", (month - 1) / 3 + 1),
            Self::Year => year.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Period {
    pub label: String,
    pub start: i64,
    pub end: i64,
    pub lines: usize,
    pub percent: f64,
    pub commits: usize,
    pub authors: usize,
    pub band: AgeBand,
    /// Also holds everything older than the axis.
    pub folded_older: bool,
}

impl Period {
    pub fn describe(&self) -> String {
        if self.lines == 0 {
            return format!("{}: no lines", self.label);
        }
        let plural =
            |count: usize, one: &str| format!("{count} {one}{}", if count == 1 { "" } else { "s" });
        let older = if self.folded_older { " or earlier" } else { "" };
        format!(
            "{}{older}: {} of the file, {} from {}",
            self.label,
            format_share(self.percent),
            plural(self.lines, "line"),
            plural(self.commits, "commit"),
        )
    }
}

/// What a person picked to see only some of the lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Selection {
    /// The start of a period.
    Period(i64),
    Extra(Extra),
    Band(AgeBand),
}

#[derive(Clone, Debug)]
pub struct Timeline {
    pub granularity: Granularity,
    pub periods: Vec<Period>,
    pub extras: Vec<(Extra, usize, f64)>,
    pub bands: [(AgeBand, usize, f64); 4],
    pub now: i64,
    pub total_lines: usize,
    pub dated_lines: usize,
    pub peak_percent: f64,
    pub commits: usize,
    pub authors: usize,
    pub newest: Option<i64>,
    pub oldest: Option<i64>,
    pub median_age_days: Option<i64>,
}

pub fn is_uncommitted(line: &BlameLine) -> bool {
    !line.commit_id.is_empty() && line.commit_id.bytes().all(|it| it == b'0')
}

/// Why a line has no place on the axis, if it has none.
fn extra_of(line: &BlameLine, now: i64) -> Option<Extra> {
    if is_uncommitted(line) {
        Some(Extra::Uncommitted)
    } else if line.timestamp <= 0 {
        Some(Extra::Undated)
    } else if line.timestamp > now {
        Some(Extra::Future)
    } else {
        None
    }
}

/// `None` when the age cannot be known.
pub fn band_of(line: &BlameLine, now: i64) -> Option<AgeBand> {
    extra_of(line, now)
        .is_none()
        .then(|| AgeBand::of_seconds(now - line.timestamp))
}

fn author_key(line: &BlameLine) -> String {
    let email = line.author_email.trim().to_lowercase();
    if email.is_empty() {
        line.author_name.trim().to_lowercase()
    } else {
        email
    }
}

fn axis(oldest: i64, now: i64) -> (Granularity, Vec<i64>, bool) {
    for step in Granularity::ALL {
        let mut starts = Vec::new();
        let mut at = step.start(oldest, 0);
        while at <= now && starts.len() <= MAX_PERIODS {
            starts.push(at);
            at = step.start(at, 1);
        }
        if starts.len() <= MAX_PERIODS {
            return (step, starts, false);
        }
    }
    let year = Granularity::Year;
    let back = 1 - MAX_PERIODS as i64;
    let starts = (back..=0).map(|it| year.start(now, it)).collect();
    (year, starts, true)
}

pub fn timeline(lines: &[BlameLine], now: i64) -> Timeline {
    let dated = || lines.iter().filter(|it| extra_of(it, now).is_none());
    let mut times: Vec<i64> = dated().map(|it| it.timestamp).collect();
    times.sort_unstable();
    let (granularity, starts, clamped) = match times.first() {
        Some(&oldest) => axis(oldest, now),
        None => (Granularity::Month, Vec::new(), false),
    };
    #[derive(Default)]
    struct Bucket<'a> {
        lines: usize,
        commits: HashSet<&'a str>,
        authors: HashSet<String>,
    }
    let mut buckets: Vec<Bucket> = starts.iter().map(|_| Bucket::default()).collect();
    let mut extras: HashMap<Extra, usize> = HashMap::new();
    let mut bands: HashMap<AgeBand, usize> = HashMap::new();
    let (mut commits, mut authors) = (HashSet::new(), HashSet::new());
    for line in lines {
        let extra = extra_of(line, now);
        if extra != Some(Extra::Uncommitted) {
            commits.insert(line.commit_id.as_str());
            authors.insert(author_key(line));
        }
        if let Some(extra) = extra {
            *extras.entry(extra).or_default() += 1;
            continue;
        }
        *bands
            .entry(AgeBand::of_seconds(now - line.timestamp))
            .or_default() += 1;
        let bucket = &mut buckets[place(&starts, line.timestamp)];
        bucket.lines += 1;
        bucket.commits.insert(&line.commit_id);
        bucket.authors.insert(author_key(line));
    }
    let share = |count: usize| count as f64 * 100. / lines.len().max(1) as f64;
    let periods: Vec<Period> = buckets
        .iter()
        .enumerate()
        .map(|(i, bucket)| {
            let start = starts[i];
            let end = granularity.start(start, 1);
            Period {
                label: granularity.name(start),
                start,
                end,
                lines: bucket.lines,
                percent: share(bucket.lines),
                commits: bucket.commits.len(),
                authors: bucket.authors.len(),
                band: AgeBand::of_seconds(now - end + 1),
                folded_older: i == 0 && clamped && bucket.lines > 0,
            }
        })
        .collect();
    let median = times.get(times.len() / 2);
    Timeline {
        granularity,
        peak_percent: periods.iter().map(|it| it.percent).fold(0., f64::max),
        periods,
        extras: Extra::ALL
            .into_iter()
            .filter_map(|it| extras.get(&it).map(|&count| (it, count, share(count))))
            .collect(),
        bands: AgeBand::ALL.map(|it| {
            let count = bands.get(&it).copied().unwrap_or(0);
            (it, count, share(count))
        }),
        now,
        total_lines: lines.len(),
        dated_lines: times.len(),
        commits: commits.len(),
        authors: authors.len(),
        newest: times.last().copied(),
        oldest: times.first().copied(),
        median_age_days: median.map(|it| ((now - it) / DAY).max(0)),
    }
}

/// The period a time is in. What is older than the axis is in the first.
fn place(starts: &[i64], at: i64) -> usize {
    starts
        .partition_point(|&start| start <= at)
        .saturating_sub(1)
}

impl Timeline {
    pub fn bucket_of(&self, line: &BlameLine) -> Selection {
        if let Some(extra) = extra_of(line, self.now) {
            return Selection::Extra(extra);
        }
        let after = self
            .periods
            .partition_point(|it| it.start <= line.timestamp);
        let period = self.periods.get(after.saturating_sub(1));
        period.map_or(Selection::Extra(Extra::Undated), |it| {
            Selection::Period(it.start)
        })
    }

    pub fn holds(&self, selection: Selection, line: &BlameLine) -> bool {
        match selection {
            Selection::Band(band) => band_of(line, self.now) == Some(band),
            bucket => self.bucket_of(line) == bucket,
        }
    }

    /// `None` for a selection this file has no lines of.
    pub fn label(&self, selection: Selection) -> Option<String> {
        match selection {
            Selection::Band(band) => self
                .bands
                .iter()
                .find(|it| it.0 == band && it.1 > 0)
                .map(|it| format!("lines {}", it.0.label())),
            Selection::Period(start) => {
                let found = self.periods.iter().find(|it| it.start == start);
                found.map(|it| it.label.clone())
            }
            Selection::Extra(extra) => {
                let found = self.extras.iter().find(|it| it.0 == extra);
                found.map(|it| it.0.label().to_string())
            }
        }
    }

    /// "12 lines · 3 commits · 2 authors · median age 10d".
    pub fn summary(&self) -> String {
        use waylode_gpui_views::kit::format::plural;
        let mut parts = vec![
            plural(self.total_lines, "line", "lines"),
            plural(self.commits, "commit", "commits"),
            plural(self.authors, "author", "authors"),
        ];
        parts.extend(self.median_age_days.map(|it| format!("median age {it}d")));
        parts.join(" · ")
    }
}

pub fn format_share(percent: f64) -> String {
    if !percent.is_finite() || percent <= 0. {
        "0%".into()
    } else if percent < 0.1 {
        "<0.1%".into()
    } else if percent < 10. {
        format!("{:.1}%", (percent * 10.).round() / 10.)
    } else {
        format!("{}%", percent.round())
    }
}

pub fn column_height(percent: f64, peak: f64, most: f64) -> f64 {
    if percent > 0. && peak > 0. && most > 0. {
        (percent / peak * most).round().clamp(2_f64.min(most), most)
    } else {
        1.
    }
}

/// What a stretch of lines in the rail is coloured by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Uncommitted,
    Band(AgeBand),
    Undated,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgeTick {
    /// Both are shares of the whole, 0 to 1.
    pub top: f32,
    pub height: f32,
    pub tone: Tone,
    /// How much of the stretch has this tone.
    pub weight: f32,
}

/// The freshest line of each stretch gives the stretch its tone.
pub fn age_ticks(lines: &[BlameLine], now: i64, most: usize) -> Vec<AgeTick> {
    if most == 0 || lines.is_empty() {
        return Vec::new();
    }
    let tone = |line: &BlameLine| match extra_of(line, now) {
        Some(Extra::Uncommitted) => 0,
        None => 1 + AgeBand::of_seconds(now - line.timestamp) as usize,
        Some(_) => 5,
    };
    let (total, step) = (lines.len() as f32, lines.len().div_ceil(most));
    lines
        .chunks(step)
        .enumerate()
        .map(|(i, chunk)| {
            let first = chunk.iter().map(tone).min().unwrap_or(5);
            let count = chunk.iter().filter(|it| tone(it) == first).count();
            AgeTick {
                top: (i * step) as f32 / total,
                height: (chunk.len() as f32 / total).max(0.004),
                tone: match first {
                    0 => Tone::Uncommitted,
                    5 => Tone::Undated,
                    it => Tone::Band(AgeBand::ALL[it - 1]),
                },
                weight: count as f32 / chunk.len() as f32,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: i64, month: u32, day: u32) -> i64 {
        days_from_civil(year, month, day) * DAY + 12 * 3600
    }

    fn now() -> i64 {
        at(2026, 9, 19) + 3 * 3600
    }

    fn block(count: usize, commit: &str, timestamp: i64) -> Vec<BlameLine> {
        let line = BlameLine {
            commit_id: commit.into(),
            author_name: "Ada".into(),
            author_email: "ada@example.com".into(),
            timestamp,
            ..Default::default()
        };
        vec![line; count]
    }

    fn zero() -> String {
        "0".repeat(40)
    }

    #[test]
    fn nothing_makes_an_empty_timeline() {
        let empty = timeline(&[], now());
        assert!(empty.periods.is_empty() && empty.extras.is_empty());
        assert_eq!((empty.total_lines, empty.median_age_days), (0, None));
        assert_eq!(empty.peak_percent, 0.);
    }

    #[test]
    fn periods_extras_and_bands_account_for_the_whole_file() {
        let lines = [
            block(40, "a", at(2026, 9, 16)),
            block(25, "b", at(2026, 9, 1)),
            block(15, "c", at(2025, 1, 5)),
            block(10, &zero(), at(2026, 9, 19)),
            block(6, "d", at(2030, 1, 1)),
            block(4, "e", 0),
        ]
        .concat();
        let found = timeline(&lines, now());
        assert_eq!(found.bands.map(|it| it.1), [40, 25, 0, 15]);
        let extras: Vec<_> = found.extras.iter().map(|it| (it.0, it.1)).collect();
        assert_eq!(
            extras,
            [
                (Extra::Uncommitted, 10),
                (Extra::Future, 6),
                (Extra::Undated, 4)
            ]
        );
        let periods: f64 = found.periods.iter().map(|it| it.percent).sum();
        let extras: f64 = found.extras.iter().map(|it| it.2).sum();
        assert!((periods + extras - 100.).abs() < 1e-9);
        assert_eq!(found.dated_lines, 80);

        // Each bucket takes exactly the lines it counted.
        let count = |it: Selection| lines.iter().filter(|line| found.holds(it, line)).count();
        for period in &found.periods {
            assert_eq!(count(Selection::Period(period.start)), period.lines);
        }
        for (extra, lines, _) in &found.extras {
            assert_eq!(count(Selection::Extra(*extra)), *lines);
        }
        for (band, lines, _) in found.bands {
            assert_eq!(count(Selection::Band(band)), lines);
        }
    }

    #[test]
    fn only_an_all_zero_commit_is_uncommitted() {
        let line = |commit: &str| block(1, commit, at(2026, 9, 19)).remove(0);
        assert!(is_uncommitted(&line(&zero())) && is_uncommitted(&line(&"0".repeat(64))));
        assert!(!is_uncommitted(&line(&format!(
            "0000000{}",
            "c".repeat(33)
        ))));
        assert!(!is_uncommitted(&line("")));
        let found = timeline(&[line(&zero())], now());
        assert_eq!((found.dated_lines, found.commits, found.authors), (0, 0, 0));
        assert!(found.periods.is_empty());
        let odd = timeline(
            &[block(1, "a", -1), block(1, "b", at(2026, 9, 1))].concat(),
            now(),
        );
        assert_eq!(
            (odd.extras[0].0, odd.oldest),
            (Extra::Undated, Some(at(2026, 9, 1)))
        );
    }

    #[test]
    fn the_axis_is_contiguous_and_reaches_now() {
        let lines = [
            block(10, "a", at(2025, 6, 4)),
            block(10, "b", at(2026, 9, 2)),
        ]
        .concat();
        let found = timeline(&lines, now());
        assert_eq!(found.granularity, Granularity::Month);
        assert_eq!(found.periods.len(), 16);
        assert_eq!(
            (
                found.periods[0].label.as_str(),
                found.periods[15].label.as_str()
            ),
            ("Jun 2025", "Sep 2026")
        );
        assert!(found.periods.windows(2).all(|it| it[0].end == it[1].start));
        assert!(found.periods[15].end > now());
        assert_eq!(found.periods.iter().filter(|it| it.lines == 0).count(), 14);
        assert_eq!(
            (found.periods[0].band, found.periods[15].band),
            (AgeBand::Old, AgeBand::Fresh)
        );
        let edge = found.periods[1].start;
        let bucket = |at| found.bucket_of(&block(1, "x", at)[0]);
        assert_eq!(bucket(edge), Selection::Period(edge));
        assert_eq!(bucket(edge - 1), Selection::Period(found.periods[0].start));
    }

    #[test]
    fn a_longer_history_takes_coarser_steps() {
        for (oldest, step) in [
            (at(2026, 9, 17), Granularity::Day),
            (at(2026, 8, 1), Granularity::Week),
            (at(2025, 9, 1), Granularity::Month),
            (at(2019, 1, 1), Granularity::Quarter),
            (at(2000, 1, 1), Granularity::Year),
        ] {
            let found = timeline(&block(2, "a", oldest), now());
            // A span of 49 days or fewer fits in days.
            let days = (now() - oldest) / DAY;
            let step = if days < 48 { Granularity::Day } else { step };
            assert_eq!(found.granularity, step, "{oldest}");
            assert!(found.periods.len() <= MAX_PERIODS);
        }
        let quarters = timeline(&block(1, "a", at(2019, 1, 1)), now());
        assert_eq!(quarters.periods[0].label, "Q1 2019");
        assert_eq!(quarters.periods.last().unwrap().label, "Q3 2026");
        let weeks = timeline(&block(1, "a", at(2026, 7, 1)), now());
        assert_eq!(weeks.periods[0].label, "Week of 29 Jun 2026");
    }

    #[test]
    fn what_is_older_than_the_axis_folds_into_its_first_column() {
        let lines = [block(3, "a", at(1971, 6, 1)), block(7, "b", at(2026, 9, 1))].concat();
        let found = timeline(&lines, now());
        assert_eq!(
            (found.granularity, found.periods.len()),
            (Granularity::Year, MAX_PERIODS)
        );
        assert!(found.periods[0].folded_older && found.periods[0].lines == 3);
        assert!(found.periods[0].describe().contains("or earlier"));
        assert!(!timeline(&lines[3..], now())
            .periods
            .iter()
            .any(|it| it.folded_older));
    }

    #[test]
    fn labels_only_what_the_file_has() {
        let lines = [block(8, "a", at(2026, 9, 17)), block(2, &zero(), 0)].concat();
        let found = timeline(&lines, now());
        let label = |it| found.label(it);
        assert_eq!(
            label(Selection::Band(AgeBand::Fresh)).unwrap(),
            "lines < 7d"
        );
        assert_eq!(label(Selection::Band(AgeBand::Settled)), None);
        assert_eq!(
            label(Selection::Extra(Extra::Uncommitted)).unwrap(),
            "Uncommitted"
        );
        assert_eq!(label(Selection::Extra(Extra::Future)), None);
        assert_eq!(label(Selection::Period(0)), None);
        assert_eq!(
            label(Selection::Period(found.periods[0].start)).unwrap(),
            "17 Sep 2026"
        );
    }

    #[test]
    fn counts_people_by_address_or_else_by_name() {
        let named = |commit: &str, name: &str, email: &str| BlameLine {
            author_name: name.into(),
            author_email: email.into(),
            ..block(1, commit, at(2026, 9, 1)).remove(0)
        };
        let lines = [
            named("a", "Ada", "ada@example.com"),
            named("b", "A", "ADA@Example.com"),
            named("c", "Grace", ""),
            named("d", "Lin", ""),
        ];
        let found = timeline(&lines, now());
        assert_eq!((found.commits, found.authors), (4, 3));
        let days = [18, 9].map(|day| block(1, "a", at(2026, 9, day)));
        let lines = [days.concat(), block(1, "a", at(2026, 8, 20))].concat();
        let found = timeline(&lines, now());
        assert_eq!(found.median_age_days, Some(10));
        assert_eq!(
            found.summary(),
            "3 lines · 1 commit · 1 author · median age 10d"
        );
    }

    #[test]
    fn a_drawn_share_is_never_rounded_to_nothing() {
        for (percent, text) in [
            (0., "0%"),
            (-4., "0%"),
            (f64::NAN, "0%"),
            (0.04, "<0.1%"),
            (0.1, "0.1%"),
            (4.25, "4.3%"),
            (9.99, "10.0%"),
            (12.4, "12%"),
            (100., "100%"),
        ] {
            assert_eq!(format_share(percent), text);
        }
        for ((percent, peak, most), height) in [
            ((0., 50., 36.), 1.),
            ((0.2, 40., 36.), 2.),
            ((50., 50., 36.), 36.),
            ((10., 0., 36.), 1.),
            ((10., 50., 0.), 1.),
            ((f64::NAN, 50., 36.), 1.),
        ] {
            assert_eq!(column_height(percent, peak, most), height);
        }
    }

    #[test]
    fn bands_include_their_bound() {
        let day = |days: f64| AgeBand::of_seconds((days * DAY as f64) as i64);
        assert_eq!(
            [0., 7., 7.1, 30., 90., 90.5].map(day),
            [
                AgeBand::Fresh,
                AgeBand::Fresh,
                AgeBand::Recent,
                AgeBand::Recent,
                AgeBand::Settled,
                AgeBand::Old,
            ]
        );
    }

    #[test]
    fn the_rail_covers_the_list_and_the_freshest_line_wins() {
        assert!(age_ticks(&[], now(), 9).is_empty());
        let lines = block(500, "a", at(2026, 9, 1));
        assert!(age_ticks(&lines, now(), 0).is_empty());
        let ticks = age_ticks(&lines, now(), MAX_TICKS);
        assert!(ticks.len() <= MAX_TICKS && ticks[0].top == 0.);
        assert!(ticks.windows(2).all(|it| it[0].top < it[1].top));
        let last = ticks.last().unwrap();
        assert!((0.999..=1.01).contains(&(last.top + last.height)));
        let mixed = [
            block(59, "a", at(2024, 1, 1)),
            block(1, "b", at(2026, 9, 18)),
        ]
        .concat();
        let tick = age_ticks(&mixed, now(), 1)[0];
        assert_eq!(tick.tone, Tone::Band(AgeBand::Fresh));
        assert!((tick.weight - 1. / 60.).abs() < 1e-6);
        let edited = [mixed, block(1, &zero(), 0)].concat();
        assert_eq!(age_ticks(&edited, now(), 1)[0].tone, Tone::Uncommitted);
        assert_eq!(
            age_ticks(&block(4, "a", 0), now(), 1)[0].tone,
            Tone::Undated
        );
    }
}

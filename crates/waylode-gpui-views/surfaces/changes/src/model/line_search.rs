// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Find in a diff. Ported from `src/lib/text/lineSearch.ts`.
//!
//! The web view refuses a pattern that could run for ever, because a
//! JavaScript search cannot be stopped. This one takes time in proportion to
//! the text whatever the pattern, so there is nothing to refuse.

use std::ops::Range;
use std::time::{Duration, Instant};

use regex::{Regex, RegexBuilder};
use waylode_gpui_views::explorer::text::grouped;

pub const MAX_MATCHES: usize = 5_000;
pub const MAX_TIME: Duration = Duration::from_millis(400);
const MAX_TICKS: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub regex: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMatch {
    pub line: usize,
    /// Bytes of the line.
    pub range: Range<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResult {
    pub matches: Vec<LineMatch>,
    /// The count is a least number: the search stopped early.
    pub truncated: bool,
    /// The pattern could not be read.
    pub invalid: bool,
}

fn matcher(query: &str, options: SearchOptions) -> Result<Regex, regex::Error> {
    let pattern = if options.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
}

pub fn find_matches<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    query: &str,
    options: SearchOptions,
    max: usize,
    time: Duration,
) -> SearchResult {
    let mut found = SearchResult::default();
    if query.trim().is_empty() {
        return found;
    }
    let Ok(matcher) = matcher(query, options) else {
        found.invalid = true;
        return found;
    };
    let started = Instant::now();
    for (line, text) in lines.into_iter().enumerate() {
        let late = line > 0 && line % 256 == 0 && started.elapsed() > time;
        if late || found.matches.len() >= max {
            found.truncated = true;
            return found;
        }
        let room = max - found.matches.len();
        let hits = matcher.find_iter(text).filter(|hit| !hit.is_empty());
        found.matches.extend(hits.take(room).map(|hit| LineMatch {
            line,
            range: hit.range(),
        }));
    }
    found.truncated = max > 0 && found.matches.len() >= max;
    found
}

impl SearchResult {
    /// The first match at or below a line, else the first of all.
    pub fn first_from(&self, line: usize) -> Option<usize> {
        let at = self.matches.iter().position(|found| found.line >= line);
        at.or((!self.matches.is_empty()).then_some(0))
    }

    /// The next or previous match, going round at the ends.
    pub fn step(&self, current: usize, delta: isize) -> Option<usize> {
        let count = self.matches.len() as isize;
        (count > 0).then(|| (current as isize + delta).rem_euclid(count) as usize)
    }

    pub fn in_line(&self, line: usize) -> &[LineMatch] {
        let from = self.matches.partition_point(|found| found.line < line);
        let to = self.matches.partition_point(|found| found.line <= line);
        &self.matches[from..to]
    }

    pub fn label(&self, current: usize) -> String {
        if self.invalid {
            return "bad pattern".into();
        }
        match (self.matches.len(), self.truncated) {
            (0, true) => "no matches (partial)".into(),
            (0, false) => "no matches".into(),
            (count, cut) => {
                let more = if cut { "+" } else { "" };
                format!("{} of {}{more}", grouped(current + 1), grouped(count))
            }
        }
    }

    /// Where matches are in the whole, in per cent from the top, at most 200.
    /// The flag marks the current one.
    pub fn ticks(
        &self,
        rows: usize,
        row_of: impl Fn(usize) -> usize,
        current: usize,
    ) -> Vec<(f32, bool)> {
        let mut slots = vec![None; MAX_TICKS];
        for (at, found) in self.matches.iter().enumerate() {
            let part = (row_of(found.line) as f32 + 0.5) / rows.max(1) as f32;
            let slot = ((part * MAX_TICKS as f32) as usize).min(MAX_TICKS - 1);
            let current = at == current || slots[slot] == Some(true);
            slots[slot] = Some(current);
        }
        let top = |slot: usize| (slot as f32 + 0.5) / MAX_TICKS as f32 * 100.0;
        slots
            .into_iter()
            .enumerate()
            .filter_map(|(slot, tick)| Some((top(slot), tick?)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGEX: SearchOptions = SearchOptions {
        case_sensitive: false,
        regex: true,
    };

    fn find(lines: &[&str], query: &str, options: SearchOptions) -> SearchResult {
        find_matches(lines.iter().copied(), query, options, MAX_MATCHES, MAX_TIME)
    }

    fn places(result: &SearchResult) -> Vec<(usize, usize, usize)> {
        let place = |m: &LineMatch| (m.line, m.range.start, m.range.end);
        result.matches.iter().map(place).collect()
    }

    fn plain() -> SearchOptions {
        SearchOptions::default()
    }

    #[test]
    fn a_plain_query_is_literal_and_ignores_case() {
        assert!(find(&["abc"], "a.c", plain()).matches.is_empty());
        assert_eq!(find(&["a.c"], "a.c", plain()).matches.len(), 1);
        assert_eq!(find(&["abc"], "a.c", REGEX).matches.len(), 1);
        assert_eq!(find(&["abc"], "ABC", plain()).matches.len(), 1);
        let exact = SearchOptions {
            case_sensitive: true,
            regex: false,
        };
        assert!(find(&["abc"], "ABC", exact).matches.is_empty());
        let odd = ".*+?^${}()|[]\\";
        assert_eq!(find(&[odd], odd, plain()).matches.len(), 1);
        assert_eq!(find(&["abc"], "   ", plain()), SearchResult::default());
    }

    #[test]
    fn every_hit_is_found_with_its_place() {
        let lines = ["alpha beta", "beta gamma", "nothing here"];
        assert_eq!(
            places(&find(&lines, "beta", plain())),
            [(0, 6, 10), (1, 0, 4)]
        );
        assert_eq!(find(&["aaa"], "a", plain()).matches.len(), 3);
        // A pattern that can match nothing gives only the matches with text.
        assert_eq!(places(&find(&["abc"], "b*", REGEX)), [(0, 1, 2)]);
        for pattern in ["a*", "\\b", "(?:)", "^", "$", "x?"] {
            assert!(!find(&["hello world"], pattern, REGEX).invalid, "{pattern}");
        }
    }

    #[test]
    fn a_pattern_that_repeats_a_repeat_is_answered_quickly() {
        let hostile = format!("{}!", "a".repeat(5_000));
        for pattern in ["(a+)+c", "(a|a)*$", "(?:\\w|(\\w+){2,4}){3}$"] {
            let result = find(&[&hostile], pattern, REGEX);
            assert!(!result.invalid, "{pattern}");
        }
    }

    #[test]
    fn a_cut_search_never_gives_its_count_as_the_total() {
        let many = "x".repeat(500);
        let result = find_matches([many.as_str()], "x", plain(), 50, MAX_TIME);
        assert_eq!((result.matches.len(), result.truncated), (50, true));
        assert_eq!(result.label(1), "2 of 50+");
        let mut asked = 0;
        let lines = (0..10_000).map(|_| {
            asked += 1;
            "match"
        });
        find_matches(lines, "match", plain(), 10, MAX_TIME);
        assert!(asked <= 11, "{asked}");
        let lines = std::iter::repeat_n("words", 3_000_000);
        let late = find_matches(lines, "words", plain(), usize::MAX, Duration::ZERO);
        assert!(late.truncated && late.matches.len() < 3_000_000);
        assert!(find_matches(["aaa"], "a", plain(), 0, MAX_TIME)
            .matches
            .is_empty());
    }

    #[test]
    fn a_bad_pattern_is_not_no_matches() {
        let bad = find(&["a"], "([", REGEX);
        assert!(bad.invalid);
        assert_eq!(bad.label(0), "bad pattern");
        assert!(!find(&["a"], "", REGEX).invalid);
        assert_eq!(find(&["a"], "z", plain()).label(0), "no matches");
    }

    #[test]
    fn stepping_goes_round_and_starts_where_the_reader_is() {
        let lines = ["", "", "x", "", "x", "x"];
        let result = find(&lines, "x", plain());
        assert_eq!(result.first_from(0), Some(0));
        assert_eq!(result.first_from(3), Some(1));
        assert_eq!(result.first_from(6), Some(0));
        assert_eq!((result.step(2, 1), result.step(0, -1)), (Some(0), Some(2)));
        assert_eq!(result.in_line(4).len(), 1);
        assert!(result.in_line(3).is_empty());
        let none = SearchResult::default();
        assert_eq!((none.first_from(0), none.step(0, 1)), (None, None));
        assert_eq!(
            result
                .ticks(6, |line| line, 1)
                .iter()
                .filter(|(_, now)| *now)
                .count(),
            1
        );
        assert!(none.ticks(0, |line| line, 0).is_empty());
    }
}

// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding text in the lines of one file. Ported from
//! `src/lib/text/lineSearch.ts`; columns here are byte offsets.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use fancy_regex::{Regex, RegexBuilder};

pub const DEFAULT_MAX_MATCHES: usize = 5_000;
pub const DEFAULT_MAX_MILLIS: u64 = 400;
/// Steps one search of one line may take before it is given up.
const BACKTRACK_LIMIT: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineMatch {
    pub line: usize,
    pub start: usize,
    pub len: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_word: bool,
    pub max_matches: Option<usize>,
    pub max_millis: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Syntax,
    Unbounded,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResult {
    pub matches: Vec<LineMatch>,
    pub truncated: bool,
    pub refused: Option<Refusal>,
}

/// Whether a repeated group can itself match in more than one way, which makes
/// a backtracking engine try exponentially many.
pub fn has_unbounded_nesting(pattern: &str) -> bool {
    let chars: Vec<char> = pattern.chars().collect();
    let mut opens = Vec::new();
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            ']' if in_class => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' => opens.push(i),
            ')' => {
                if let Some(start) = opens.pop() {
                    if group_repeats(&chars, i) {
                        let body = without_group_prefix(&chars[start + 1..i]);
                        if is_variable_length(body) || alternation_is_ambiguous(body) {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// The numbers of `{n}`, `{n,}` or `{n,m}` at the start of `chars`.
/// The second is `None` without a comma and `Some(None)` without a number.
fn braces(chars: &[char]) -> Option<(String, Option<String>)> {
    if chars.first() != Some(&'{') {
        return None;
    }
    let end = chars.iter().position(|&it| it == '}')?;
    let inner: String = chars[1..end].iter().collect();
    let (min, max) = match inner.split_once(',') {
        Some((min, max)) => (min.to_string(), Some(max.to_string())),
        None => (inner, None),
    };
    let digits = |text: &str| text.bytes().all(|it| it.is_ascii_digit());
    (digits(&min) && max.as_deref().is_none_or(digits)).then_some((min, max))
}

fn group_repeats(chars: &[char], close: usize) -> bool {
    match chars.get(close + 1) {
        Some('*' | '+') => true,
        Some('{') => match braces(&chars[close + 1..]) {
            None => false,
            Some((min, None)) => number(&min) >= 2,
            Some((_, Some(max))) => max.is_empty() || number(&max) >= 2,
        },
        _ => false,
    }
}

fn number(digits: &str) -> u64 {
    if digits.is_empty() {
        0
    } else {
        digits.parse().unwrap_or(u64::MAX)
    }
}

fn without_group_prefix(body: &[char]) -> &[char] {
    if body.first() != Some(&'?') {
        return body;
    }
    match body.get(1) {
        Some(':' | '=' | '!') => &body[2..],
        Some('<') if matches!(body.get(2), Some('=' | '!')) => &body[3..],
        Some('<') => match body.iter().position(|&it| it == '>') {
            Some(end) if end > 2 => &body[end + 1..],
            _ => body,
        },
        _ => body,
    }
}

fn is_variable_length(body: &[char]) -> bool {
    let mut in_class = false;
    let mut i = 0;
    while i < body.len() {
        let opens_group = i > 0 && body[i - 1] == '(';
        match body[i] {
            '\\' => i += 1,
            ']' if in_class => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '*' | '+' | '?' if !opens_group => return true,
            '{' => {
                if let Some((min, Some(max))) = braces(&body[i..]) {
                    if min != max {
                        return true;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

#[derive(Clone, Copy, PartialEq)]
enum FirstAtom {
    Char(char),
    Class,
    /// Anything can start here.
    Wide,
}

fn alternation_is_ambiguous(body: &[char]) -> bool {
    let atoms: Vec<FirstAtom> = alternatives(without_group_prefix(body))
        .iter()
        .map(|branch| first_atom(branch))
        .collect();
    atoms.iter().enumerate().any(|(i, a)| {
        atoms[i + 1..].iter().any(|b| match (a, b) {
            (FirstAtom::Char(a), FirstAtom::Char(b)) => a == b,
            _ => true,
        })
    })
}

fn alternatives(body: &[char]) -> Vec<Vec<char>> {
    let mut parts = vec![Vec::new()];
    let (mut depth, mut in_class, mut i) = (0i32, false, 0);
    while i < body.len() {
        let ch = body[i];
        if ch == '\\' {
            let last = parts.last_mut().expect("there is always one");
            last.push(ch);
            last.extend(body.get(i + 1));
            i += 2;
            continue;
        }
        match ch {
            ']' if in_class => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' => depth += 1,
            ')' => depth -= 1,
            '|' if depth == 0 => {
                parts.push(Vec::new());
                i += 1;
                continue;
            }
            _ => {}
        }
        parts.last_mut().expect("there is always one").push(ch);
        i += 1;
    }
    parts
}

fn first_atom(branch: &[char]) -> FirstAtom {
    match branch.first() {
        None | Some('.' | '(' | '^' | '$') => FirstAtom::Wide,
        Some('[') => FirstAtom::Class,
        Some('\\') => match branch.get(1) {
            None => FirstAtom::Wide,
            Some('d' | 'D' | 'w' | 'W' | 's' | 'S' | 'b' | 'B') => FirstAtom::Class,
            Some(&ch) => FirstAtom::Char(ch),
        },
        Some(&ch) => FirstAtom::Char(ch),
    }
}

/// `None` for a blank query, a broken pattern and one refused for its nesting.
pub fn build_matcher(query: &str, options: SearchOptions) -> Option<Regex> {
    if query.trim().is_empty() || (options.regex && has_unbounded_nesting(query)) {
        return None;
    }
    let core: Cow<str> = if options.regex {
        query.into()
    } else {
        fancy_regex::escape(query)
    };
    let source = if options.whole_word {
        format!("(?<![A-Za-z0-9_])(?:{core})(?![A-Za-z0-9_])")
    } else {
        core.into_owned()
    };
    RegexBuilder::new(&source)
        .case_insensitive(!options.case_sensitive)
        .backtrack_limit(BACKTRACK_LIMIT)
        .build()
        .ok()
}

/// Adds the non-empty matches of one line and says how many it added, and
/// whether the line was read to its end.
pub fn matches_in_line(
    text: &str,
    matcher: &Regex,
    line: usize,
    out: &mut Vec<LineMatch>,
    remaining: usize,
) -> (usize, bool) {
    let mut added = 0;
    if remaining == 0 {
        return (0, true);
    }
    for found in matcher.find_iter(text) {
        let Ok(found) = found else {
            return (added, false);
        };
        if found.start() == found.end() {
            continue;
        }
        out.push(LineMatch {
            line,
            start: found.start(),
            len: found.end() - found.start(),
        });
        added += 1;
        if added >= remaining {
            break;
        }
    }
    (added, true)
}

/// Searches `count` lines, read one at a time through `line`.
pub fn find_matches<'a>(
    count: usize,
    mut line: impl FnMut(usize) -> Cow<'a, str>,
    query: &str,
    options: SearchOptions,
) -> SearchResult {
    let Some(matcher) = build_matcher(query, options) else {
        let asked = options.regex && !query.trim().is_empty();
        return SearchResult {
            refused: asked.then(|| {
                if has_unbounded_nesting(query) {
                    Refusal::Unbounded
                } else {
                    Refusal::Syntax
                }
            }),
            ..Default::default()
        };
    };
    let cap = options.max_matches.unwrap_or(DEFAULT_MAX_MATCHES);
    let limit = Duration::from_millis(options.max_millis.unwrap_or(DEFAULT_MAX_MILLIS).max(1));
    let started = Instant::now();
    let mut result = SearchResult::default();
    for i in 0..count {
        let over_time = i > 0 && i & 0xff == 0 && started.elapsed() > limit;
        if result.matches.len() >= cap || over_time {
            result.truncated = true;
            return result;
        }
        let remaining = cap - result.matches.len();
        let (_, whole) = matches_in_line(&line(i), &matcher, i, &mut result.matches, remaining);
        result.truncated |= !whole;
    }
    result.truncated |= cap > 0 && result.matches.len() >= cap;
    result
}

pub fn find_in(lines: &[&str], query: &str, options: SearchOptions) -> SearchResult {
    find_matches(lines.len(), |i| lines[i].into(), query, options)
}

/// The first match at or after a line, or the first of all.
pub fn first_match_from(matches: &[LineMatch], line: usize) -> Option<usize> {
    let at = matches.iter().position(|it| it.line >= line);
    at.or((!matches.is_empty()).then_some(0))
}

pub fn step_match(current: usize, count: usize, back: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(if back {
        (current + count - 1) % count
    } else {
        (current + 1) % count
    })
}

pub fn match_label(result: &SearchResult, current: usize) -> String {
    match result.refused {
        Some(Refusal::Unbounded) => return "pattern may not terminate".into(),
        Some(Refusal::Syntax) => return "bad pattern".into(),
        None => {}
    }
    let count = result.matches.len();
    match (count, result.truncated) {
        (0, true) => "no matches (partial)".into(),
        (0, false) => "no matches".into(),
        _ => format!(
            "{} of {}{}",
            super::grouped(current + 1),
            super::grouped(count),
            if result.truncated { "+" } else { "" }
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MatchTick {
    /// From 0 at the top of the file to 1.
    pub at: f32,
    pub active: bool,
}

/// Marks for a narrow overview: at most `max` of them, however many matches.
pub fn match_ticks(
    matches: &[LineMatch],
    lines: usize,
    active: Option<usize>,
    max: usize,
) -> Vec<MatchTick> {
    if lines == 0 || max == 0 {
        return Vec::new();
    }
    let mut slots: Vec<(usize, MatchTick)> = Vec::new();
    for (i, found) in matches.iter().enumerate() {
        let ratio = ((found.line as f32 + 0.5) / lines as f32).clamp(0., 1.);
        let slot = ((ratio * max as f32) as usize).min(max - 1);
        let is_active = active == Some(i);
        match slots.last_mut() {
            Some((last, tick)) if *last == slot => tick.active |= is_active,
            _ => slots.push((
                slot,
                MatchTick {
                    at: (slot as f32 + 0.5) / max as f32,
                    active: is_active,
                },
            )),
        }
    }
    slots.into_iter().map(|(_, tick)| tick).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regex() -> SearchOptions {
        SearchOptions {
            regex: true,
            ..Default::default()
        }
    }

    fn at(line: usize, start: usize, len: usize) -> LineMatch {
        LineMatch { line, start, len }
    }

    #[test]
    fn whole_words_cover_the_whole_alternation() {
        let whole = |query: &str, text: &str, regex: bool| {
            let options = SearchOptions {
                whole_word: true,
                regex,
                ..Default::default()
            };
            build_matcher(query, options)
                .unwrap()
                .is_match(text)
                .unwrap()
        };
        assert!(whole("foo", "a foo.bar", false));
        assert!(!whole("foo", "foobar", false));
        assert!(!whole("foo", "my_foo", false));
        assert!(whole("foo|bar", "bar!", true));
        assert!(!whole("foo|bar", "barista", true));
    }

    #[test]
    fn a_plain_query_is_literal_and_ignores_case_unless_told() {
        let hit = |query: &str, text: &str, options| {
            build_matcher(query, options)
                .unwrap()
                .is_match(text)
                .unwrap()
        };
        let sensitive = SearchOptions {
            case_sensitive: true,
            ..Default::default()
        };
        assert!(!hit("a.c", "abc", SearchOptions::default()));
        assert!(hit("a.c", "a.c", SearchOptions::default()));
        assert!(hit("ABC", "abc", SearchOptions::default()));
        assert!(!hit("ABC", "abc", sensitive));
        assert!(hit("a.c", "abc", regex()));
        assert!(build_matcher("([", regex()).is_none());
        assert!(build_matcher("(a+)+", SearchOptions::default()).is_some());
        assert!(build_matcher("   ", regex()).is_none());
    }

    #[test]
    fn refuses_patterns_that_can_backtrack_exponentially() {
        for pattern in [
            "(a+)+",
            "(a|a)*",
            "(a|a)+",
            "(?:aa|a)*",
            "([a-z]|[a-z][a-z])*",
            "(a|b|ab)*",
            "(a|)*",
            "(\\d|\\w)+",
            "(?:\\w|(\\w+){2,4}){3}",
            "(\\w+){2,4}",
            "(a+){2}",
            "(?:a|a){3}",
            "(a|a){2,5}",
            "(a+)+c",
            "([a-z]+\\s*)+$",
            "(\\d{2,})*x",
            "((ab)*)*c",
        ] {
            assert!(has_unbounded_nesting(pattern), "{pattern}");
            assert!(build_matcher(pattern, regex()).is_none(), "{pattern}");
        }
        for pattern in [
            "(foo|bar)+",
            "(a|b)*",
            "(src|lib)/",
            "(\\d+)",
            "(?:x|y)+",
            "(ab){1}",
            "(ab)?",
            "(ab){0,1}",
            "(a+){1}",
            "(a|a)?",
        ] {
            assert!(!has_unbounded_nesting(pattern), "{pattern}");
            assert!(build_matcher(pattern, regex()).is_some(), "{pattern}");
        }
    }

    #[test]
    fn what_it_admits_runs_fast_on_hostile_text() {
        let hostile = format!("{}!", "a".repeat(40));
        for pattern in [
            "(foo|bar)+$",
            "(a|b)*$",
            "a*$",
            "x?$",
            "[a-z]+$",
            "^src/.*\\.ts$",
        ] {
            let started = Instant::now();
            let _ = build_matcher(pattern, regex()).unwrap().is_match(&hostile);
            assert!(started.elapsed() < Duration::from_secs(1), "{pattern}");
        }
    }

    #[test]
    fn finds_every_hit_with_its_place() {
        let lines = ["alpha beta", "beta gamma", "nothing here"];
        let found = find_in(&lines, "beta", SearchOptions::default());
        assert_eq!(found.matches, [at(0, 6, 4), at(1, 0, 4)]);
        assert_eq!(
            find_in(&["aaa"], "a", SearchOptions::default())
                .matches
                .len(),
            3
        );
        assert_eq!(find_in(&["abc"], "b*", regex()).matches, [at(0, 1, 1)]);
        for pattern in ["a*", "\\b", "(?:)", "^", "$", "x?"] {
            assert!(find_in(&["hello world"], pattern, regex())
                .refused
                .is_none());
        }
    }

    #[test]
    fn a_bound_is_said_and_an_unusable_pattern_says_why() {
        let options = SearchOptions {
            max_matches: Some(10),
            ..Default::default()
        };
        let mut touched = 0;
        let result = find_matches(
            10_000,
            |_| {
                touched += 1;
                "match".into()
            },
            "match",
            options,
        );
        assert_eq!((result.matches.len(), result.truncated), (10, true));
        assert!(touched <= 11);

        let quick = SearchOptions {
            max_matches: Some(usize::MAX),
            max_millis: Some(5),
            ..Default::default()
        };
        let result = find_matches(
            3_000_000,
            |i| format!("line {i} words").into(),
            "words",
            quick,
        );
        assert!(result.truncated && result.matches.len() < 3_000_000);

        assert_eq!(
            find_in(&["a"], "([", regex()).refused,
            Some(Refusal::Syntax)
        );
        let nested = find_in(&["a"], "([a-z]+\\s*)+", regex());
        assert_eq!(nested.refused, Some(Refusal::Unbounded));
        assert_eq!(find_in(&["a"], "", regex()), SearchResult::default());
        let none = SearchOptions {
            max_matches: Some(0),
            ..Default::default()
        };
        assert!(find_in(&["aaa"], "a", none).matches.is_empty());
    }

    #[test]
    fn steps_around_both_ends() {
        let matches = [at(2, 0, 1), at(9, 0, 1), at(40, 0, 1)];
        assert_eq!(first_match_from(&matches, 0), Some(0));
        assert_eq!(first_match_from(&matches, 3), Some(1));
        assert_eq!(first_match_from(&matches, 41), Some(0));
        assert_eq!(first_match_from(&[], 0), None);
        assert_eq!(step_match(2, 3, false), Some(0));
        assert_eq!(step_match(0, 3, true), Some(2));
        assert_eq!(step_match(0, 0, false), None);
    }

    #[test]
    fn labels_never_pass_a_floor_off_as_a_total() {
        let result = |count, truncated, refused| SearchResult {
            matches: vec![at(0, 0, 1); count],
            truncated,
            refused,
        };
        assert_eq!(match_label(&result(1, false, None), 0), "1 of 1");
        assert_eq!(match_label(&result(5, true, None), 1), "2 of 5+");
        assert_eq!(match_label(&result(0, false, None), 0), "no matches");
        assert_eq!(
            match_label(&result(0, true, None), 0),
            "no matches (partial)"
        );
        assert_eq!(
            match_label(&result(0, false, Some(Refusal::Syntax)), 0),
            "bad pattern"
        );
        assert_eq!(
            match_label(&result(0, false, Some(Refusal::Unbounded)), 0),
            "pattern may not terminate"
        );
    }

    #[test]
    fn ticks_are_bounded_and_keep_the_active_one() {
        let matches: Vec<_> = (0..500).map(|i| at(i, 0, 2)).collect();
        let ticks = match_ticks(&matches, 500, Some(250), 20);
        assert!(ticks.len() <= 20);
        assert_eq!(ticks.iter().filter(|it| it.active).count(), 1);
        assert!(ticks.iter().all(|it| (0. ..=1.).contains(&it.at)));
        assert!(match_ticks(&[], 100, None, 20).is_empty());
        assert!(match_ticks(&matches, 0, None, 20).is_empty());
    }
}

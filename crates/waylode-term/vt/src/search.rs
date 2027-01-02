// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! Search through history and the screen.
//!
//! Text is searched by logical line, so a match may run over wrapped rows. Which match comes next is
//! the xterm.js search addon's order. Matches are kept by absolute row: they stay on their text as
//! output scrolls, and are looked for again with every [`find`](Screen::find).

use crate::api::{CellRange, Found};
use crate::screen::Screen;
use crate::selection::SEPARATORS;

/// Most matches kept, and so most counted.
const MAX_MATCHES: usize = 100_000;

/// Cap compiled regex size so pathological patterns cannot exhaust worker memory.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// Start and end as absolute row and column, the end excluded.
type Match = ((u64, usize), (u64, usize));

#[derive(Debug, Default)]
pub(crate) struct Search {
    query: String,
    case_sensitive: bool,
    regex: bool,
    whole_word: bool,
    invalid: bool,
    /// In reading order, none overlapping.
    matches: Vec<Match>,
    active: Option<Match>,
}

impl Search {
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// One logical line as it is searched.
#[derive(Default)]
struct Haystack {
    text: String,
    /// For each character of `text`: its byte offset, and its cell as row and column.
    places: Vec<(usize, u64, usize)>,
}

enum Matcher {
    Literal(String),
    Regex(regex_lite::Regex),
}

fn fold(ch: char, case_sensitive: bool) -> char {
    if case_sensitive {
        ch
    } else {
        ch.to_lowercase().next().unwrap_or(ch)
    }
}

fn is_separator(ch: char) -> bool {
    ch == '\0' || SEPARATORS.contains(ch)
}

fn is_whole_word(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back().is_none_or(is_separator);
    let after = text[end..].chars().next().is_none_or(is_separator);
    before && after
}

impl Screen {
    /// Finds the next match, or the previous one if `backwards`, and starts over at the end. An
    /// `incremental` search may stay on the match it is on; an empty query ends searching.
    pub(crate) fn find(
        &mut self,
        query: &str,
        case_sensitive: bool,
        backwards: bool,
        incremental: bool,
        regex: bool,
        whole_word: bool,
    ) -> Found {
        if query.is_empty() {
            self.search.clear();
            return self.found();
        }
        let matcher = if regex {
            match regex_lite::RegexBuilder::new(query)
                .case_insensitive(!case_sensitive)
                .size_limit(REGEX_SIZE_LIMIT)
                .build()
            {
                Ok(re) => Matcher::Regex(re),
                Err(_) => {
                    self.search.query = query.to_owned();
                    self.search.case_sensitive = case_sensitive;
                    self.search.regex = regex;
                    self.search.whole_word = whole_word;
                    self.search.invalid = true;
                    self.search.matches.clear();
                    self.search.active = None;
                    return self.found();
                }
            }
        } else {
            Matcher::Literal(query.chars().map(|ch| fold(ch, case_sensitive)).collect())
        };
        let same = self.search.query == query
            && self.search.case_sensitive == case_sensitive
            && self.search.regex == regex
            && self.search.whole_word == whole_word
            && !self.search.invalid;
        let from = self.search.active;
        self.search.matches = self.matches_of(&matcher, case_sensitive, whole_word);
        self.search.query = query.to_owned();
        self.search.case_sensitive = case_sensitive;
        self.search.regex = regex;
        self.search.whole_word = whole_word;
        self.search.invalid = false;
        let matches = &self.search.matches;
        let stays = incremental || !same;
        let at = match from {
            None if backwards => matches.len().checked_sub(1),
            None => Some(0),
            Some((start, end)) => {
                // Matches starting before, and at, where the last one was.
                let before = matches.partition_point(|m| m.0 < start);
                if backwards {
                    // A new query may stay in place, or go on in the same line; as a last resort it
                    // goes back, from the end of the old match.
                    let line = (start.0.saturating_sub(self.evicted)) as usize;
                    let last = self.evicted + self.logical_line(line).1 as u64;
                    let earlier = if !stays {
                        before
                    } else if matches.get(before).is_some_and(|m| m.0.0 <= last) {
                        before + 1
                    } else {
                        matches.partition_point(|m| m.1 <= end)
                    };
                    Some(if earlier == 0 {
                        matches.len().saturating_sub(1)
                    } else {
                        earlier - 1
                    })
                } else {
                    let least = if stays { start } else { end };
                    let next = matches.partition_point(|m| m.0 < least);
                    Some(if next == matches.len() { 0 } else { next })
                }
            }
        };
        self.search.active = at.and_then(|at| matches.get(at)).copied();
        self.found()
    }

    fn found(&self) -> Found {
        let kept = self.kept_matches();
        let active = self.search.active.filter(|m| m.0.0 >= self.evicted);
        let index = active.and_then(|active| kept.iter().position(|m| *m == active));
        let row = |row: u64| (row - self.evicted) as usize;
        let range = |m: Match| -> CellRange { (row(m.0.0), m.0.1, row(m.1.0), m.1.1) };
        Found {
            index: index.map_or(-1, |index| index as i32),
            count: kept.len() as u32,
            range: active.map(range),
            invalid: self.search.invalid,
        }
    }

    /// The matches history has not dropped.
    fn kept_matches(&self) -> &[Match] {
        let matches = &self.search.matches;
        &matches[matches.partition_point(|m| m.0.0 < self.evicted)..]
    }

    /// Calls `each` with the columns of every match in row `index` and whether it is the active one.
    pub(crate) fn matches_on(&self, index: usize, mut each: impl FnMut(usize, usize, bool)) {
        let row = self.evicted + index as u64;
        let kept = self.kept_matches();
        let first = kept.partition_point(|m| m.1.0 < row);
        for m in kept[first..].iter().take_while(|m| m.0.0 <= row) {
            let from = if m.0.0 == row { m.0.1 } else { 0 };
            let to = if m.1.0 == row { m.1.1 } else { self.cols };
            if from < to {
                each(from, to, Some(*m) == self.search.active);
            }
        }
    }

    fn matches_of(&self, matcher: &Matcher, case_sensitive: bool, whole_word: bool) -> Vec<Match> {
        let fold_chars = matches!(matcher, Matcher::Literal(_)) && !case_sensitive;
        let mut matches = Vec::new();
        let mut line = Haystack::default();
        let total = self.total_rows();
        for index in 0..=total {
            if index == total || !self.is_wrapped(index) {
                self.search_line(&line, matcher, whole_word, &mut matches);
                line.text.clear();
                line.places.clear();
                if matches.len() >= MAX_MATCHES {
                    break;
                }
            }
            let Some(row) = self.row(index) else { break };
            let next = self.row(index + 1).filter(|next| next.wrapped);
            let to = match next {
                None => row.trimmed(),
                // A row that goes on in the next one is searched to its end, blanks included, but for
                // the one left by a wide character that did not fit.
                Some(next) => {
                    let last = row.cell(self.cols - 1);
                    let left =
                        !last.has_content() && last.width() == 1 && next.cell(0).width() == 2;
                    self.cols - usize::from(left)
                }
            };
            let absolute = self.evicted + index as u64;
            for (col, cell) in row.characters(0, to.min(self.cols)) {
                for ch in std::iter::once(cell.text()).chain(row.marks(cell).chars()) {
                    line.places.push((line.text.len(), absolute, col));
                    line.text
                        .push(if fold_chars { fold(ch, false) } else { ch });
                }
            }
        }
        matches
    }

    fn push_match(
        &self,
        line: &Haystack,
        start: usize,
        end: usize,
        whole_word: bool,
        matches: &mut Vec<Match>,
    ) {
        if start == end || (whole_word && !is_whole_word(&line.text, start, end)) {
            return;
        }
        let place = |byte: usize| line.places.partition_point(|p| p.0 < byte);
        let (_, row, col) = line.places[place(start)];
        let (_, last_row, last_col) = line.places[place(end) - 1];
        // The end is past both halves of a wide character.
        let wide = self
            .row((last_row - self.evicted) as usize)
            .is_some_and(|line| line.cell(last_col).width() == 2);
        matches.push(((row, col), (last_row, last_col + 1 + usize::from(wide))));
    }

    fn search_line(
        &self,
        line: &Haystack,
        matcher: &Matcher,
        whole_word: bool,
        matches: &mut Vec<Match>,
    ) {
        match matcher {
            Matcher::Literal(query) => {
                for (start, found) in line.text.match_indices(query.as_str()) {
                    if matches.len() >= MAX_MATCHES {
                        return;
                    }
                    self.push_match(line, start, start + found.len(), whole_word, matches);
                }
            }
            Matcher::Regex(re) => {
                for found in re.find_iter(&line.text) {
                    if matches.len() >= MAX_MATCHES {
                        return;
                    }
                    self.push_match(line, found.start(), found.end(), whole_word, matches);
                }
            }
        }
    }
}

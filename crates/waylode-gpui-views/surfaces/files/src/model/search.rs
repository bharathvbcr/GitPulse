// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Search inside files, and the one field that filters names or searches
//! contents. Ported from `src/lib/search/contentSearch.ts` and
//! `src/lib/files/explorerSearchField.ts`.

use std::ops::Range;

use waylode_gpui_views::kit::format::{plural, short_hash};

use super::line_search::{find_in, SearchOptions};
use crate::wire::{ContentSearchOptions, ContentSearchReport};

/// A longer hit has too many marks to draw.
const MAX_MARKS: usize = 32;

/// What the person typed above the results.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchForm {
    pub pattern: String,
    pub regex: bool,
    pub match_case: bool,
    pub whole_word: bool,
    pub only_in: String,
    pub not_in: String,
    pub revision: String,
}

impl SearchForm {
    pub fn options(&self) -> ContentSearchOptions {
        let revision = self.revision.trim();
        ContentSearchOptions {
            fixed_strings: !self.regex,
            ignore_case: !self.match_case,
            word_regexp: self.whole_word,
            include_globs: split_path_filters(&self.only_in),
            exclude_globs: split_path_filters(&self.not_in),
            revision: (!revision.is_empty()).then(|| revision.to_string()),
            max_matches: None,
        }
    }

    /// Where the pattern is in a line that was found. Empty when the marks
    /// cannot be worked out, which is not a claim that nothing matched.
    pub fn marks(&self, line: &str) -> Vec<Range<usize>> {
        let options = SearchOptions {
            case_sensitive: self.match_case,
            regex: self.regex,
            whole_word: self.whole_word,
            max_matches: Some(MAX_MARKS),
            ..Default::default()
        };
        find_in(&[line], &self.pattern, options)
            .matches
            .into_iter()
            .map(|it| it.start..it.start + it.len)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileGroup {
    pub path: String,
    /// Places in `ContentSearchReport::matches`.
    pub matches: Vec<usize>,
}

pub fn group_by_file(report: &ContentSearchReport) -> Vec<FileGroup> {
    let mut groups: Vec<FileGroup> = Vec::new();
    let mut places = std::collections::HashMap::new();
    for (i, found) in report.matches.iter().enumerate() {
        let at = *places.entry(found.path.as_str()).or_insert_with(|| {
            groups.push(FileGroup {
                path: found.path.clone(),
                matches: Vec::new(),
            });
            groups.len() - 1
        });
        groups[at].matches.push(i);
    }
    groups
}

pub fn split_path_filters(typed: &str) -> Vec<String> {
    let parts = typed.split(',').map(str::trim);
    parts
        .filter(|it| !it.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn describe_report(report: &ContentSearchReport) -> String {
    let place = match &report.revision {
        Some(revision) => format!("at {}", short_hash(revision)),
        None => "in the working tree".into(),
    };
    let counted = format!(
        "{} in {} {place}",
        plural(report.matches.len(), "match", "matches"),
        plural(report.files, "file", "files"),
    );
    if !report.truncated {
        return counted;
    }
    let reason = match report.truncated_reason.as_deref() {
        Some("match_limit") => "the match limit was reached",
        Some("output_cap") => "the output budget was reached",
        Some("deadline") => "the search hit its time limit",
        Some("cancelled") => "the search was canceled",
        _ => "the search stopped early",
    };
    format!("{counted} — partial: {reason}; more matches may exist.")
}

/// What the explorer's field does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rail {
    #[default]
    Files,
    Search,
}

impl Rail {
    pub fn toggled(self) -> Self {
        match self {
            Self::Files => Self::Search,
            Self::Search => Self::Files,
        }
    }

    pub fn toggle_title(self) -> &'static str {
        match self {
            Self::Search => "Searching file contents. Click to filter by file name",
            Self::Files => "Search inside files instead of file names",
        }
    }

    pub fn field_label(self) -> &'static str {
        match self {
            Self::Search => "Search file contents",
            Self::Files => "Filter files",
        }
    }

    pub fn escape(self, value: &str) -> FieldEscape {
        match self {
            _ if !value.is_empty() => FieldEscape::Clear,
            Self::Search => FieldEscape::LeaveContents,
            Self::Files => FieldEscape::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldEscape {
    Clear,
    LeaveContents,
    None,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::ContentMatch;

    fn report(paths: &[&str]) -> ContentSearchReport {
        let found = |path: &&str| ContentMatch {
            path: path.to_string(),
            ..Default::default()
        };
        ContentSearchReport {
            matches: paths.iter().map(found).collect(),
            files: 2,
            ..Default::default()
        }
    }

    #[test]
    fn groups_hits_in_the_order_files_appeared() {
        let groups = group_by_file(&report(&["b", "a", "b"]));
        assert_eq!(groups[0].path, "b");
        assert_eq!(groups[0].matches, [0, 2]);
        assert_eq!(groups[1].matches, [1]);
        assert_eq!(split_path_filters(" src, ,*.ts ,"), ["src", "*.ts"]);
    }

    #[test]
    fn never_calls_a_cut_search_whole() {
        let mut found = report(&["a", "b"]);
        assert_eq!(
            describe_report(&found),
            "2 matches in 2 files in the working tree"
        );
        found.revision = Some("0123456789".into());
        found.truncated = true;
        for (reason, words) in [
            (Some("match_limit"), "the match limit was reached"),
            (Some("constructor"), "the search stopped early"),
            (None, "the search stopped early"),
        ] {
            found.truncated_reason = reason.map(Into::into);
            let text = format!(
                "2 matches in 2 files at 0123456 — partial: {words}; more matches may exist."
            );
            assert_eq!(describe_report(&found), text);
        }
    }

    #[test]
    fn the_form_becomes_what_is_asked_and_what_is_marked() {
        let form = SearchForm {
            pattern: "ab".into(),
            only_in: "src, *.rs".into(),
            revision: " ".into(),
            ..Default::default()
        };
        let options = form.options();
        assert!(options.fixed_strings && options.ignore_case && options.revision.is_none());
        assert_eq!(options.include_globs, ["src", "*.rs"]);
        assert_eq!(form.marks("xAB ab"), [1..3, 4..6]);
        let broken = SearchForm {
            pattern: "(".into(),
            regex: true,
            ..Default::default()
        };
        assert!(broken.marks("(").is_empty());
    }

    #[test]
    fn escape_clears_first_and_leaves_contents_second() {
        assert_eq!(Rail::Files.toggled(), Rail::Search);
        assert_eq!(Rail::Search.toggled(), Rail::Files);
        assert_eq!(Rail::Files.escape("foo"), FieldEscape::Clear);
        assert_eq!(Rail::Search.escape("foo"), FieldEscape::Clear);
        assert_eq!(Rail::Search.escape(""), FieldEscape::LeaveContents);
        assert_eq!(Rail::Files.escape(""), FieldEscape::None);
    }
}

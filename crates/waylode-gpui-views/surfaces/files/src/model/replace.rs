// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Replacing what the find bar found. Ported from
//! `src/lib/files/editing/replace.ts`.

use std::ops::Range;

use fancy_regex::{Captures, Regex};

use super::line_search::{build_matcher, find_in, LineMatch, SearchOptions};

pub const MAX_REPLACEMENTS: usize = 100_000;
pub const REPLACE_MAX_MILLIS: u64 = 2_000;

/// Text to put in place of a range of bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub range: Range<usize>,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplacedAll {
    /// One change over everything that changed, so one undo takes it back.
    pub edit: Option<Replacement>,
    pub count: usize,
    pub truncated: bool,
}

/// Fills in `$1`, `$&`, `$$`, `$<name>`, `\n`, `\t` and `\\`.
pub fn expand_template(template: &str, found: &Captures, names: &[String]) -> String {
    let group = |n: usize| found.get(n).map_or("", |it| it.as_str());
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find(['\\', '$']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let after = &rest[1..];
        let next = after.chars().next();
        let used = match (rest.as_bytes()[0], next) {
            (b'\\', Some('n')) => {
                out.push('\n');
                2
            }
            (b'\\', Some('t')) => {
                out.push('\t');
                2
            }
            (b'\\', Some('\\')) => {
                out.push('\\');
                2
            }
            (b'$', Some('$')) => {
                out.push('$');
                2
            }
            (b'$', Some('&')) => {
                out.push_str(group(0));
                2
            }
            (b'$', Some(first @ '0'..='9')) => {
                let digits = after.bytes().take(2).take_while(u8::is_ascii_digit).count();
                let whole: usize = after[..digits].parse().unwrap_or(0);
                let first = first as usize - '0' as usize;
                if (1..found.len()).contains(&whole) {
                    out.push_str(group(whole));
                    1 + digits
                } else if digits == 2 && (1..found.len()).contains(&first) {
                    out.push_str(group(first));
                    2
                } else {
                    out.push_str(&rest[..1 + digits]);
                    1 + digits
                }
            }
            (b'$', Some('<')) => match after.find('>') {
                Some(end) if !names.is_empty() => {
                    let name = &after[1..end];
                    out.push_str(found.name(name).map_or("", |it| it.as_str()));
                    end + 2
                }
                _ => {
                    out.push('$');
                    1
                }
            },
            _ => {
                out.push_str(&rest[..1]);
                1
            }
        };
        rest = &rest[used..];
    }
    out + rest
}

fn replacement_for(
    line: &str,
    found: LineMatch,
    matcher: &Regex,
    template: &str,
    regex: bool,
) -> String {
    if !regex {
        return template.into();
    }
    let names: Vec<String> = matcher
        .capture_names()
        .flatten()
        .map(str::to_string)
        .collect();
    match matcher.captures_from_pos(line, found.start) {
        Ok(Some(it)) if it.get(0).is_some_and(|all| all.start() == found.start) => {
            expand_template(template, &it, &names)
        }
        _ => template.into(),
    }
}

/// Replaces one match; `None` when the text no longer has it there.
pub fn replace_match(
    line: &str,
    found: LineMatch,
    query: &str,
    template: &str,
    options: SearchOptions,
) -> Option<Replacement> {
    let matcher = build_matcher(query, options)?;
    let range = found.start..found.start + found.len;
    let mut now = Vec::new();
    super::line_search::matches_in_line(line, &matcher, found.line, &mut now, usize::MAX);
    now.contains(&found).then(|| Replacement {
        range,
        text: replacement_for(line, found, &matcher, template, options.regex),
    })
}

pub fn replace_all(text: &str, query: &str, template: &str, options: SearchOptions) -> ReplacedAll {
    let Some(matcher) = build_matcher(query, options) else {
        return ReplacedAll::default();
    };
    let lines: Vec<&str> = text.split('\n').collect();
    let bounded = SearchOptions {
        max_matches: options.max_matches.or(Some(MAX_REPLACEMENTS)),
        max_millis: options.max_millis.or(Some(REPLACE_MAX_MILLIS)),
        ..options
    };
    let found = find_in(&lines, query, bounded);
    let (Some(first), Some(last)) = (found.matches.first(), found.matches.last()) else {
        return ReplacedAll {
            truncated: found.truncated,
            ..Default::default()
        };
    };
    let mut starts = Vec::with_capacity(lines.len());
    let mut at = 0;
    for line in &lines {
        starts.push(at);
        at += line.len() + 1;
    }
    let from = starts[first.line] + first.start;
    let to = starts[last.line] + last.start + last.len;
    let mut out = String::new();
    let mut read = from;
    for it in &found.matches {
        let start = starts[it.line] + it.start;
        out.push_str(&text[read..start]);
        out.push_str(&replacement_for(
            lines[it.line],
            *it,
            &matcher,
            template,
            options.regex,
        ));
        read = start + it.len;
    }
    ReplacedAll {
        edit: Some(Replacement {
            range: from..to,
            text: out,
        }),
        count: found.matches.len(),
        truncated: found.truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(
        text: &str,
        query: &str,
        template: &str,
        options: SearchOptions,
    ) -> (String, usize, bool) {
        let result = replace_all(text, query, template, options);
        let mut text = text.to_string();
        if let Some(edit) = result.edit {
            text.replace_range(edit.range, &edit.text);
        }
        (text, result.count, result.truncated)
    }

    const REGEX: SearchOptions = SearchOptions {
        case_sensitive: false,
        regex: true,
        whole_word: false,
        max_matches: None,
        max_millis: None,
    };

    #[test]
    fn replaces_what_the_find_bar_counts_literally_unless_asked() {
        let plain = SearchOptions::default();
        assert_eq!(
            all("a.b a.b\naxb", "a.b", "$1", plain),
            ("$1 $1\naxb".into(), 2, false)
        );
        let sensitive = SearchOptions {
            case_sensitive: true,
            ..plain
        };
        assert_eq!(all("Foo foo", "foo", "x", sensitive).0, "Foo x");
    }

    #[test]
    fn fills_in_groups_names_the_whole_match_and_escapes() {
        assert_eq!(all("ab-cd", "(\\w+)-(\\w+)", "$2-$1", REGEX).0, "cd-ab");
        assert_eq!(
            all("ab", "(?<x>a)b", "[$<x>|$&|$$1|$9]", REGEX).0,
            "[a|ab|$1|$9]"
        );
        assert_eq!(all("ab", "(a)b", "$10\\n\\t\\\\n", REGEX).0, "a0\n\t\\n");
        assert_eq!(all("ac", "(a)(b)?c", "$1$2.", REGEX).0, "a.");
        assert_eq!(all("ab cb", "(?<=a)(b)", "<$1>", REGEX).0, "a<b> cb");
    }

    #[test]
    fn does_nothing_for_a_refused_pattern_or_an_empty_match() {
        assert_eq!(all("aaaa", "(a+)+", "x", REGEX), ("aaaa".into(), 0, false));
        assert_eq!(all("abc", "x*", "-", REGEX).1, 0);
    }

    #[test]
    fn says_when_a_bound_stopped_it() {
        let options = SearchOptions {
            max_matches: Some(3),
            ..Default::default()
        };
        assert_eq!(all("aaaaa", "a", "b", options), ("bbbaa".into(), 3, true));
    }

    #[test]
    fn replaces_one_match_and_refuses_one_that_is_gone() {
        let second = find_in(&["x", "foo foo"], "f(oo)", REGEX).matches[1];
        let edit = replace_match("foo foo", second, "f(oo)", "b$1!", REGEX).unwrap();
        assert_eq!(
            edit,
            Replacement {
                range: 4..7,
                text: "boo!".into()
            }
        );
        let gone = LineMatch {
            line: 0,
            start: 0,
            len: 3,
        };
        assert_eq!(
            replace_match("bar", gone, "foo", "x", SearchOptions::default()),
            None
        );
    }
}

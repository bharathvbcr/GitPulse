// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What differs between two lines, and the two sides of a conflict next to each
//! other. From `wordDiff.ts` and `conflictPresentation.ts`.

use std::ops::Range;

const MAX_TOKENS: usize = 500;
const MAX_LINE: usize = 50_000;
const MAX_COMPARED: usize = 40_000;
const MAX_ROWS: usize = 200;
const MAX_PAIR: usize = 2000;

/// A line with the parts that the other side does not have.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marked {
    pub text: String,
    pub changed: Vec<Range<usize>>,
}

impl Marked {
    fn whole(text: &str) -> Self {
        let changed = if text.is_empty() {
            Vec::new()
        } else {
            std::iter::once(0..text.len()).collect()
        };
        Self {
            text: text.into(),
            changed,
        }
    }
}

/// Runs of word characters and of everything else. The last token takes the
/// rest of a line with too many.
fn tokens(line: &str) -> Vec<&str> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(first) = rest.chars().next() {
        if out.len() >= MAX_TOKENS {
            out.push(rest);
            break;
        }
        let word = is_word(first);
        let end = rest.find(|c| is_word(c) != word).unwrap_or(rest.len());
        let (token, after) = rest.split_at(end);
        out.push(token);
        rest = after;
    }
    out
}

pub fn word_diff(old: &str, new: &str) -> (Marked, Marked) {
    if old == new {
        let same = Marked {
            text: old.into(),
            changed: Vec::new(),
        };
        return (same.clone(), same);
    }
    if old.len().max(new.len()) > MAX_LINE {
        return (Marked::whole(old), Marked::whole(new));
    }
    let (a, b) = (tokens(old), tokens(new));
    let width = b.len() + 1;
    let mut common = vec![0u16; (a.len() + 1) * width];
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            common[i * width + j] = if a[i - 1] == b[j - 1] {
                common[(i - 1) * width + j - 1] + 1
            } else {
                common[(i - 1) * width + j].max(common[i * width + j - 1])
            };
        }
    }
    let (mut same_a, mut same_b) = (vec![false; a.len()], vec![false; b.len()]);
    let (mut i, mut j) = (a.len(), b.len());
    while i > 0 && j > 0 {
        if a[i - 1] == b[j - 1] {
            (i, j) = (i - 1, j - 1);
            (same_a[i], same_b[j]) = (true, true);
        } else if common[i * width + j - 1] >= common[(i - 1) * width + j] {
            j -= 1;
        } else {
            i -= 1;
        }
    }
    (mark(old, &a, &same_a), mark(new, &b, &same_b))
}

fn mark(line: &str, tokens: &[&str], same: &[bool]) -> Marked {
    let mut changed: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    for (token, same) in tokens.iter().zip(same) {
        let end = at + token.len();
        match changed.last_mut() {
            _ if *same => {}
            Some(last) if last.end == at => last.end = end,
            _ => changed.push(at..end),
        }
        at = end;
    }
    Marked {
        text: line.into(),
        changed,
    }
}

/// Both sides line by line, or `None` for a block so large that it is shown as
/// plain text.
pub fn rows(ours: &str, theirs: &str) -> Option<Vec<(Marked, Marked)>> {
    if ours.len() + theirs.len() > MAX_COMPARED {
        return None;
    }
    let (left, right): (Vec<_>, Vec<_>) =
        (ours.split('\n').collect(), theirs.split('\n').collect());
    let count = left.len().max(right.len());
    if count > MAX_ROWS {
        return None;
    }
    let line = |side: &[&str], at: usize| side.get(at).copied().unwrap_or("").to_string();
    let pairs = (0..count).map(|at| {
        let (a, b) = (line(&left, at), line(&right, at));
        if a.len() + b.len() <= MAX_PAIR {
            word_diff(&a, &b)
        } else {
            (Marked::whole(&a), Marked::whole(&b))
        }
    });
    Some(pairs.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(line: &Marked) -> Vec<&str> {
        line.changed
            .iter()
            .map(|range| &line.text[range.clone()])
            .collect()
    }

    #[test]
    fn only_the_changed_words_are_marked() {
        let (old, new) = word_diff("const interval = 5000;", "const interval = 2500;");
        assert_eq!((parts(&old), parts(&new)), (vec!["5000"], vec!["2500"]));
        let (old, new) = word_diff("same", "same");
        assert!(old.changed.is_empty() && new.changed.is_empty());
        let (old, new) = word_diff("", "new");
        assert!(old.changed.is_empty());
        assert_eq!(parts(&new), ["new"]);
        let (old, new) = word_diff("foo(a, b)", "foo(a, c, b)");
        assert!(old.changed.is_empty());
        assert_eq!(new.changed.iter().map(|r| r.len()).sum::<usize>(), 3);
    }

    #[test]
    fn a_line_with_very_many_words_keeps_its_end() {
        let old = "a ".repeat(2000);
        let new = format!("{old}b");
        let (old, new) = word_diff(&old, &new);
        assert_eq!((old.text.len(), new.text.len()), (4000, 4001));
        assert_eq!(new.changed.last().unwrap().end, 4001);
        let long = "x".repeat(MAX_LINE + 1);
        let changed = word_diff(&long, "y").0.changed;
        assert_eq!((changed.len(), &changed[0]), (1, &(0..MAX_LINE + 1)));
    }

    #[test]
    fn both_complete_sides_survive_the_comparison() {
        for (ours, theirs) in [
            ("const interval = 5000;", "const interval = 2500;"),
            ("", "new line\n"),
            ("a\n\nλ🦀", "a\nchanged"),
            ("heading\n=======", "heading\ntext"),
        ] {
            let rows = rows(ours, theirs).unwrap();
            let side = |text: &str, pick: fn(&(Marked, Marked)) -> &Marked| {
                let lines = text.split('\n').count();
                let lines: Vec<_> = rows
                    .iter()
                    .take(lines)
                    .map(|r| pick(r).text.clone())
                    .collect();
                lines.join("\n")
            };
            assert_eq!(side(ours, |r| &r.0), ours);
            assert_eq!(side(theirs, |r| &r.1), theirs);
        }
    }

    #[test]
    fn large_lines_and_blocks_are_not_compared_by_word() {
        let (ours, theirs) = ("a".repeat(2001), "b".repeat(2001));
        assert_eq!(
            rows(&ours, &theirs).unwrap(),
            [(Marked::whole(&ours), Marked::whole(&theirs))]
        );
        assert_eq!(rows(&"x".repeat(40_001), ""), None);
        assert_eq!(rows(&"x\n".repeat(200), ""), None);
        assert_eq!(rows(&vec!["x"; 200].join("\n"), "").unwrap().len(), 200);
    }
}

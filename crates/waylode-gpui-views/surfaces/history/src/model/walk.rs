// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Says in a bounded line why a walk of the code graph is not complete.
//! Ported from `src/lib/codeintel/walkIncomplete.ts`: the same reason given for
//! many starting points is said once, its numbers as a range.

pub const MAX_CHARS: usize = 720;
/// The largest whole number the web view counts exactly; beyond it the two
/// would merge numbers differently.
const MAX_SAFE: u64 = 9_007_199_254_740_991;
const DASH: char = '\u{2013}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    least: u64,
    most: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Part<'a> {
    Text(&'a str),
    /// `None` is a number too large to compare.
    Number(Option<Slot>),
}

fn parts(clause: &str) -> Vec<Part<'_>> {
    let digits =
        |text: &str| text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let number = |text: &str| text.parse::<u64>().ok().filter(|n| *n <= MAX_SAFE);
    let mut out = Vec::new();
    let mut rest = clause;
    while !rest.is_empty() {
        let first = digits(rest);
        if first == 0 {
            let end = rest
                .find(|c: char| c.is_ascii_digit())
                .unwrap_or(rest.len());
            out.push(Part::Text(&rest[..end]));
            rest = &rest[end..];
            continue;
        }
        let (a, after) = rest.split_at(first);
        let second = after.strip_prefix(DASH).map_or(0, digits);
        if second > 0 {
            let after = &after[DASH.len_utf8()..];
            let b = &after[..second];
            out.push(Part::Number(number(a).zip(number(b)).map(|(a, b)| Slot {
                least: a.min(b),
                most: a.max(b),
            })));
            rest = &after[second..];
        } else {
            out.push(Part::Number(number(a).map(|n| Slot { least: n, most: n })));
            rest = after;
        }
    }
    out
}

fn template(clause: &str, mark: &str) -> String {
    parts(canonical(clause).0)
        .iter()
        .map(|part| match part {
            Part::Text(text) => *text,
            Part::Number(_) => mark,
        })
        .collect()
}

fn slots(clause: &str) -> Option<Vec<Slot>> {
    parts(canonical(clause).0)
        .into_iter()
        .filter_map(|part| match part {
            Part::Text(_) => None,
            Part::Number(slot) => Some(slot),
        })
        .collect()
}

/// Takes " (12 seeds)" or " (3 similar)" off the end, and its number.
fn counted<'a>(text: &'a str, word: &str) -> Option<(&'a str, u64)> {
    let inner = text.trim_end().strip_suffix(')')?;
    let (before, count) = inner.rsplit_once('(')?;
    let (number, unit) = count.split_once(char::is_whitespace)?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    unit.trim_start()
        .eq_ignore_ascii_case(word)
        .then(|| (before.trim_end(), number.parse().unwrap_or(1)))
}

/// The clause without its count, and how many it already stands for.
fn canonical(clause: &str) -> (&str, u64) {
    let seeds = counted(clause, "seeds");
    let rest = seeds.map_or(clause, |(rest, _)| rest);
    let similar = counted(rest, "similar");
    let weight = seeds.or(similar).map_or(1, |(_, count)| count);
    let weight = if weight == 0 || weight > MAX_SAFE {
        1
    } else {
        weight
    };
    (similar.map_or(rest, |(rest, _)| rest).trim(), weight)
}

struct Group {
    key: String,
    first: String,
    count: u64,
    template: String,
    slots: Option<Vec<Slot>>,
    identical: bool,
}

impl Group {
    fn new(key: String, clause: &str) -> Self {
        Self {
            key,
            first: clause.to_string(),
            count: canonical(clause).1,
            template: template(clause, "\0"),
            slots: slots(clause),
            identical: true,
        }
    }

    fn take(&mut self, clause: &str) {
        let (base, weight) = canonical(clause);
        if base == canonical(&self.first).0 {
            self.count = self.count.max(weight);
            return;
        }
        self.count += weight;
        self.identical = false;
        let other = slots(clause).filter(|_| template(clause, "\0") == self.template);
        self.slots = self.slots.take().zip(other).and_then(|(mine, other)| {
            (mine.len() == other.len()).then(|| {
                mine.iter()
                    .zip(&other)
                    .map(|(a, b)| Slot {
                        least: a.least.min(b.least),
                        most: a.most.max(b.most),
                    })
                    .collect()
            })
        });
    }

    fn text(&self) -> String {
        let (base, weight) = canonical(&self.first);
        if self.identical {
            return if self.count > 1 && weight != self.count {
                format!("{base} ({} seeds)", self.count)
            } else {
                self.first.clone()
            };
        }
        let counted = |text: String, unit: &str| {
            if self.count > 1 {
                format!("{text} ({} {unit})", self.count)
            } else {
                text
            }
        };
        let Some(slots) = &self.slots else {
            return counted(base.to_string(), "similar");
        };
        let mut slots = slots.iter();
        let merged = parts(base)
            .into_iter()
            .map(|part| match part {
                Part::Text(text) => text.to_string(),
                Part::Number(_) => slots.next().map_or_else(String::new, |slot| {
                    if slot.least == slot.most {
                        slot.least.to_string()
                    } else {
                        format!("{}{DASH}{}", slot.least, slot.most)
                    }
                }),
            })
            .collect();
        counted(merged, "seeds")
    }
}

fn clauses(part: &str) -> Vec<String> {
    let spaced = part.split_whitespace().collect::<Vec<_>>().join(" ");
    spaced
        .split('·')
        .flat_map(|piece| piece.split("; "))
        .map(str::trim)
        .filter(|clause| clause.contains(char::is_alphanumeric))
        .map(str::to_string)
        .collect()
}

/// The reasons as one line of at most `most` characters, or `None` when none
/// was given.
pub fn summarize(reasons: &[&str], most: usize) -> Option<String> {
    let mut groups: Vec<Group> = Vec::new();
    for clause in reasons.iter().flat_map(|reason| clauses(reason)) {
        let key = template(&clause, "#").to_lowercase();
        match groups.iter_mut().find(|group| group.key == key) {
            Some(group) => group.take(&clause),
            None => groups.push(Group::new(key, &clause)),
        }
    }
    let said: Vec<String> = groups.iter().map(Group::text).collect();
    (!said.is_empty()).then(|| bounded(&said, most.max(1)))
}

fn size(text: &str) -> usize {
    text.chars().count()
}

/// The text cut to `most` characters, the last one an ellipsis.
pub fn clip(text: &str, most: usize) -> String {
    if size(text) <= most {
        return text.to_string();
    }
    let kept: String = text.chars().take(most.max(1) - 1).collect();
    format!("{kept}…")
}

fn bounded(said: &[String], most: usize) -> String {
    let full = said.join("; ");
    if size(&full) <= most {
        return full;
    }
    let omitted = |count: usize| format!("; {count} more distinct qualification(s) omitted");
    let mut kept = String::new();
    for (at, next) in said.iter().enumerate() {
        let left = said.len() - at - 1;
        let suffix = if left > 0 {
            omitted(left)
        } else {
            String::new()
        };
        let candidate = if kept.is_empty() {
            next.clone()
        } else {
            format!("{kept}; {next}")
        };
        if size(&candidate) + size(&suffix) <= most {
            kept = candidate;
            continue;
        }
        if at == 0 {
            let room = most.saturating_sub(size(&suffix)).max(1);
            return clip(&(clip(next, room) + &suffix), most);
        }
        return clip(&(kept + &omitted(said.len() - at)), most);
    }
    clip(&kept, most)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COVERAGE: &str = "28637 of 69195 unresolved attribution site(s) have no indexed target after excluding 40548 known builtin, runtime-global, and external-import site(s); these repository-wide counts are not specific to this target, so this answer may omit callers or dependencies";

    fn walk(unrecorded: usize) -> String {
        format!("the walk did not complete: stopped at depth 10, {unrecorded} traversed edges unrecorded; the result is a lower bound, not the full blast radius; {COVERAGE}")
    }
    fn say(reasons: &[String]) -> String {
        let reasons: Vec<&str> = reasons.iter().map(String::as_str).collect();
        summarize(&reasons, MAX_CHARS).unwrap()
    }
    fn times(text: &str, part: &str) -> usize {
        text.matches(part).count()
    }

    #[test]
    fn nothing_said_is_nothing() {
        assert_eq!(summarize(&[], MAX_CHARS), None);
        assert_eq!(summarize(&["", "   ", " · ", "; "], MAX_CHARS), None);
        assert_eq!(
            summarize(&["unattributed calls"], MAX_CHARS).as_deref(),
            Some("unattributed calls")
        );
    }

    #[test]
    fn the_same_reason_is_said_once_without_a_count() {
        let text = say(&vec![COVERAGE.to_string(); 179]);
        assert_eq!(times(&text, "repository-wide counts"), 1);
        assert!(!text.contains("seeds"));
    }

    #[test]
    fn numbers_fold_into_a_range() {
        let text = say(&(0..25).map(|i| walk(700 + i * 500)).collect::<Vec<_>>());
        assert!(size(&text) < MAX_CHARS);
        assert_eq!(times(&text, "the walk did not complete"), 1);
        for part in ["700–12700", "25 seeds", "stopped at depth 10"] {
            assert!(text.contains(part), "{part} in {text}");
        }
        let many = say(&(1..=500).map(walk).collect::<Vec<_>>());
        assert!(many.contains("500 seeds") && many.contains("1–500"));
    }

    #[test]
    fn a_joined_line_and_an_earlier_summary_fold_again() {
        let blob = (0..12)
            .map(|i| walk(100 + i))
            .collect::<Vec<_>>()
            .join(" · ");
        assert!(say(&[blob]).contains("12 seeds"));
        let first = say(&(0..8).map(|i| walk(80 + i)).collect::<Vec<_>>());
        assert_eq!(say(std::slice::from_ref(&first)), first);
        assert_eq!(say(&[first.clone(), first.clone()]), first);
        let prior = say(&(0..10).map(|i| walk(100 + i)).collect::<Vec<_>>());
        let more = say(&[prior, walk(5000)]);
        assert!(more.contains("11 seeds") && more.contains("100–5000"));
    }

    #[test]
    fn different_reasons_are_all_kept() {
        let text = summarize(&["parse loss", "depth capped", "parse loss"], MAX_CHARS).unwrap();
        assert_eq!(text, "parse loss; depth capped");
        let odd = summarize(
            &[" · a; ; b · ", "a", "café 12", "café 99", "\n\tb\n"],
            MAX_CHARS,
        )
        .unwrap();
        assert!(odd.contains("café 12–99"), "{odd}");
        let weighted = summarize(&["depth capped", "depth capped (10 seeds)"], MAX_CHARS).unwrap();
        assert_eq!(weighted, "depth capped (10 seeds)");
    }

    #[test]
    fn numbers_too_large_to_compare_are_not_a_range() {
        let a = "overflow 9007199254740993 traversed";
        let b = "overflow 9007199254740994 traversed";
        let text = summarize(&[a, b], MAX_CHARS).unwrap();
        assert!(text.contains("2 similar") && !text.contains(DASH), "{text}");
        let more = summarize(&[&text, "overflow 9007199254740995 traversed"], MAX_CHARS).unwrap();
        assert!(more.contains("3 similar"), "{more}");
        assert_eq!(times(&more, "overflow"), 1);
    }

    #[test]
    fn never_passes_its_budget_and_says_what_it_left_out() {
        let huge = format!("qualification {}", "x".repeat(8_000));
        let text = summarize(&[&huge], 80).unwrap();
        assert!(size(&text) <= 80 && text.ends_with('…'));
        let many: Vec<String> = (0..40u8)
            .map(|i| {
                let letters = [b'A' + i % 26, b'A' + i / 26];
                format!(
                    "unique {} {}",
                    String::from_utf8_lossy(&letters),
                    "z".repeat(40)
                )
            })
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let text = summarize(&many, 200).unwrap();
        assert!(size(&text) <= 200 && text.contains("more distinct qualification(s) omitted"));
        assert!(size(&summarize(&many, 25).unwrap()) <= 25);
        assert_eq!(clip("😀xxxx", 3), "😀x…");
    }
}

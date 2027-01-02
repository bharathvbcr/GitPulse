// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What DevMap's preview can and cannot say about staged files. Ports of
//! `previewSummary.ts`, `previewNormalize.ts` and `walkIncomplete.ts` in
//! `src/lib/codeintel`.
//!
//! A preview that did not run, or did not finish, never reads as "nothing
//! breaks".

use serde_json::Value;
use waylode_gpui_views::kit::format::grouped;
use waylode_gpui_views::kit::widgets::Tone;

use crate::wire::{PreviewFileResult, PreviewOutcome};

/// Files asked about at once. The rest are named as not previewed.
pub const FANOUT: usize = 16;
const OMITTED: &str = "preview fan-out capped; this file was not previewed";
const SUMMARY_MAX: usize = 720;
const TOOLTIP_MAX: usize = 480;
const GLANCE_MAX: usize = 72;
const CLAUSE_MAX: usize = 96;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub available: bool,
    pub reason: Option<String>,
    pub parse_status: String,
    pub degraded: Option<String>,
    pub compared_against: String,
    pub indexed: bool,
    pub delta: bool,
    pub bodies_not_compared: u64,
    pub ambiguous_callers: u64,
    pub broken_total: u64,
    pub broken_shown: u64,
    pub broken_truncated: bool,
    pub walk_incomplete: Option<String>,
    pub unreliable: bool,
    pub clean: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Breaks,
    Unreliable,
    Clean,
    Unavailable,
}

impl Mark {
    pub fn tone(self) -> Tone {
        match self {
            Self::Breaks => Tone::Danger,
            Self::Clean => Tone::Ok,
            Self::Unreliable | Self::Unavailable => Tone::Warn,
        }
    }
}

fn is_unreliable(parse_status: &str) -> bool {
    let status = parse_status.to_lowercase();
    ["fallback", "unreadable", "error", "unknown"]
        .iter()
        .any(|word| status.contains(word))
}

fn text(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

impl File {
    pub fn new(result: &PreviewFileResult) -> Self {
        let report = result.report.as_ref().filter(|report| report.is_object());
        let none = Value::Null;
        let read = report.unwrap_or(&none);
        let broken = &read["broken_callers"];
        let count = |value: &Value| value.as_u64().unwrap_or(0);
        let resolution = &broken["resolution"];
        // The command answers with a resolution; the service with a flag.
        let broken_available = if resolution.is_object() {
            resolution.get("Available").is_some()
        } else {
            broken["available"].as_bool() == Some(true)
        };
        let available = result.available && report.is_some();
        let degraded = text(read, "degraded_reason");
        let parse_status = text(read, "parse_status").unwrap_or_else(|| {
            if report.is_some() {
                "Unknown".into()
            } else {
                "Unavailable".into()
            }
        });
        let indexed = read["file_is_indexed"].as_bool() == Some(true);
        let delta = read["delta_available"].as_bool() == Some(true);
        let walk = text(broken, "walk_incomplete").and_then(|walk| summarize(&walk, SUMMARY_MAX));
        let broken_total = count(&broken["total"]);
        let broken_truncated = broken["truncated"].as_bool() == Some(true);
        let bodies_not_compared = count(&read["bodies_not_compared"]);
        let unreliable = !available
            || is_unreliable(&parse_status)
            || degraded.is_some()
            || !indexed
            || !delta
            || !broken_available;
        Self {
            path: result.file_path.clone(),
            available,
            reason: if available {
                result.reason.clone()
            } else {
                Some(
                    result
                        .reason
                        .clone()
                        .unwrap_or_else(|| "preview unavailable".into()),
                )
            },
            parse_status,
            degraded,
            compared_against: text(read, "compared_against").unwrap_or_else(|| "—".into()),
            indexed,
            delta,
            bodies_not_compared,
            ambiguous_callers: count(&read["ambiguous_callers"]),
            broken_total,
            broken_shown: count(&broken["shown"]),
            broken_truncated,
            clean: !unreliable
                && broken_total == 0
                && bodies_not_compared == 0
                && !broken_truncated
                && walk.is_none(),
            walk_incomplete: walk,
            unreliable,
        }
    }

    pub fn mark(&self) -> Mark {
        if !self.available {
            Mark::Unavailable
        } else if self.unreliable {
            Mark::Unreliable
        } else if self.broken_total > 0 {
            Mark::Breaks
        } else if self.clean {
            Mark::Clean
        } else {
            Mark::Unreliable
        }
    }

    /// The whole story, for a tooltip.
    pub fn title(&self) -> String {
        let walk = self
            .walk_incomplete
            .as_deref()
            .and_then(|walk| summarize(walk, TOOLTIP_MAX))
            .map(|walk| format!("walk incomplete: {walk}"));
        let title = match self.mark() {
            Mark::Unavailable => format!(
                "Preview unavailable: {}",
                self.reason.as_deref().unwrap_or("unknown")
            ),
            Mark::Unreliable if self.unreliable => {
                let mut facts = vec![
                    format!("parse={}", self.parse_status),
                    format!("indexed={}", self.indexed),
                    format!("delta={}", self.delta),
                    format!("against={}", self.compared_against),
                ];
                facts.extend(self.degraded.as_ref().map(|why| format!("degraded: {why}")));
                facts.extend(walk);
                format!(
                    "Preview unreliable — not \"nothing breaks\". {}",
                    facts.join("; ")
                )
            }
            Mark::Unreliable => format!(
                "Preview incomplete — not \"nothing breaks\". {}",
                walk.unwrap_or_else(|| if self.broken_truncated {
                    "the broken-caller list was truncated".into()
                } else {
                    format!("{} body/bodies were not compared", self.bodies_not_compared)
                })
            ),
            Mark::Breaks => format!(
                "{} broken caller(s) (showing {}{})",
                self.broken_total,
                self.broken_shown,
                if self.broken_truncated {
                    ", truncated"
                } else {
                    ""
                }
            ),
            Mark::Clean => "No broken callers detected for a reliable parse".into(),
        };
        clip(&title, TOOLTIP_MAX)
    }

    /// A few words for the row.
    pub fn glance(&self) -> String {
        let short = |why: &str| first_clause(why).unwrap_or_else(|| clip(why, GLANCE_MAX));
        let many = |count: u64, one: &str, more: &str| {
            format!("{} {}", grouped(count), if count == 1 { one } else { more })
        };
        if !self.available {
            return match self.reason.as_deref() {
                Some(why) if !why.is_empty() => format!("not previewed — {}", short(why)),
                _ => "not previewed".into(),
            };
        }
        if let Some(why) = &self.degraded {
            return short(why);
        }
        if !self.indexed {
            return "not in the index — callers unknown".into();
        }
        if is_unreliable(&self.parse_status) {
            let status = self.parse_status.trim().to_lowercase();
            return format!("couldn't be parsed ({})", clip(&status, 24));
        }
        if !self.delta {
            return "no before/after to compare".into();
        }
        if self.broken_total > 0 {
            let least = if self.broken_truncated {
                "at least "
            } else {
                ""
            };
            let callers = many(self.broken_total, "caller", "callers");
            return format!("{least}{callers} would break");
        }
        if self.walk_incomplete.is_some() {
            return "search did not finish — cannot say it is clean".into();
        }
        if self.bodies_not_compared > 0 {
            return format!(
                "{} not compared",
                many(self.bodies_not_compared, "body", "bodies")
            );
        }
        if self.ambiguous_callers > 0 {
            return many(
                self.ambiguous_callers,
                "ambiguous caller",
                "ambiguous callers",
            );
        }
        if self.clean {
            return "no callers break".into();
        }
        "incomplete — cannot claim it is safe".into()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub files: Vec<File>,
    pub reason: Option<String>,
    pub headline: String,
    /// Whether the headline is something to look at.
    pub warns: bool,
}

impl Summary {
    /// `skipped` are staged files that were not asked about at all.
    pub fn new(outcome: &PreviewOutcome, skipped: &[String]) -> Self {
        let mut files: Vec<File> = outcome.files.iter().map(File::new).collect();
        files.extend(skipped.iter().map(|path| {
            File::new(&PreviewFileResult {
                file_path: path.clone(),
                reason: Some(OMITTED.into()),
                ..Default::default()
            })
        }));
        let count = |test: fn(&File) -> bool| files.iter().filter(|file| test(file)).count();
        let omitted = skipped.len() + outcome.files_omitted;
        let total = files.len().max(outcome.files_total + skipped.len());
        let broken: u64 = files.iter().map(|file| file.broken_total).sum();
        let (unreliable, unavailable) = (count(|f| f.unreliable), count(|f| !f.available));
        let reason = outcome.reason.clone().filter(|reason| !reason.is_empty());
        let headline = match &reason {
            Some(why) if files.is_empty() => {
                format!("Preview failed — not a clean bill of health ({why})")
            }
            _ if files.is_empty() => "No staged files to preview".into(),
            _ if outcome.cancelled => {
                "Preview canceled before every staged file finished".into()
            }
            _ if omitted > 0 => format!(
                "Preview fan-out capped: {omitted} of {total} file(s) not previewed — not a clean bill of health"
            ),
            _ if unavailable == files.len() => {
                "Couldn't preview staged changes — not a clean bill of health".into()
            }
            _ if unreliable > 0 && broken == 0 => format!(
                "{unreliable} file(s) have an unreliable preview — do not treat as \"nothing breaks\""
            ),
            _ if broken > 0 => format!(
                "{broken} broken caller(s) across {} file(s)",
                count(|f| f.broken_total > 0)
            ),
            _ if count(|f| f.clean) == files.len() => {
                "No broken callers detected for staged changes".into()
            }
            _ => "Preview incomplete — cannot claim staged changes are safe".into(),
        };
        Self {
            warns: unreliable > 0 || broken > 0 || files.is_empty(),
            files,
            reason,
            headline,
        }
    }

    /// The preview could not be asked for.
    pub fn failed(why: &str) -> Self {
        Self::new(
            &PreviewOutcome {
                reason: Some(why.to_string()),
                ..Default::default()
            },
            &[],
        )
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max.max(1) - 1).collect();
    format!("{cut}…")
}

/// The engine joins its reasons with `;` and `·`.
fn clauses(text: &str) -> Vec<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.split('·')
        .flat_map(|part| part.split("; "))
        .map(str::trim)
        .filter(|clause| clause.contains(char::is_alphanumeric))
        .map(str::to_string)
        .collect()
}

/// The first reason, whole. Cut in the middle it could say the opposite.
fn first_clause(text: &str) -> Option<String> {
    let clause = clauses(text).into_iter().next()?;
    let clause = clause.trim_end_matches(['.', ';']);
    (clause.chars().count() <= CLAUSE_MAX).then(|| clause.to_string())
}

/// A clause as its words and its numbers, so that repeats can be told.
#[derive(PartialEq)]
struct Shape {
    words: Vec<String>,
    numbers: Vec<(u64, u64)>,
}

impl Shape {
    fn new(clause: &str) -> Self {
        let (mut words, mut numbers) = (vec![String::new()], Vec::new());
        let mut rest = clause;
        while let Some(at) = rest.find(|c: char| c.is_ascii_digit()) {
            let digits = |text: &str| {
                text.find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(text.len())
            };
            let end = at + digits(&rest[at..]);
            let Ok(low) = rest[at..end].parse::<u64>() else {
                break;
            };
            words.last_mut().expect("never empty").push_str(&rest[..at]);
            rest = &rest[end..];
            let mut range = (low, low);
            if let Some(after) = rest.strip_prefix('–') {
                let end = digits(after);
                if let Ok(high) = after[..end].parse::<u64>() {
                    range = (low.min(high), low.max(high));
                    rest = &after[end..];
                }
            }
            numbers.push(range);
            words.push(String::new());
        }
        words.last_mut().expect("never empty").push_str(rest);
        Self { words, numbers }
    }

    fn is_like(&self, other: &Self) -> bool {
        self.words.len() == other.words.len()
            && self
                .words
                .iter()
                .zip(&other.words)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
    }

    fn text(&self) -> String {
        let mut out = self.words[0].clone();
        for ((low, high), words) in self.numbers.iter().zip(&self.words[1..]) {
            if low == high {
                out.push_str(&low.to_string());
            } else {
                out.push_str(&format!("{low}–{high}"));
            }
            out.push_str(words);
        }
        out
    }
}

/// How often a clause already says it was seen, and the clause without that.
fn seeds(clause: &str) -> (&str, u64) {
    for word in [" seeds)", " similar)"] {
        let found = clause
            .strip_suffix(word)
            .and_then(|rest| rest.rsplit_once('('))
            .and_then(|(rest, count)| Some((rest.trim_end(), count.parse().ok()?)));
        if let Some((rest, count @ 1..)) = found {
            return (rest, count);
        }
    }
    (clause, 1)
}

/// Joins a long qualification into its distinct reasons: the same sentence for
/// twenty seeds is said once, with the range of its numbers.
pub fn summarize(text: &str, max: usize) -> Option<String> {
    let mut groups: Vec<(Shape, u64)> = Vec::new();
    for clause in clauses(text) {
        let (clause, count) = seeds(&clause);
        let shape = Shape::new(clause);
        match groups.iter_mut().find(|(known, _)| known.is_like(&shape)) {
            Some((known, seen)) if *known == shape => *seen = (*seen).max(count),
            Some((known, seen)) => {
                *seen += count;
                for (range, other) in known.numbers.iter_mut().zip(&shape.numbers) {
                    *range = (range.0.min(other.0), range.1.max(other.1));
                }
            }
            None => groups.push((shape, count)),
        }
    }
    let parts: Vec<String> = groups
        .iter()
        .map(|(shape, count)| match count {
            1 => shape.text(),
            _ => format!("{} ({count} seeds)", shape.text()),
        })
        .collect();
    let length = |text: &str| text.chars().count();
    let all = parts.join("; ");
    if all.is_empty() {
        return None;
    }
    if length(&all) <= max {
        return Some(all);
    }
    let more = |left: usize| format!("; {left} more distinct qualification(s) omitted");
    for kept in (1..parts.len()).rev() {
        let cut = format!("{}{}", parts[..kept].join("; "), more(parts.len() - kept));
        if length(&cut) <= max {
            return Some(cut);
        }
    }
    let tail = match parts.len() {
        1 => String::new(),
        count => more(count - 1),
    };
    let room = max.saturating_sub(length(&tail)).max(1);
    Some(clip(&format!("{}{tail}", clip(&parts[0], room)), max))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(change: Value) -> Value {
        let mut report = json!({
            "file_path": "src/a.ts",
            "parse_status": "Clean",
            "delta_available": true,
            "file_is_indexed": true,
            "compared_against": "disk",
            "degraded_reason": null,
            "symbols": [],
            "bodies_not_compared": 0,
            "ambiguous_callers": 0,
            "broken_callers": {"available": true, "items": [], "total": 0, "shown": 0, "truncated": false},
        });
        let (Value::Object(into), Value::Object(from)) = (&mut report, change) else {
            unreachable!()
        };
        for (key, value) in from {
            match (into.get_mut(&key), value) {
                (Some(Value::Object(into)), Value::Object(from)) => into.extend(from),
                (_, value) => {
                    into.insert(key, value);
                }
            }
        }
        report
    }

    fn result(change: Value) -> PreviewFileResult {
        PreviewFileResult {
            file_path: "src/a.ts".into(),
            available: true,
            reason: None,
            report: Some(report(change)),
        }
    }

    fn summary(results: Vec<PreviewFileResult>) -> Summary {
        Summary::new(
            &PreviewOutcome {
                available: true,
                files: results,
                ..Default::default()
            },
            &[],
        )
    }

    fn essay() -> String {
        let coverage = "28637 of 69195 unresolved attribution site(s) have no indexed target after excluding 40548 known builtin, runtime-global, and external-import site(s); these repository-wide counts are not specific to this target, so this answer may omit callers or dependencies";
        (1..=20)
            .map(|n| format!("the walk did not complete: stopped at depth 10, {n} traversed edges unrecorded; {coverage}"))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    #[test]
    fn a_resolution_decides_whether_callers_were_looked_for() {
        let of = |resolution: Value| {
            File::new(&result(
                json!({"broken_callers": {"available": null, "resolution": resolution}}),
            ))
        };
        assert!(of(json!({"Available": null})).clean);
        let not = of(json!({"Unavailable": {"reason": "not indexed"}}));
        assert!(not.unreliable && !not.clean);
    }

    #[test]
    fn a_fallback_parse_is_never_clean() {
        let file = result(json!({"parse_status": "Fallback", "delta_available": false}));
        let read = File::new(&file);
        assert!(read.unreliable && !read.clean);
        assert_eq!(read.mark(), Mark::Unreliable);
        assert_eq!(read.glance(), "couldn't be parsed (fallback)");
        let sum = summary(vec![file]);
        assert!(sum.warns && sum.headline.contains("do not treat as"));
    }

    #[test]
    fn a_long_qualification_is_said_once() {
        let file = File::new(&result(
            json!({"broken_callers": {"walk_incomplete": essay()}}),
        ));
        let walk = file.walk_incomplete.clone().unwrap();
        assert!(walk.chars().count() <= SUMMARY_MAX);
        assert_eq!(walk.matches("repository-wide counts").count(), 1);
        assert!(walk.contains("1–20 traversed edges") && walk.contains("(20 seeds)"));
        assert!(file.title().chars().count() <= TOOLTIP_MAX);
        assert!(!file.clean);
        assert!(file.glance().contains("cannot say it is clean"));
    }

    #[test]
    fn folding_twice_changes_nothing() {
        let once = summarize(&essay(), SUMMARY_MAX).unwrap();
        assert_eq!(summarize(&once, SUMMARY_MAX).unwrap(), once);
        assert_eq!(summarize(" · ; ", 10), None);
        let cut = summarize("alpha one; beta two; gamma three", 60).unwrap();
        assert!(cut.chars().count() <= 60);
    }

    #[test]
    fn broken_callers_are_counted_when_the_parse_is_reliable() {
        let sum = summary(vec![result(
            json!({"broken_callers": {"total": 3, "shown": 1, "truncated": true, "walk_incomplete": "partial"}}),
        )]);
        assert_eq!(sum.headline, "3 broken caller(s) across 1 file(s)");
        assert_eq!(sum.files[0].mark(), Mark::Breaks);
        assert_eq!(sum.files[0].glance(), "at least 3 callers would break");
        assert_eq!(sum.files[0].walk_incomplete.as_deref(), Some("partial"));
    }

    #[test]
    fn files_that_were_not_asked_about_are_named() {
        let outcome = PreviewOutcome {
            available: true,
            files: vec![result(json!({}))],
            ..Default::default()
        };
        let sum = Summary::new(&outcome, &["b.ts".into(), "c.ts".into()]);
        assert!(sum.headline.contains("2 of 3") && sum.headline.contains("not a clean bill"));
        assert!(sum.files[1]
            .glance()
            .starts_with("not previewed — preview fan-out capped"));
        let clean = Summary::new(&outcome, &[]);
        assert_eq!(
            clean.headline,
            "No broken callers detected for staged changes"
        );
        assert!(!clean.warns);
    }

    #[test]
    fn a_preview_that_failed_says_so() {
        let sum = Summary::failed("no devmap");
        assert!(sum.warns);
        assert_eq!(
            sum.headline,
            "Preview failed — not a clean bill of health (no devmap)"
        );
        let gone = PreviewFileResult {
            file_path: "a".into(),
            reason: Some("timed out".into()),
            ..Default::default()
        };
        assert!(summary(vec![gone]).headline.starts_with("Couldn't preview"));
    }
}

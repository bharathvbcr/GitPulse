// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Review threads, and the code suggestions written in them.

use super::text::{named_characters, unseen_characters};
use crate::wire::PullRequestReviewThread;

const HUNK_LINES: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkKind {
    Add,
    Del,
    Context,
}

fn hunk_lines(hunk: &str) -> Vec<&str> {
    let text = hunk.strip_suffix('\n').unwrap_or(hunk);
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// The last lines of a thread's hunk, without its header.
pub fn hunk_tail(hunk: &str, most: usize) -> Vec<(HunkKind, &str)> {
    let mut lines = hunk_lines(hunk);
    if lines[0].is_empty() || lines[0].starts_with("@@") {
        lines.remove(0);
    }
    let from = lines.len().saturating_sub(most);
    lines[from..]
        .iter()
        .map(|line| {
            let kind = match line.as_bytes().first() {
                Some(b'+') => HunkKind::Add,
                Some(b'-') => HunkKind::Del,
                _ => HunkKind::Context,
            };
            (kind, *line)
        })
        .collect()
}

pub fn thread_hunk(thread: &PullRequestReviewThread) -> Vec<(HunkKind, &str)> {
    hunk_tail(&thread.diff_hunk, HUNK_LINES)
}

pub fn thread_place(thread: &PullRequestReviewThread) -> String {
    match (thread.line, thread.original_line, thread.start_line) {
        (Some(line), _, Some(start)) if start < line => format!("Lines {start}–{line}"),
        (Some(line), ..) | (None, Some(line), _) => format!("Line {line}"),
        _ => "Whole file".into(),
    }
}

pub fn association_label(association: &str) -> &'static str {
    match association.trim().to_uppercase().as_str() {
        "OWNER" => "Owner",
        "MEMBER" => "Member",
        "COLLABORATOR" => "Collaborator",
        "CONTRIBUTOR" => "Contributor",
        "FIRST_TIME_CONTRIBUTOR" | "FIRST_TIMER" => "First-time contributor",
        _ => "",
    }
}

pub fn hidden_label(reason: &str) -> String {
    let words: Vec<String> = reason
        .to_lowercase()
        .split(['_', '-', ' '])
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect();
    match words.join(" ").as_str() {
        "" | "hidden" => "Hidden on GitHub".into(),
        words => format!("Hidden on GitHub as {words}"),
    }
}

/// A comment's text, with the suggestions in it taken out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Markdown(String),
    /// The lines that replace the commented ones. None: they are removed.
    Suggestion(Vec<String>),
}

fn opening_fence(line: &str) -> Option<(char, usize, String)> {
    let rest = line.trim_start_matches([' ', '\t']);
    if line.len() - rest.len() > 3 {
        return None;
    }
    let mark = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let info = rest.trim_start_matches(mark);
    let len = rest.len() - info.len();
    let info = info.trim_matches([' ', '\t']);
    (len >= 3 && !info.contains(char::is_whitespace)).then(|| (mark, len, info.to_lowercase()))
}

pub fn parse_suggestions(markdown: &str) -> Vec<Segment> {
    fn flush(text: &mut Vec<&str>, out: &mut Vec<Segment>) {
        let joined = text.join("\n");
        if !joined.trim().is_empty() {
            out.push(Segment::Markdown(joined));
        }
        text.clear();
    }
    let normalized = markdown.replace("\r\n", "\n");
    let mut out = Vec::new();
    let mut text: Vec<&str> = Vec::new();
    let mut suggested: Vec<&str> = Vec::new();
    let mut fence: Option<(char, usize, bool)> = None;
    for line in normalized.split('\n') {
        let Some((mark, len, suggestion)) = fence else {
            match opening_fence(line) {
                Some((mark, len, info)) if info == "suggestion" => {
                    fence = Some((mark, len, true));
                    flush(&mut text, &mut out);
                }
                Some((mark, len, _)) => {
                    fence = Some((mark, len, false));
                    text.push(line);
                }
                None => text.push(line),
            }
            continue;
        };
        let closing = line.trim();
        if closing.len() >= len && closing.chars().all(|c| c == mark) {
            fence = None;
            if suggestion {
                let lines = suggested.drain(..).map(str::to_string).collect();
                out.push(Segment::Suggestion(lines));
            } else {
                text.push(line);
            }
        } else if suggestion {
            suggested.push(line);
        } else {
            text.push(line);
        }
    }
    if matches!(fence, Some((_, _, true))) {
        text.push("```suggestion");
        text.append(&mut suggested);
    }
    flush(&mut text, &mut out);
    out
}

fn hunk_numbers(header: &str) -> Option<(u64, u64)> {
    let rest = header.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let start = |text: &str| text.split(',').next()?.parse().ok();
    Some((start(old)?, start(new)?))
}

/// The lines `start..=end` of one side of a hunk, or `None` when it does not
/// hold all of them.
pub fn original_lines(
    hunk: &str,
    start: Option<u64>,
    end: Option<u64>,
    side: &str,
) -> Option<Vec<String>> {
    let end = end.filter(|end| *end >= 1)?;
    if hunk.is_empty() {
        return None;
    }
    let from = start
        .filter(|start| *start >= 1 && *start <= end)
        .unwrap_or(end);
    let left = side.eq_ignore_ascii_case("left");
    let lines = hunk_lines(hunk);
    let on_side = |line: &'_ str| match line.as_bytes().first() {
        Some(b'+') => (!left).then(|| line[1..].to_string()),
        Some(b'-') => left.then(|| line[1..].to_string()),
        Some(b' ') => Some(line[1..].to_string()),
        _ => Some(line.to_string()),
    };
    if let Some((mut old, mut new)) = hunk_numbers(lines[0]) {
        let mut by_line = std::collections::HashMap::new();
        for line in &lines[1..] {
            if line.starts_with("@@") {
                if let Some(next) = hunk_numbers(line) {
                    (old, new) = next;
                }
                continue;
            }
            if line.starts_with('\\') {
                continue;
            }
            if let Some(text) = on_side(line) {
                by_line.insert(if left { old } else { new }, text);
            }
            if !line.starts_with('+') {
                old += 1;
            }
            if !line.starts_with('-') {
                new += 1;
            }
        }
        return (from..=end).map(|at| by_line.remove(&at)).collect();
    }
    let count = usize::try_from(end - from + 1).ok()?;
    let all: Vec<String> = lines
        .iter()
        .filter(|line| !line.starts_with('\\') && !line.starts_with("@@"))
        .filter_map(|line| on_side(line))
        .collect();
    (all.len() >= count).then(|| all[all.len() - count..].to_vec())
}

const LINES_ABOVE: u64 = 3;

/// The lines just above `line`, nearest last, as far as the hunk goes up.
pub fn lines_above(hunk: &str, line: Option<u64>, side: &str) -> Vec<String> {
    let Some(line) = line.filter(|line| *line > 1) else {
        return Vec::new();
    };
    (1..=LINES_ABOVE.min(line - 1))
        .rev()
        .find_map(|wanted| original_lines(hunk, Some(line - wanted), Some(line - 1), side))
        .unwrap_or_default()
}

fn without_line_end(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// Why a suggestion is never applied: it has something in it nobody can see.
pub fn suggestion_refusal(replacement: &[String]) -> Option<String> {
    let found = unseen_characters(replacement.iter().map(|line| without_line_end(line)));
    (!found.is_empty()).then(|| format!("This suggestion contains characters that can't be seen or that change how the text reads ({}), so Waylode won't apply it. If the change is right, type it in yourself.", named_characters(&found)))
}

/// A suggestion, with the lines it must find in the local file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SuggestionTarget {
    pub path: String,
    pub start: u64,
    pub end: u64,
    pub expected: Option<Vec<String>>,
    pub above: Vec<String>,
    pub replacement: Vec<String>,
}

impl SuggestionTarget {
    pub fn place(&self) -> String {
        if self.end > self.start {
            format!("{}:{}-{}", self.path, self.start, self.end)
        } else {
            format!("{}:{}", self.path, self.start)
        }
    }
}

/// The file with the suggestion in it. Refused unless the lines it replaces,
/// and those above them, are still the ones the reviewer saw.
pub fn apply_to_text(content: &str, target: &SuggestionTarget) -> Result<String, String> {
    if target.start < 1 || target.end < target.start {
        return Err("Suggestion does not reference a valid line range.".into());
    }
    if let Some(refusal) = suggestion_refusal(&target.replacement) {
        return Err(refusal);
    }
    let Some(expected) = target.expected.as_ref().filter(|lines| !lines.is_empty()) else {
        return Err("Original diff context is unavailable; apply this suggestion manually.".into());
    };
    if expected.len() as u64 != target.end - target.start + 1 {
        return Err("Original diff context does not match the suggested line range.".into());
    }
    let eol = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing = content.ends_with('\n');
    let normalized = content.replace("\r\n", "\n");
    let body = normalized.strip_suffix('\n').unwrap_or(&normalized);
    let lines: Vec<&str> = if body.is_empty() && !trailing {
        Vec::new()
    } else {
        body.split('\n').collect()
    };
    let (start, end) = (target.start as usize - 1, target.end as usize);
    if end > lines.len() {
        let s = if lines.len() == 1 { "" } else { "s" };
        return Err(format!(
            "Local file has only {} line{s}; cannot apply suggestion at line {end}.",
            lines.len()
        ));
    }
    for (at, expected) in expected.iter().enumerate() {
        if lines[start + at] != without_line_end(expected) {
            return Err(format!(
                "Local line {} no longer matches the pull request diff.",
                start + at + 1
            ));
        }
    }
    let above_matches = start.checked_sub(target.above.len()).is_some_and(|from| {
        target
            .above
            .iter()
            .zip(&lines[from..start])
            .all(|(wanted, line)| without_line_end(wanted) == *line)
    });
    if !above_matches {
        return Err(format!(
            "The lines above line {} are not the ones in the pull request diff.",
            target.start
        ));
    }
    let next: Vec<&str> = lines[..start]
        .iter()
        .copied()
        .chain(target.replacement.iter().map(|line| without_line_end(line)))
        .chain(lines[end..].iter().copied())
        .collect();
    let mut out = next.join(eol);
    if !next.is_empty() && trailing {
        out.push_str(eol);
    }
    Ok(out)
}

/// A path that stays inside the checkout whatever the host does with it.
pub fn is_safe_relative_path(path: &str) -> bool {
    !path.contains('\0')
        && path
            .split(['/', '\\'])
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| line.to_string()).collect()
    }

    fn place(line: Option<u64>, original_line: Option<u64>, start_line: Option<u64>) -> String {
        thread_place(&PullRequestReviewThread {
            line,
            original_line,
            start_line,
            ..Default::default()
        })
    }

    #[test]
    fn a_hunk_is_shown_by_its_end() {
        let mut hunk = "@@ -1,9 +1,9 @@ fn\n".to_string();
        for i in 0..8 {
            hunk.push_str(&format!(" line {i}\n"));
        }
        hunk.push_str("-old\n+new");
        assert_eq!(
            hunk_tail(&hunk, 3),
            [
                (HunkKind::Context, " line 7"),
                (HunkKind::Del, "-old"),
                (HunkKind::Add, "+new")
            ]
        );
        assert!(hunk_tail("", 6).is_empty());
        assert_eq!(
            hunk_tail("@@ -1 +1 @@\r\n+a\r\n", 6),
            [(HunkKind::Add, "+a")]
        );
    }

    #[test]
    fn a_threads_place_is_named() {
        assert_eq!(place(Some(9), Some(4), None), "Line 9");
        assert_eq!(place(Some(9), Some(4), Some(7)), "Lines 7–9");
        assert_eq!(place(Some(9), Some(4), Some(9)), "Line 9");
        assert_eq!(place(None, Some(4), Some(2)), "Line 4");
        assert_eq!(place(None, None, None), "Whole file");
    }

    #[test]
    fn a_comments_author_and_hiding_are_worded() {
        assert_eq!(
            association_label("FIRST_TIME_CONTRIBUTOR"),
            "First-time contributor"
        );
        assert_eq!(association_label("NONE"), "");
        assert_eq!(hidden_label("OFF_TOPIC"), "Hidden on GitHub as off topic");
        assert_eq!(hidden_label("hidden"), "Hidden on GitHub");
    }

    #[test]
    fn suggestions_are_taken_out_of_the_text() {
        let body = "Please clamp the index:\n\n```suggestion\nconst safe = Math.max(0, idx);\nreturn items[safe];\n```\n\nFor reference:\n```ts\nconst example = 1;\n```";
        assert_eq!(
            parse_suggestions(body),
            [
                Segment::Markdown("Please clamp the index:\n".into()),
                Segment::Suggestion(strings(&[
                    "const safe = Math.max(0, idx);",
                    "return items[safe];"
                ])),
                Segment::Markdown("\nFor reference:\n```ts\nconst example = 1;\n```".into()),
            ]
        );
        assert_eq!(
            parse_suggestions("Remove dead line:\n~~~suggestion\n~~~"),
            [
                Segment::Markdown("Remove dead line:".into()),
                Segment::Suggestion(vec![])
            ]
        );
        assert!(parse_suggestions("").is_empty());
        assert_eq!(
            parse_suggestions("```suggestion\nopen"),
            [Segment::Markdown("```suggestion\nopen".into())]
        );
    }

    const HUNK: &str = "@@ -10,3 +10,4 @@ export function check() {\n   const ok = true;\n-  return false;\n+  if (!ok) throw new Error('bad');\n+  return ok;\n }";

    #[test]
    fn original_lines_come_from_one_side() {
        let right = |start, end| original_lines(HUNK, start, Some(end), "RIGHT");
        assert_eq!(
            right(None, 11),
            Some(strings(&["  if (!ok) throw new Error('bad');"]))
        );
        assert_eq!(
            right(Some(11), 12),
            Some(strings(&[
                "  if (!ok) throw new Error('bad');",
                "  return ok;"
            ]))
        );
        assert_eq!(
            original_lines(HUNK, None, Some(11), "LEFT"),
            Some(strings(&["  return false;"]))
        );
        assert_eq!(right(None, 40), None);
        assert_eq!(original_lines(HUNK, None, None, "RIGHT"), None);
        assert_eq!(
            original_lines(" a\n+b", None, Some(99), "RIGHT"),
            Some(strings(&["b"]))
        );
    }

    #[test]
    fn the_lines_above_are_as_many_as_the_hunk_has() {
        let hunk = "@@ -10,4 +10,5 @@ fn a\n const one = 1;\n-const old = 2;\n+const two = 2;\n+const three = 3;\n }";
        assert_eq!(
            lines_above(hunk, Some(13), "RIGHT"),
            ["const one = 1;", "const two = 2;", "const three = 3;"]
        );
        assert_eq!(lines_above(hunk, Some(11), "RIGHT"), ["const one = 1;"]);
        assert!(lines_above(hunk, Some(10), "RIGHT").is_empty());
    }

    const LOCAL: &str = "export function check() {\n  const ok = true;\n  if (!ok) throw new Error('bad');\n  return ok;\n}\n";

    fn target(start: u64, end: u64, expected: &[&str], with: &[&str]) -> SuggestionTarget {
        SuggestionTarget {
            path: "a.ts".into(),
            start,
            end,
            expected: Some(strings(expected)),
            above: Vec::new(),
            replacement: strings(with),
        }
    }

    #[test]
    fn a_suggestion_replaces_the_lines_it_expects() {
        let bad = target(
            3,
            3,
            &["  if (!ok) throw new Error('bad');"],
            &["  if (!ok) throw new DomainError('bad');"],
        );
        assert_eq!(
            apply_to_text(LOCAL, &bad).unwrap(),
            LOCAL.replace("new Error", "new DomainError")
        );
        let moved = LOCAL.replace("Error('bad')", "Error('different')");
        assert!(apply_to_text(&moved, &bad).unwrap_err().contains("line 3"));
        assert_eq!(
            apply_to_text(
                "line1\r\nline2\r\nline3\r\n",
                &target(2, 3, &["line2", "line3"], &["updated2"])
            )
            .unwrap(),
            "line1\r\nupdated2\r\n"
        );
    }

    #[test]
    fn a_suggestion_without_its_context_is_refused() {
        let none = SuggestionTarget {
            expected: None,
            ..target(3, 3, &[], &["x"])
        };
        assert!(apply_to_text(LOCAL, &none)
            .unwrap_err()
            .contains("context is unavailable"));
        assert!(apply_to_text(LOCAL, &target(99, 99, &["missing"], &["x"]))
            .unwrap_err()
            .contains("has only 5 lines"));
        assert!(apply_to_text(LOCAL, &target(0, 0, &["a"], &["x"])).is_err());
        let above = SuggestionTarget {
            above: strings(&["const three = 3;"]),
            ..target(2, 2, &["}"], &["};"])
        };
        assert_eq!(
            apply_to_text("const three = 3;\n}\n", &above).unwrap(),
            "const three = 3;\n};\n"
        );
        assert!(apply_to_text("return other;\n}\n", &above)
            .unwrap_err()
            .contains("lines above"));
    }

    #[test]
    fn a_suggestion_nobody_can_read_is_refused() {
        for line in ["a\u{202E}b", "a\u{200D}b", "a\rb", "\u{7}"] {
            let error =
                apply_to_text("old\n", &target(1, 1, &["old"], &["fine", line])).unwrap_err();
            assert!(error.contains("characters that can't be seen"), "{line:?}");
        }
        for line in ["\tindented", "ends\r", "\u{1F469}\u{200D}\u{1F467}"] {
            assert!(
                apply_to_text("old\n", &target(1, 1, &["old"], &["fine", line])).is_ok(),
                "{line:?}"
            );
        }
    }

    #[test]
    fn a_path_cannot_leave_the_checkout() {
        for good in ["a.ts", "src/a.ts", "..a/b"] {
            assert!(is_safe_relative_path(good), "{good}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../a",
            "a/../b",
            "a//b",
            "\\a",
            "a\0",
            "./a",
        ] {
            assert!(!is_safe_relative_path(bad), "{bad}");
        }
    }
}

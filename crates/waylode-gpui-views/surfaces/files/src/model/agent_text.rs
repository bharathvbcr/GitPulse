// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Text put into an agent's prompt: lines of a file, a request to change them,
//! and a diff. Everything in it is data of the repository, so controls are
//! shown and fences cannot be closed early.

use std::fmt::Write;

use super::formats::extension;

/// The most one message may hold, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024;

const PATH_CHARS: usize = 512;

/// One line of text from the repository, with its controls made visible.
pub fn safe_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        let code = c as u32;
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // Direction marks, and the separators that break lines.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}' => {
                let _ = write!(out, "\\u{{{code:x}}}");
            }
            '\0'..='\u{1f}' | '\u{7f}'..='\u{9f}' => {
                let _ = write!(out, "\\u{{{code:04x}}}");
            }
            _ => out.push(c),
        }
    }
    out
}

fn safe_line(line: &str) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    line.split('\t')
        .map(safe_text)
        .collect::<Vec<_>>()
        .join("\t")
}

fn fence_for<'a>(lines: impl IntoIterator<Item = &'a String>) -> String {
    let longest = lines
        .into_iter()
        .flat_map(|line| line.split(|c| c != '`').map(str::len))
        .max()
        .unwrap_or(0);
    "`".repeat(3.max(longest + 1))
}

/// `@path#L4-L9 `. The space at the end is what an agent needs after one.
pub fn selection_ref(path: &str, lines: Option<(usize, usize)>) -> String {
    match lines {
        None => format!("@{path} "),
        Some((a, b)) if a == b => format!("@{path}#L{a} "),
        Some((a, b)) => format!("@{path}#L{}-L{} ", a.min(b), a.max(b)),
    }
}

/// The name agents know a language by, for a fence.
fn fence_language(path: &str) -> &'static str {
    match extension(path).as_str() {
        "ts" | "mts" | "cts" | "tsx" => "typescript",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "rs" => "rust",
        "py" | "pyi" => "python",
        "md" | "markdown" | "mdx" => "markdown",
        "json" | "jsonc" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "html" | "htm" => "html",
        "svelte" => "svelte",
        "vue" => "vue",
        "css" | "scss" | "less" => "css",
        "sh" | "bash" | "zsh" => "bash",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" => "cpp",
        "cs" => "csharp",
        "rb" => "ruby",
        "php" => "php",
        "sql" => "sql",
        "xml" | "svg" => "xml",
        _ => "",
    }
}

pub struct Selected<'a> {
    pub path: &'a str,
    /// The checkout the file is in, by its short name.
    pub checkout: &'a str,
    /// The number of the first line, from 1.
    pub first: usize,
    pub lines: &'a [String],
    pub unsaved: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Composed {
    /// Empty when there was nothing to send.
    pub text: String,
    /// Lines the bound left out.
    pub omitted: usize,
}

/// The largest count up to `most` that `fits`, which holds for all below it.
fn most_that_fit(most: usize, fits: impl Fn(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, most);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(middle) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

fn line_words(first: usize, last: usize) -> String {
    if first == last {
        format!("line {first}")
    } else {
        format!("lines {first}-{last}")
    }
}

/// The lines in a fence under where they are, whole lines only.
pub fn compose_selection(input: &Selected) -> Composed {
    let total = input.lines.len();
    if total == 0 {
        return Composed::default();
    }
    let last = input.first + total - 1;
    let lines: Vec<String> = input.lines.iter().map(|it| safe_line(it)).collect();
    let header = format!(
        "File: {}, {}, checkout {}{}",
        safe_text(input.path),
        line_words(input.first, last),
        safe_text(input.checkout),
        if input.unsaved {
            " (unsaved buffer)"
        } else {
            ""
        }
    );
    let language = fence_language(input.path);
    let build = |count: usize| {
        let body = &lines[..count];
        let fence = fence_for(body);
        let block = format!("{header}\n{fence}{language}\n{}\n{fence}", body.join("\n"));
        if count == total {
            return block;
        }
        let left = total - count;
        let what = if left == 1 { "line" } else { "lines" };
        let range = format!("lines {}-{last}", input.first + count);
        if count == 0 {
            format!("{header}\n[Waylode: {left} {what} not included ({range}); the first line alone exceeds the {MAX_MESSAGE_BYTES}-byte limit]")
        } else {
            format!("{block}\n[Waylode: {left} more {what} not included ({range}); {MAX_MESSAGE_BYTES}-byte limit]")
        }
    };
    let mut running = 0;
    let candidates = lines.iter().take_while(|line| {
        running += line.len() + 1;
        running <= MAX_MESSAGE_BYTES
    });
    let most = candidates.count();
    let count = most_that_fit(most, |count| build(count).len() <= MAX_MESSAGE_BYTES);
    let text = build(count);
    if text.len() > MAX_MESSAGE_BYTES {
        // Only a path of thousands of characters gets here.
        let path: String = safe_text(input.path).chars().take(PATH_CHARS).collect();
        return Composed {
            text: format!("{path}\n[Waylode: {total} lines not included]"),
            omitted: total,
        };
    }
    Composed {
        text,
        omitted: total - count,
    }
}

/// The lines and an edit request that ends where the person goes on typing.
pub fn compose_edit_request(input: &Selected) -> Composed {
    let total = input.lines.len();
    if total == 0 {
        return Composed::default();
    }
    let place = line_words(input.first, input.first + total - 1);
    let unsaved = if input.unsaved {
        " These lines are an unsaved buffer and may differ from the file on disk: ask me to save it first if that matters."
    } else {
        ""
    };
    let stub = format!("\n\nEdit {place} of this file and leave the rest of it as it is.{unsaved}\nThe change I want: ");
    let left = |count: usize| {
        if count == total {
            return String::new();
        }
        let gone = total - count;
        format!("\n[Waylode: {gone} of the {total} selected lines are not included; read them from the file]")
    };
    let compose = |count: usize| {
        let content = compose_selection(&Selected {
            lines: &input.lines[..count],
            ..*input
        });
        let text = content.text + &left(count) + &stub;
        (content.omitted == 0 && text.len() <= MAX_MESSAGE_BYTES).then_some(text)
    };
    if let Some(text) = compose(total) {
        return Composed { text, omitted: 0 };
    }
    let count = most_that_fit(total - 1, |count| count == 0 || compose(count).is_some());
    let text = match compose(count).filter(|_| count > 0) {
        Some(text) => text,
        None => {
            let path: String = safe_text(input.path).chars().take(PATH_CHARS).collect();
            format!("File: {path}, {place}{}{stub}", left(0))
        }
    };
    Composed {
        text,
        omitted: total - count,
    }
}

/// One side of a file's change, as Git printed it.
pub struct Patch<'a> {
    pub source: &'static str,
    pub text: &'a str,
    /// Why it is only the start of the change, if it is.
    pub cut: Option<&'a str>,
}

/// The whole uncommitted change of a file.
pub fn compose_diff(path: &str, checkout: &str, patches: &[Patch]) -> Composed {
    let patches: Vec<&Patch> = patches.iter().filter(|it| !it.text.is_empty()).collect();
    let lines: Vec<String> = patches
        .iter()
        .flat_map(|it| it.text.strip_suffix('\n').unwrap_or(it.text).split('\n'))
        .map(safe_line)
        .collect();
    if lines.is_empty() {
        return Composed::default();
    }
    let sources: Vec<&str> = patches.iter().map(|it| it.source).collect();
    let cuts: Vec<String> = patches
        .iter()
        .filter_map(|it| it.cut.map(safe_text))
        .collect();
    let header = format!(
        "{}{} change, checkout {}",
        selection_ref(&safe_text(path), None),
        sources.join(" and "),
        safe_text(checkout)
    );
    let cut = if cuts.is_empty() {
        String::new()
    } else {
        let why = cuts.join("; ");
        format!("\n[Waylode: the diff was cut before it reached here: {why}]")
    };
    let fence = fence_for(&lines);
    let build = |count: usize| {
        let left = lines.len() - count;
        let note = if left == 0 {
            String::new()
        } else {
            let what = if left == 1 { "line" } else { "lines" };
            format!(
                "\n[Waylode: {left} more diff {what} not included; {MAX_MESSAGE_BYTES}-byte limit]"
            )
        };
        let body = lines[..count].join("\n");
        format!("{header}\n{fence}diff\n{body}\n{fence}{note}{cut}")
    };
    if build(0).len() > MAX_MESSAGE_BYTES {
        return Composed {
            text: String::new(),
            omitted: lines.len(),
        };
    }
    // More lines than bytes never fit, so the search need not start above them.
    let most = lines.len().min(MAX_MESSAGE_BYTES);
    let count = most_that_fit(most, |count| build(count).len() <= MAX_MESSAGE_BYTES);
    Composed {
        text: build(count),
        omitted: lines.len() - count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composed(path: &str, lines: &[String], unsaved: bool) -> Composed {
        compose_selection(&input(path, lines, unsaved))
    }

    fn input<'a>(path: &'a str, lines: &'a [String], unsaved: bool) -> Selected<'a> {
        Selected {
            path,
            checkout: "main",
            first: 3,
            lines,
            unsaved,
        }
    }

    fn lines(all: &[&str]) -> Vec<String> {
        all.iter().map(|it| it.to_string()).collect()
    }

    #[test]
    fn a_reference_names_a_file_a_line_or_a_range() {
        assert_eq!(selection_ref("src/a.ts", None), "@src/a.ts ");
        assert_eq!(selection_ref("src/a.ts", Some((4, 4))), "@src/a.ts#L4 ");
        assert_eq!(selection_ref("src/a.ts", Some((9, 4))), "@src/a.ts#L4-L9 ");
    }

    #[test]
    fn a_selection_is_headed_by_its_place_and_language() {
        let out = composed("src/a.ts", &lines(&["const a = 1;", "const b = 2;"]), false);
        assert_eq!(out.text, "File: src/a.ts, lines 3-4, checkout main\n```typescript\nconst a = 1;\nconst b = 2;\n```");
        assert_eq!(out.omitted, 0);
        let out = composed("notes.xyz", &lines(&["hello"]), false);
        assert_eq!(
            out.text,
            "File: notes.xyz, line 3, checkout main\n```\nhello\n```"
        );
        let out = composed("src/a.ts", &lines(&["x"]), true);
        assert!(out
            .text
            .starts_with("File: src/a.ts, line 3, checkout main (unsaved buffer)\n"));
        assert_eq!(composed("a", &[], false), Composed::default());
    }

    #[test]
    fn line_breaks_and_controls_of_the_text_are_shown() {
        let out = composed("a.txt", &lines(&["one\r", "two\rthree"]), false);
        assert!(!out.text.contains('\r'));
        assert!(out.text.contains("\none\ntwo\\rthree\n"));
        let out = composed(
            "a\n# injected.ts",
            &lines(&["a\u{202e}b\u{1b}[31m\0c\u{2028}d"]),
            false,
        );
        assert!(out
            .text
            .contains("a\\u{202e}b\\u{001b}[31m\\u{0000}c\\u{2028}d"));
        assert!(out
            .text
            .lines()
            .next()
            .unwrap()
            .contains("a\\n# injected.ts"));
    }

    #[test]
    fn a_fence_is_longer_than_any_in_the_text() {
        let out = composed("a.md", &lines(&["```", "inner ````` run", "```"]), false);
        let all: Vec<&str> = out.text.lines().collect();
        assert_eq!((all[1], all[all.len() - 1]), ("``````markdown", "``````"));
    }

    #[test]
    fn a_selection_that_fits_exactly_is_whole() {
        let head = "File: a.txt, line 3, checkout main\n```\n".len() + "\n```".len();
        let out = composed("a.txt", &["x".repeat(MAX_MESSAGE_BYTES - head)], false);
        assert_eq!((out.text.len(), out.omitted), (MAX_MESSAGE_BYTES, 0));
    }

    #[test]
    fn a_long_selection_is_cut_between_lines_and_says_so() {
        let all: Vec<String> = (1..=400)
            .map(|i| format!("line {i} {}", "y".repeat(40)))
            .collect();
        let out = composed("a.txt", &all, false);
        assert!(out.text.len() <= MAX_MESSAGE_BYTES && out.omitted > 0);
        let kept = 400 - out.omitted;
        let marker = out.text.lines().last().unwrap();
        assert!(marker.contains(&format!("{} more lines", out.omitted)));
        assert!(marker.contains(&format!("lines {}-402", 3 + kept)));
        assert!(out.text.contains(&format!("line {kept} ")));
        assert!(!out.text.contains(&format!("line {} ", kept + 1)));
    }

    #[test]
    fn a_line_past_the_bound_is_left_out_whole() {
        let out = composed("a.txt", &["z".repeat(MAX_MESSAGE_BYTES * 2)], false);
        assert!(out.text.len() <= MAX_MESSAGE_BYTES && !out.text.contains("zzzz"));
        assert_eq!(out.omitted, 1);
        let out = composed("a.txt", &vec!["\u{1}".repeat(20); 2000], false);
        assert!(out.text.len() <= MAX_MESSAGE_BYTES && out.omitted > 0);
        let out = composed(&("p".repeat(20_000) + ".ts"), &lines(&["x"]), false);
        assert!(out.text.len() <= MAX_MESSAGE_BYTES);
    }

    #[test]
    fn an_edit_request_is_left_open_and_bounded() {
        let two = lines(&["one", "two"]);
        let out = compose_edit_request(&input("src/a.ts", &two, false));
        assert!(out.text.contains("Edit lines 3-4 of this file"));
        assert!(out.text.ends_with("The change I want: "));
        assert!(compose_edit_request(&input("src/a.ts", &two, true))
            .text
            .contains("unsaved buffer"));
        let many: Vec<String> = (0..500)
            .map(|i| format!("line {i} {}", "é".repeat(20)))
            .collect();
        for all in [
            many,
            vec!["x".repeat(20_000)],
            vec!["y".into(), "x".repeat(20_000)],
        ] {
            let out = compose_edit_request(&input("src/a.ts", &all, false));
            assert!(out.text.len() <= MAX_MESSAGE_BYTES && out.omitted > 0);
            let said = format!(
                "{} of the {} selected lines are not included",
                out.omitted,
                all.len()
            );
            assert!(out.text.contains(&said), "{}", out.text);
            assert!(out.text.ends_with("The change I want: "));
        }
        assert_eq!(
            compose_edit_request(&input("a", &[], false)),
            Composed::default()
        );
    }

    #[test]
    fn a_diff_names_its_sides_and_what_was_cut() {
        let patch = |source, text, cut| Patch { source, text, cut };
        let out = compose_diff(
            "a.rs",
            "main",
            &[
                patch("staged", "+one\n", None),
                patch("unstaged", "+two\n", Some("too long")),
            ],
        );
        assert!(
            out.text.starts_with(
                "@a.rs staged and unstaged change, checkout main\n```diff\n+one\n+two\n```"
            ),
            "{}",
            out.text
        );
        assert!(out.text.ends_with("cut before it reached here: too long]"));
        assert_eq!(
            compose_diff("a", "main", &[patch("staged", "", None)]),
            Composed::default()
        );
        let long = "+line of a diff\n".repeat(2000);
        let out = compose_diff("a", "main", &[patch("staged", &long, None)]);
        assert!(out.text.len() <= MAX_MESSAGE_BYTES && out.omitted > 0);
        assert!(out
            .text
            .contains(&format!("{} more diff lines", out.omitted)));
    }
}

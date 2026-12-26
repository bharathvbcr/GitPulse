// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Language-aware guards: layout mistakes a language punishes, caught as you type.
//!
//! Not a linter or a parser. Each rule covers one mistake that can be judged
//! from tokens and layout alone, and stays quiet when it cannot tell: a warning
//! on correct code costs more trust than a missed one. Strings and comments
//! are blanked first, so nothing inside them is ever judged.

use crate::buffer::TextBuffer;
use serde::{Deserialize, Serialize};

/// Text longer than this is not checked, and the report says so.
pub const MAX_GUARD_BYTES: usize = 1024 * 1024;
/// Findings kept per file; `truncated` is set when there were more.
pub const MAX_GUARD_FINDINGS: usize = 200;
/// How far one condition or regular expression is followed, so that text full
/// of unclosed ones stays linear. A longer one is simply not judged.
const MAX_CONSTRUCT_BYTES: usize = 2048;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardReport {
    pub findings: Vec<GuardFinding>,
    /// More findings existed than were kept.
    pub truncated: bool,
    /// Why the file was not checked, when a language has guards but this text was skipped.
    pub skipped: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardFinding {
    pub rule: String,
    /// `error` (the language rejects it), `warning` (accepted, but it does
    /// something else) or `style` (the language's own formatter would change it).
    pub severity: String,
    pub message: String,
    /// 1-based.
    pub line: usize,
    /// UTF-16 offsets into the whole text, as an editor selection uses.
    pub start: usize,
    pub end: usize,
    pub fix: Option<GuardFix>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardFix {
    pub label: String,
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Go,
    Python,
    Script,
    C,
    Shell,
    Yaml,
    Make,
    Json,
}

fn lang_for(path: &str) -> Option<Lang> {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    if matches!(name.as_str(), "makefile" | "gnumakefile") {
        return Some(Lang::Make);
    }
    let (_, ext) = name.rsplit_once('.')?;
    Some(match ext {
        "go" => Lang::Go,
        "py" | "pyi" | "pyw" => Lang::Python,
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" => Lang::Script,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hxx" => Lang::C,
        "sh" | "bash" | "zsh" => Lang::Shell,
        "yaml" | "yml" => Lang::Yaml,
        "mk" => Lang::Make,
        // These .json files are read as JSON with comments by their own tools.
        "json"
            if !(name.starts_with("tsconfig")
                || name.starts_with("jsconfig")
                || name.starts_with("devcontainer")
                || path.contains(".vscode/")) =>
        {
            Lang::Json
        }
        _ => return None,
    })
}

/// Checks `text` as the language `path` names. No guards for it is an empty report.
pub fn check(path: &str, text: &str) -> GuardReport {
    let Some(lang) = lang_for(path) else {
        return GuardReport::default();
    };
    if text.len() > MAX_GUARD_BYTES {
        return GuardReport {
            skipped: Some("This file is too large for language checks (over 1 MB).".into()),
            ..GuardReport::default()
        };
    }
    let mut doc = Doc::new(text, mask(lang, text));
    match lang {
        Lang::Go => go(&mut doc),
        Lang::Python => python(&mut doc),
        Lang::Script => {
            script_asi(&mut doc);
            empty_if(&mut doc);
        }
        Lang::C => empty_if(&mut doc),
        Lang::Shell => shell(&mut doc),
        Lang::Yaml => yaml(&mut doc),
        Lang::Make => make(&mut doc),
        Lang::Json => json(&mut doc),
    }
    doc.finish()
}

/// Makes `finding`'s fix in a native editor's buffer, as one undo step. `checked`
/// is the text the report was made from: if the buffer has moved on, the offsets
/// point somewhere else, so nothing is changed and the answer is false.
pub fn apply_fix(buffer: &mut TextBuffer, checked: &str, finding: &GuardFinding) -> bool {
    let Some(fix) = &finding.fix else {
        return false;
    };
    if buffer.text() != checked {
        return false;
    }
    // A half-composed character is accepted first, so the fix is its own step.
    buffer.unmark();
    buffer.replace_utf16(Some(fix.start..fix.end), &fix.text);
    true
}

// ---------------------------------------------------------------- the document

/// Byte that stands for string content: it is a value, unlike a blanked comment.
const STR: u8 = b'"';

struct Doc<'a> {
    text: &'a str,
    /// Same length as `text`: comments are spaces, string bytes are `STR`.
    code: Vec<u8>,
    /// Byte range of each line, without its newline.
    lines: Vec<(usize, usize)>,
    /// Bracket depth at the start of each line.
    depth: Vec<usize>,
    /// True when the line begins inside a string.
    in_string: Vec<bool>,
    found: Vec<(GuardFinding, usize, usize)>,
    /// Once set, a finding at or after this place is past the cap.
    cut_from: Option<(usize, usize)>,
}

impl<'a> Doc<'a> {
    fn new(text: &'a str, (code, open): (Vec<u8>, Vec<usize>)) -> Self {
        let mut lines = Vec::new();
        let mut start = 0;
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                lines.push((start, i));
                start = i + 1;
            }
        }
        lines.push((start, text.len()));
        for line in &mut lines {
            if line.1 > line.0 && text.as_bytes()[line.1 - 1] == b'\r' {
                line.1 -= 1;
            }
        }
        let mut depth = Vec::with_capacity(lines.len());
        let mut level = 0usize;
        let mut at = 0;
        for &(from, to) in &lines {
            while at < from {
                level = step(level, code[at]);
                at += 1;
            }
            depth.push(level);
            while at < to {
                level = step(level, code[at]);
                at += 1;
            }
        }
        let in_string = lines
            .iter()
            .map(|(from, _)| open.binary_search(from).is_ok())
            .collect();
        Doc {
            text,
            code,
            lines,
            depth,
            in_string,
            found: Vec::new(),
            cut_from: None,
        }
    }

    fn raw(&self, line: usize) -> &'a str {
        &self.text[self.lines[line].0..self.lines[line].1]
    }

    /// The line's code with strings and comments blanked. ASCII structure only.
    fn code(&self, line: usize) -> &[u8] {
        &self.code[self.lines[line].0..self.lines[line].1]
    }

    fn trimmed(&self, line: usize) -> &[u8] {
        self.code(line).trim_ascii()
    }

    fn indent_len(&self, line: usize) -> usize {
        self.raw(line)
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count()
    }

    /// Byte offset of the first code byte of `line`: past its indentation and
    /// past any comment before the code. Where `trimmed` begins.
    fn code_start(&self, line: usize) -> usize {
        let code = self.code(line);
        self.lines[line].0 + (code.len() - code.trim_ascii_start().len())
    }

    /// Byte offset just past the last code byte of `line`.
    fn code_end(&self, line: usize) -> usize {
        self.lines[line].0 + self.code(line).trim_ascii_end().len()
    }

    fn report(
        &mut self,
        rule: &str,
        severity: &str,
        message: impl Into<String>,
        (start, end): (usize, usize),
        fix: Option<(&str, usize, usize, String)>,
    ) {
        // A span may be derived from the last byte of a multi-byte character.
        let start = (0..=start)
            .rev()
            .find(|&at| self.text.is_char_boundary(at))
            .unwrap_or(0);
        if self.cut_from.is_some_and(|cut| (start, end) >= cut) {
            return;
        }
        let line = self.lines.partition_point(|l| l.0 <= start);
        self.found.push((
            GuardFinding {
                rule: rule.into(),
                severity: severity.into(),
                message: message.into(),
                line,
                start,
                end,
                fix: fix.map(|(label, start, end, text)| GuardFix {
                    label: label.into(),
                    start,
                    end,
                    text,
                }),
            },
            start,
            end,
        ));
        if self.found.len() >= 2 * MAX_GUARD_FINDINGS {
            // Keeps the first by position, and one more so the cut is noticed.
            // The sort is stable, as `finish`'s is.
            self.found.sort_by_key(|f| (f.1, f.2));
            self.found.truncate(MAX_GUARD_FINDINGS + 1);
            self.cut_from = self.found.last().map(|f| (f.1, f.2));
        }
    }

    /// Sorts, caps, and turns byte offsets into UTF-16 ones in a single pass.
    fn finish(self) -> GuardReport {
        let mut findings: Vec<GuardFinding> = self.found.into_iter().map(|f| f.0).collect();
        findings.sort_by_key(|f| (f.start, f.end));
        let truncated = findings.len() > MAX_GUARD_FINDINGS;
        findings.truncate(MAX_GUARD_FINDINGS);
        let mut offsets: Vec<&mut usize> = Vec::new();
        for f in &mut findings {
            offsets.push(&mut f.start);
            offsets.push(&mut f.end);
            if let Some(fix) = &mut f.fix {
                offsets.push(&mut fix.start);
                offsets.push(&mut fix.end);
            }
        }
        offsets.sort_by_key(|o| **o);
        let (mut byte, mut units) = (0usize, 0usize);
        for offset in offsets {
            units += self.text[byte..*offset].encode_utf16().count();
            byte = *offset;
            *offset = units;
        }
        GuardReport {
            findings,
            truncated,
            skipped: None,
        }
    }
}

fn step(level: usize, b: u8) -> usize {
    match b {
        b'(' | b'[' | b'{' => level + 1,
        b')' | b']' | b'}' => level.saturating_sub(1),
        _ => level,
    }
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

fn first_word(code: &[u8]) -> &[u8] {
    let end = code.iter().position(|&b| !is_word(b)).unwrap_or(code.len());
    &code[..end]
}

fn last_word(code: &[u8]) -> &[u8] {
    let start = code.iter().rposition(|&b| !is_word(b)).map_or(0, |i| i + 1);
    &code[start..]
}

/// Blanks comments and strings. Also returns the starts of lines that begin inside a string.
fn mask(lang: Lang, text: &str) -> (Vec<u8>, Vec<usize>) {
    let src = text.as_bytes();
    let mut out = src.to_vec();
    let mut open = Vec::new();
    // YAML, Make and shell text is mostly unquoted, so an apostrophe there is
    // often just an apostrophe. Their rules look at line starts only.
    if matches!(lang, Lang::Yaml | Lang::Make) {
        return (out, open);
    }
    let hash = matches!(lang, Lang::Python | Lang::Shell);
    let slash = matches!(lang, Lang::Go | Lang::Script | Lang::C | Lang::Json);
    let mut i = 0;
    let mut heredoc: Option<(Vec<u8>, bool)> = None;
    while i < src.len() {
        let b = src[i];
        if b == b'\n' {
            if let Some((tag, strip)) = heredoc.take() {
                i = skip_heredoc(src, &mut out, &mut open, i + 1, &tag, strip);
                continue;
            }
        }
        let comment_to = if slash && src[i..].starts_with(b"//")
            || hash
                && b == b'#'
                && (i == 0 || src[i - 1].is_ascii_whitespace() || lang == Lang::Python)
        {
            Some(find(src, i, b"\n").unwrap_or(src.len()))
        } else if slash && src[i..].starts_with(b"/*") {
            Some(find(src, i + 2, b"*/").map_or(src.len(), |e| e + 2))
        } else {
            None
        };
        if let Some(end) = comment_to {
            blank(&mut out, i, end, b' ');
            i = end;
            continue;
        }
        if lang == Lang::Shell && src[i..].starts_with(b"<<") && !src[i..].starts_with(b"<<<") {
            let strip = src.get(i + 2) == Some(&b'-');
            let mut at = i + 2 + usize::from(strip);
            while src.get(at) == Some(&b' ') {
                at += 1;
            }
            let quoting = |b: &u8| matches!(b, b'\'' | b'"' | b'\\');
            // Judged by its first letter before the rest is read: `<<` that is
            // not a heredoc moves on by one byte, so it must cost little.
            if src[at..]
                .iter()
                .find(|b| !quoting(b))
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            {
                let end = src[at..]
                    .iter()
                    .position(|b| b.is_ascii_whitespace() || matches!(b, b';' | b'|' | b'&' | b')'))
                    .map_or(src.len(), |n| at + n);
                let tag: Vec<u8> = src[at..end]
                    .iter()
                    .copied()
                    .filter(|b| !quoting(b))
                    .collect();
                heredoc = Some((tag, strip));
                i = end;
                continue;
            }
        }
        if lang == Lang::Shell && b == b'\\' {
            i += 2;
            continue;
        }
        if lang == Lang::Script && b == b'/' && regex_can_start(&out[..i]) {
            let end = regex_end(src, i);
            blank(&mut out, i, end, STR);
            i = end;
            continue;
        }
        let quote = match b {
            b'"' => true,
            b'\'' => lang != Lang::Json,
            b'`' => matches!(lang, Lang::Go | Lang::Script),
            _ => false,
        };
        // C++ digit separators (1'000) are not character literals.
        if !quote || lang == Lang::C && b == b'\'' && i > 0 && src[i - 1].is_ascii_digit() {
            i += 1;
            continue;
        }
        let triple = lang == Lang::Python && src[i..].starts_with(&[b, b, b]);
        let multiline = triple || b == b'`' || lang == Lang::Shell;
        let raw = lang == Lang::Go && b == b'`' || lang == Lang::Shell && b == b'\'';
        let width = if triple { 3 } else { 1 };
        let mut end = i + width;
        while end < src.len() {
            if src[end] == b'\\' && !raw {
                if src.get(end + 1) == Some(&b'\n') {
                    open.push(end + 2);
                }
                end += 2;
            } else if src[end] == b'\n' && !multiline {
                break;
            } else if src[end..].starts_with(&[b, b, b][..width]) {
                end += width;
                break;
            } else {
                if src[end] == b'\n' {
                    open.push(end + 1);
                }
                end += 1;
            }
        }
        let end = end.min(src.len());
        blank(&mut out, i, end, STR);
        i = end;
    }
    open.sort_unstable();
    (out, open)
}

fn blank(out: &mut [u8], from: usize, to: usize, with: u8) {
    for b in &mut out[from..to] {
        if *b != b'\n' {
            *b = with;
        }
    }
}

fn find(src: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let from = from.min(src.len());
    src[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|n| from + n)
}

fn skip_heredoc(
    src: &[u8],
    out: &mut [u8],
    open: &mut Vec<usize>,
    from: usize,
    tag: &[u8],
    strip: bool,
) -> usize {
    let mut at = from;
    while at < src.len() {
        let end = find(src, at, b"\n").unwrap_or(src.len());
        let line = &src[at..end];
        let line = if strip { line.trim_ascii_start() } else { line };
        open.push(at);
        blank(out, at, end, STR);
        if line == tag {
            return end;
        }
        at = end + 1;
    }
    src.len()
}

/// A `/` starts a regular expression where a value cannot just have ended.
fn regex_can_start(before: &[u8]) -> bool {
    let before = before.trim_ascii_end();
    match before.last() {
        None => true,
        Some(&b) if is_word(b) => matches!(
            last_word(before),
            b"return" | b"typeof" | b"case" | b"in" | b"of" | b"delete" | b"void" | b"throw"
        ),
        Some(b) => !matches!(b, b')' | b']' | b'}' | b'"'),
    }
}

fn regex_end(src: &[u8], start: usize) -> usize {
    let (mut at, mut class) = (start + 1, false);
    let limit = src.len().min(start + MAX_CONSTRUCT_BYTES);
    while at < limit && src[at] != b'\n' {
        match src[at] {
            b'\\' => at += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => return at + 1,
            _ => {}
        }
        at += 1;
    }
    // Not a regular expression after all: treat the slash as an operator.
    start + 1
}

// ------------------------------------------------------------------------- Go

/// Go inserts a semicolon at a line end after these tokens (language spec, "Semicolons").
fn go_ends_statement(code: &[u8]) -> bool {
    match code.last() {
        Some(b')' | b']' | b'}' | &STR) => true,
        Some(&b) if is_word(b) => !matches!(
            last_word(code),
            b"case"
                | b"chan"
                | b"const"
                | b"default"
                | b"defer"
                | b"else"
                | b"for"
                | b"func"
                | b"go"
                | b"goto"
                | b"if"
                | b"import"
                | b"interface"
                | b"map"
                | b"package"
                | b"range"
                | b"select"
                | b"struct"
                | b"switch"
                | b"type"
                | b"var"
        ),
        _ => code.ends_with(b"++") || code.ends_with(b"--"),
    }
}

fn go(doc: &mut Doc) {
    let mut spaced: Option<usize> = None;
    let mut spaced_lines = 0;
    // The nearest earlier line that holds code.
    let mut last_code: Option<usize> = None;
    for line in 0..doc.lines.len() {
        if doc.in_string[line] {
            continue;
        }
        let raw = doc.raw(line);
        // A comment's continuation lines (" * text") are aligned with spaces.
        if raw.starts_with("  ") && !doc.trimmed(line).is_empty() {
            spaced.get_or_insert(line);
            spaced_lines += 1;
        }
        let code = doc.trimmed(line).to_vec();
        if code.is_empty() {
            continue;
        }
        let at = doc.code_start(line);
        let Some(prev) = last_code.replace(line) else {
            continue;
        };
        if !go_ends_statement(doc.trimmed(prev)) {
            continue;
        }
        let join = |doc: &Doc, label: &'static str, with: &str, len: usize| {
            // Joining over a comment would swallow the code after it.
            let from = doc.code_end(prev);
            doc.text[from..at]
                .trim()
                .is_empty()
                .then(|| (label, from, at + len, with.to_string()))
        };
        let header = (code[0] == b'{')
            .then(|| go_header_awaits_body(doc, prev))
            .flatten();
        if let Some(is_switch) = header {
            let fix = join(doc, "Move { to the line above", " {", 1);
            let (severity, message) = if is_switch {
                ("warning", "Go ends the statement at the line break, so this switches on true and ignores the value above. Put { on the same line as switch.")
            } else {
                ("error", "Go needs { on the same line as its func, if or for. Go ends the statement at the line break, so this does not compile.")
            };
            doc.report("go-brace-same-line", severity, message, (at, at + 1), fix);
        } else if first_word(&code) == b"else" && doc.trimmed(prev).ends_with(b"}") {
            let fix = join(doc, "Move else up beside }", " else", 4);
            doc.report(
                "go-else-same-line",
                "error",
                "Go needs else on the same line as the closing }. Go ends the if at the line break, so this does not compile.",
                (at, at + 4),
                fix,
            );
        } else if code.first() == Some(&b'.')
            && code
                .get(1)
                .is_some_and(|b| is_word(*b) && !b.is_ascii_digit() || *b == b'(')
        {
            // The dot must end the line above; keep the layout otherwise.
            let from = doc.code_end(prev);
            doc.report(
                "go-leading-dot",
                "error",
                "Go ends the statement at the line break, so a call chain cannot continue with a leading dot. End the line above with the dot.",
                (at, at + 1),
                doc.text[from..at]
                    .trim()
                    .is_empty()
                    .then(|| ("Move . to the line above", from, at + 1, format!(".{}", &doc.text[from..at]))),
            );
        }
    }
    if let Some(line) = spaced {
        let start = doc.lines[line].0;
        let end = start + doc.indent_len(line);
        doc.report(
            "go-indent-tabs",
            "style",
            format!(
                "Go code is indented with tabs; gofmt will change {spaced_lines} line{} here that start{} with spaces.",
                if spaced_lines == 1 { "" } else { "s" },
                if spaced_lines == 1 { "s" } else { "" },
            ),
            (start, end),
            None,
        );
    }
}

/// Whether the statement ending on `line` is a func/if/for/switch header still
/// without its body. A plain statement followed by a bare block is legal Go.
/// `Some(true)` means the header is a switch.
fn go_header_awaits_body(doc: &Doc, line: usize) -> Option<bool> {
    // Back over a signature or condition split across lines.
    let base = doc.lines[line].0;
    let mut level = 0usize;
    let end = doc.code_end(line);
    let from = end.saturating_sub(MAX_CONSTRUCT_BYTES);
    // Where the statement begins: the start of the file, if the look-back
    // reaches it. Not found further in, the header is too long to judge.
    let mut start = (from == 0).then_some(0);
    for at in (from..end).rev() {
        match doc.code[at] {
            b')' | b']' => level += 1,
            b'(' | b'[' if level == 0 => return None,
            b'(' | b'[' => level -= 1,
            // The header already has a body, or holds a composite literal.
            b'{' | b'}' if level == 0 => {
                start = Some(at + 1);
                // `} else if x` keeps its header after the brace.
                if at >= base && doc.code[at] == b'{' {
                    return None;
                }
                break;
            }
            b'\n' if level == 0 => {
                start = Some(at + 1);
                break;
            }
            _ => {}
        }
    }
    let mut head = doc.code[start?..doc.code_end(line)].trim_ascii();
    if first_word(head) == b"else" {
        head = head[4..].trim_ascii_start();
    }
    match first_word(head) {
        b"func" | b"if" | b"for" => Some(false),
        b"switch" => Some(true),
        _ => None,
    }
}

// --------------------------------------------------------------------- Python

fn python(doc: &mut Doc) {
    // Indentation of the open blocks, outermost first.
    let mut stack: Vec<&str> = vec![""];
    let mut continued = false;
    for line in 0..doc.lines.len() {
        let code = doc.trimmed(line).to_vec();
        let was_continued = std::mem::replace(&mut continued, code.last() == Some(&b'\\'));
        if code.is_empty() || doc.depth[line] > 0 || was_continued || doc.in_string[line] {
            continue;
        }
        let start = doc.lines[line].0;
        let indent = &doc.raw(line)[..doc.indent_len(line)];
        let span = (start, start + indent.len());
        let top = stack.last().copied().unwrap_or("");
        if indent.len() > top.len() && indent.starts_with(top) {
            stack.push(indent);
        } else if let Some(at) = stack.iter().rposition(|open| *open == indent) {
            stack.truncate(at + 1);
        } else {
            let mixed = indent.contains('\t') != top.contains('\t');
            doc.report(
                "python-indent",
                "error",
                if mixed {
                    "This line mixes tabs and spaces with the block around it. Python 3 refuses to guess and raises TabError."
                } else {
                    "This indentation matches no open block. Python raises IndentationError."
                },
                span,
                None,
            );
            // One mistake, one report: carry on from this line's own indentation.
            stack.retain(|open| open.len() < indent.len());
            stack.push(indent);
        }
        python_colon(doc, line, &code);
    }
}

fn python_colon(doc: &mut Doc, line: usize, code: &[u8]) {
    let word = match first_word(code) {
        b"async" => first_word(code[5..].trim_ascii_start()),
        other => other,
    };
    let compound: &[&[u8]] = &[
        b"def", b"class", b"if", b"elif", b"else", b"for", b"while", b"try", b"except", b"finally",
        b"with",
    ];
    if !compound.contains(&word) || code.contains(&b':') || code.last() == Some(&b'\\') {
        return;
    }
    let level = code.iter().fold(doc.depth[line], |l, b| step(l, *b));
    if level > 0 {
        return;
    }
    let end = doc.code_end(line);
    doc.report(
        "python-colon",
        "error",
        format!(
            "Python needs a colon at the end of this {} line.",
            String::from_utf8_lossy(word)
        ),
        (end - 1, end),
        Some(("Add the colon", end, end, ":".into())),
    );
}

// ---------------------------------------------------------- JavaScript, C, C++

fn script_asi(doc: &mut Doc) {
    for line in 0..doc.lines.len().saturating_sub(1) {
        let code = doc.trimmed(line);
        let word = last_word(code);
        let is_throw = word == b"throw";
        if !is_throw && word != b"return" || code[..code.len() - word.len()].ends_with(b".") {
            continue;
        }
        let Some(next) = (line + 1..doc.lines.len()).find(|&l| !doc.trimmed(l).is_empty()) else {
            continue;
        };
        let value = doc.trimmed(next);
        // `return` before a closing brace, a case label or another statement is a bare return.
        let bare = matches!(value[0], b'}' | b';' | b')')
            || matches!(
                first_word(value),
                b"case"
                    | b"default"
                    | b"if"
                    | b"for"
                    | b"while"
                    | b"do"
                    | b"switch"
                    | b"return"
                    | b"const"
                    | b"let"
                    | b"var"
                    | b"break"
                    | b"continue"
                    | b"throw"
                    | b"try"
                    | b"function"
                    | b"class"
            );
        // Without indentation past the return, the next line is likely its own statement.
        if !is_throw && (bare || doc.indent_len(next) <= doc.indent_len(line)) {
            continue;
        }
        let end = doc.code_end(line);
        let span = (end - word.len(), end);
        if is_throw {
            doc.report(
                "js-throw-newline",
                "error",
                "JavaScript does not allow a line break after throw. Put the error on the same line.",
                span,
                None,
            );
        } else {
            doc.report(
                "js-return-newline",
                "warning",
                "JavaScript ends the statement at this line break, so this returns undefined and the value below never runs. Start the value on the same line, or open a ( here.",
                span,
                None,
            );
        }
    }
}

/// `if (x);` runs the next block whatever `x` is.
fn empty_if(doc: &mut Doc) {
    let mut at = 0;
    while let Some(start) = find(&doc.code, at, b"if") {
        at = start + 2;
        let own_word = (start == 0 || !is_word(doc.code[start - 1]) && doc.code[start - 1] != b'.')
            && !doc.code.get(at).is_some_and(|b| is_word(*b));
        // `#if (X)` belongs to the preprocessor.
        if !own_word || doc.code[..start].trim_ascii_end().last() == Some(&b'#') {
            continue;
        }
        let skip = |from: usize| {
            doc.code[from..]
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .map(|n| from + n)
        };
        let Some(open) = skip(at).filter(|&o| doc.code[o] == b'(') else {
            continue;
        };
        let mut level = 0;
        let close = (open..doc.code.len().min(open + MAX_CONSTRUCT_BYTES)).find(|&i| {
            level = step(level, doc.code[i]);
            level == 0
        });
        let Some(semi) = close
            .and_then(|c| skip(c + 1))
            .filter(|&s| doc.code[s] == b';')
        else {
            continue;
        };
        // `if (a); else b();` is odd but deliberate.
        if skip(semi + 1).is_some_and(|n| first_word(&doc.code[n..]) == b"else") {
            continue;
        }
        doc.report(
            "empty-if",
            "warning",
            "This semicolon is the whole body of the if, so the code after it always runs.",
            (semi, semi + 1),
            Some(("Remove the semicolon", semi, semi + 1, String::new())),
        );
        at = semi;
    }
}

// ---------------------------------------------------------------------- Shell

fn shell(doc: &mut Doc) {
    for line in 0..doc.lines.len() {
        if doc.in_string[line] || line > 0 && doc.raw(line - 1).ends_with('\\') {
            continue;
        }
        let code = doc.trimmed(line).to_vec();
        let start = doc.code_start(line);
        let name = first_word(&code);
        let rest = &code[name.len()..];
        let assigns = !name.is_empty()
            && !name[0].is_ascii_digit()
            && name.is_ascii()
            && !name.contains(&b'$')
            && doc.depth[line] == 0;
        if assigns && rest.starts_with(b" = ") {
            let at = start + name.len();
            doc.report(
                "shell-assignment-spaces",
                "warning",
                format!(
                    "The shell reads this as running a command named {}. An assignment has no spaces around =.",
                    String::from_utf8_lossy(name)
                ),
                (at, at + 3),
                Some(("Remove the spaces", at, at + 3, "=".into())),
            );
        }
        if !matches!(name, b"if" | b"elif" | b"while" | b"until") {
            continue;
        }
        let mut test = rest.trim_ascii_start();
        if test.first() == Some(&b'!') {
            test = test[1..].trim_ascii_start();
        }
        let width = if test.starts_with(b"[[") { 2 } else { 1 };
        if test.first() == Some(&b'[') && test.get(width).is_some_and(|b| !b.is_ascii_whitespace())
        {
            let at = start + (code.len() - test.len()) + width;
            doc.report(
                "shell-test-space",
                "error",
                "[ is a command in the shell and needs a space after it.",
                (at - width, at),
                Some(("Add the space", at, at, " ".into())),
            );
        }
    }
}

// ----------------------------------------------------------------- YAML, Make

fn yaml(doc: &mut Doc) {
    for line in 0..doc.lines.len() {
        let raw = doc.raw(line);
        let text = raw.trim();
        // Inside [ ] or { } a leading tab is allowed.
        if !raw.starts_with('\t') || text.is_empty() || text.starts_with('#') || doc.depth[line] > 0
        {
            continue;
        }
        let start = doc.lines[line].0;
        doc.report(
            "yaml-tab-indent",
            "error",
            "YAML does not allow tabs for indentation. Use spaces.",
            (start, start + doc.indent_len(line)),
            None,
        );
    }
}

fn make(doc: &mut Doc) {
    if doc.text.contains(".RECIPEPREFIX") {
        return;
    }
    let (mut in_rule, mut in_define, mut continued) = (false, false, false);
    for line in 0..doc.lines.len() {
        let raw = doc.raw(line);
        let text = raw.trim();
        let was_continued = std::mem::replace(&mut continued, raw.ends_with('\\'));
        if was_continued || text.is_empty() || text.starts_with('#') || raw.starts_with('\t') {
            continue;
        }
        let word = text.split_whitespace().next().unwrap_or("");
        match word {
            "define" => in_define = true,
            "endef" => in_define = false,
            _ => {}
        }
        if in_define
            || matches!(
                word,
                "endef"
                    | "ifeq"
                    | "ifneq"
                    | "ifdef"
                    | "ifndef"
                    | "else"
                    | "endif"
                    | "include"
                    | "-include"
            )
        {
            continue;
        }
        if !raw.starts_with(' ') {
            // `a: b` opens a rule; `a := b` and `a = b` do not.
            in_rule = text.split_once(':').is_some_and(|(target, rest)| {
                !target.contains('=') && !rest.starts_with('=') && !rest.starts_with(":=")
            });
            continue;
        }
        // Make may also be reading an assignment, a call or another rule here.
        if !in_rule || text.contains('=') || text.starts_with("$(") || word.ends_with(':') {
            continue;
        }
        let start = doc.lines[line].0;
        let end = start + doc.indent_len(line);
        doc.report(
            "make-recipe-tab",
            "error",
            "Recipe lines must start with a tab. Make stops here with \"missing separator\".",
            (start, end),
            Some(("Indent with a tab", start, end, "\t".into())),
        );
    }
}

// ----------------------------------------------------------------------- JSON

fn json(doc: &mut Doc) {
    // The mask blanked comments, so anything blanked that was not space is one.
    let mut at = 0;
    while at < doc.code.len() {
        if doc.code[at] == b' ' && doc.text.as_bytes()[at] == b'/' {
            let end = (at..doc.code.len())
                .find(|&i| doc.code[i] != b' ')
                .unwrap_or(doc.code.len());
            doc.report(
                "json-comment",
                "error",
                "JSON has no comments. Most programs that read this file will reject it.",
                (at, end),
                None,
            );
            at = end;
        }
        at += 1;
    }
    let commas: Vec<usize> = (0..doc.code.len())
        .filter(|&i| {
            doc.code[i] == b','
                && doc.code[i + 1..]
                    .iter()
                    .find(|b| !b.is_ascii_whitespace())
                    .is_some_and(|b| matches!(b, b'}' | b']'))
        })
        .collect();
    for at in commas {
        doc.report(
            "json-trailing-comma",
            "error",
            "JSON does not allow a comma after the last item.",
            (at, at + 1),
            Some(("Remove the comma", at, at + 1, String::new())),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(path: &str, text: &str) -> Vec<String> {
        check(path, text)
            .findings
            .into_iter()
            .map(|f| f.rule)
            .collect()
    }

    /// Applies the first fix the way an editor would, in UTF-16 units.
    fn fixed(path: &str, text: &str) -> String {
        let fix = check(path, text).findings[0].fix.clone().expect("a fix");
        let mut units: Vec<u16> = text.encode_utf16().collect();
        units.splice(fix.start..fix.end, fix.text.encode_utf16());
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn go_brace_on_its_own_line_is_an_error_and_the_fix_joins_it() {
        for head in [
            "func main()",
            "func (s *S) Get(\n\ta int,\n) (int, error)",
            "\tif x := f(); x > 1",
            "\t} else if ok",
            "\tfor i := 0; i < n; i++",
            "\tswitch v",
        ] {
            let text = format!("{head}\n{{\n}}\n");
            assert_eq!(rules("a.go", &text), ["go-brace-same-line"], "{head}");
            assert_eq!(fixed("a.go", &text), format!("{head} {{\n}}\n"));
        }
    }

    #[test]
    fn go_layouts_that_compile_are_left_alone() {
        for text in [
            "func main() {\n\tx := 1\n\t{\n\t\ty()\n\t}\n}\n", // a bare block
            "func main() {\n\tfoo(\n\t\t1,\n\t)\n\t{\n\t}\n}\n",
            "func main() {\n\tfor\n\t{\n\t}\n}\n", // no semicolon after a keyword
            "type T struct\n{\n}\n",
            "func main() {\n\tif x { y() }\n\t{\n\t}\n}\n",
            "var s = `\nfunc main()\n{\n}\n    spaces\n`\n",
            "/*\nfunc main()\n{\n*/\n// if x\n",
            "x := a.\n\tB().\n\tC()\n",
            "x := []float64{\n\t.5,\n}\n",
        ] {
            assert_eq!(rules("a.go", text), Vec::<String>::new(), "{text}");
        }
    }

    #[test]
    fn a_go_switch_brace_compiles_but_changes_meaning_so_it_is_a_warning() {
        let of = |text: &str| check("a.go", text).findings[0].severity.clone();
        assert_eq!(of("\tswitch f()\n\t{\n\t}\n"), "warning");
        assert_eq!(of("\tif f()\n\t{\n\t}\n"), "error");
    }

    #[test]
    fn go_else_dot_and_spaces() {
        let text = "\tif x {\n\t}\n\telse {\n\t}\n";
        assert_eq!(rules("a.go", text), ["go-else-same-line"]);
        assert_eq!(fixed("a.go", text), "\tif x {\n\t} else {\n\t}\n");
        let text = "\ta := b()\n\t\t.C()\n";
        assert_eq!(rules("a.go", text), ["go-leading-dot"]);
        assert_eq!(fixed("a.go", text), "\ta := b().\n\t\tC()\n");
        let report = check("a.go", "func f() {\n    a()\n    b()\n}\n");
        assert_eq!(report.findings.len(), 1, "one note per file, not per line");
        assert!(report.findings[0].message.contains("2 lines"));
    }

    #[test]
    fn a_fix_never_joins_code_onto_a_comment() {
        let report = check("a.go", "func main() // entry\n{\n}\n");
        assert_eq!(report.findings[0].rule, "go-brace-same-line");
        assert!(report.findings[0].fix.is_none());
    }

    #[test]
    fn a_comment_before_the_brace_or_else_is_kept_whole() {
        let brace = check("a.go", "func main()\n/* note */ {\n}\n");
        assert_eq!(brace.findings[0].rule, "go-brace-same-line");
        assert_eq!((brace.findings[0].start, brace.findings[0].end), (23, 24));
        assert!(brace.findings[0].fix.is_none());
        let other = check("a.go", "}\n\t/* c */ else {\n");
        assert_eq!(other.findings[0].rule, "go-else-same-line");
        assert_eq!((other.findings[0].start, other.findings[0].end), (11, 15));
        assert!(other.findings[0].fix.is_none());
        let dot = check("a.go", "\ta := b()\n\t\t/* d */ .C()\n");
        assert_eq!(dot.findings[0].rule, "go-leading-dot");
        assert_eq!(dot.findings[0].start, 20);
        assert!(dot.findings[0].fix.is_none());
        // The comment ends on the brace's own line, on a multi-byte character.
        let text = "func main()\n/*\n\u{e9}*/{";
        let split = check("a.go", text).findings.remove(0);
        assert_eq!((split.start, split.end), (18, 19));
        assert!(split.fix.is_none());
        // The shell rules place their fix by the same measure; a comment can't precede there.
        assert_eq!(fixed("a.sh", "\t a = 1\n"), "\t a=1\n");
    }

    #[test]
    fn python_indentation_and_colons() {
        assert_eq!(rules("a.py", "if x:\n    a\n\tb\n"), ["python-indent"]);
        assert_eq!(
            rules("a.py", "if x:\n        a\n    b\n"),
            ["python-indent"]
        );
        assert_eq!(
            fixed("a.py", "def f(a)  # note\n    pass\n"),
            "def f(a):  # note\n    pass\n"
        );
        let fine = "@d\nasync def f(\n    a,\n  b):\n    '''\n doc\n    '''\n    x = [\n  1]\n    y = 1 + \\\n  2\n    if (a\n        and b):\n        pass\n    z = 1 if a else 2\nelse_ = 1\n";
        assert_eq!(rules("a.py", fine), Vec::<String>::new());
    }

    #[test]
    fn javascript_line_breaks_that_change_meaning() {
        assert_eq!(
            rules("a.ts", "function f() {\n  return\n    a + b\n}\n"),
            ["js-return-newline"]
        );
        assert_eq!(
            rules("a.ts", "throw\n  new Error()\n"),
            ["js-throw-newline"]
        );
        for text in [
            "if (x) return\nfoo()\n",
            "function f() {\n  return\n}\n",
            "return (\n  a\n)\n",
            "// return\n  a\n",
            "const q = /[/\"]/;\nconst s = \"return\"\n",
            "it.return\n  .x()\n",
        ] {
            assert_eq!(rules("a.ts", text), Vec::<String>::new(), "{text}");
        }
    }

    #[test]
    fn an_if_that_ends_in_a_semicolon() {
        assert_eq!(
            fixed("a.c", "if (f(a));\n{ b(); }\n"),
            "if (f(a))\n{ b(); }\n"
        );
        for text in [
            "#if (X)\n;\n",
            "if (a) { ; }\n",
            "x.if(a);\n",
            "if (a); else b();\n",
            "char *s = \"if (a);\";\n",
        ] {
            assert_eq!(rules("a.cpp", text), Vec::<String>::new(), "{text}");
        }
    }

    #[test]
    fn shell_spacing() {
        assert_eq!(fixed("a.sh", "name = \"x\"\n"), "name=\"x\"\n");
        assert_eq!(
            fixed("a.sh", "if [\"$a\" = b ]; then\n"),
            "if [ \"$a\" = b ]; then\n"
        );
        let fine = "a=1\nif [ \"$a\" = b ]; then x; fi\nif [[ $a == b ]]; then x; fi\ncat <<'EOF'\nkey = value\nEOF\necho 'it\nb = c'\nfoo \\\n  b = c\n";
        assert_eq!(rules("a.sh", fine), Vec::<String>::new());
    }

    #[test]
    fn yaml_and_make_care_about_tabs_in_opposite_directions() {
        assert_eq!(rules("a.yml", "a:\n\tb: 1\n"), ["yaml-tab-indent"]);
        assert_eq!(
            rules("a.yml", "a:\n  b: 1\t# it's fine\nc: [\n\t1]\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            fixed("Makefile", "all: a\n    echo hi\n"),
            "all: a\n\techo hi\n"
        );
        let fine = "V := 1\nifdef X\n  Y = 2\nendif\nall: a \\\n   b\n\techo hi\nC = a \\\n  b\n";
        assert_eq!(rules("Makefile", fine), Vec::<String>::new());
    }

    #[test]
    fn json_commas_and_comments_but_not_in_jsonc_files() {
        assert_eq!(fixed("a.json", "{\"a\": [1, 2,]}"), "{\"a\": [1, 2]}");
        assert_eq!(
            rules("a.json", "{\"u\": \"http://x,}\"} // no\n"),
            ["json-comment"]
        );
        for path in [
            "tsconfig.json",
            "x/.vscode/settings.json",
            "a.jsonc",
            "a.rs",
        ] {
            assert_eq!(
                rules(path, "{\"a\": 1,} // x"),
                Vec::<String>::new(),
                "{path}"
            );
        }
    }

    #[test]
    fn a_native_buffer_takes_a_fix_as_one_undo_step_and_refuses_a_stale_one() {
        for (text, want) in [
            (
                "// \u{1F600}\nfunc f()\n{\n}\n",
                "// \u{1F600}\nfunc f() {\n}\n",
            ),
            (
                "// \u{e9}\r\nfunc f()\r\n{\r\n}\r\n",
                "// \u{e9}\r\nfunc f() {\r\n}\r\n",
            ),
            ("\u{feff}func f()\n{\n}\n", "\u{feff}func f() {\n}\n"),
        ] {
            let mut buffer = TextBuffer::new(text);
            // Typing just before must not be undone together with the fix.
            buffer.set_cursor(buffer.end());
            buffer.insert("x");
            let typed = buffer.to_saved();
            let checked = buffer.text();
            let report = check("a.go", &checked);
            assert_eq!(report.findings.len(), 1, "{text:?}");
            assert!(apply_fix(&mut buffer, &checked, &report.findings[0]));
            assert_eq!(buffer.to_saved(), format!("{want}x"));
            assert!(!apply_fix(&mut buffer, &checked, &report.findings[0]));
            assert_eq!(buffer.to_saved(), format!("{want}x"));
            assert!(buffer.undo());
            assert_eq!(buffer.to_saved(), typed);
        }
    }

    #[test]
    fn offsets_are_utf16_and_lines_are_one_based() {
        let text = "// \u{1F600}\u{e9}\nfunc main()\n{\n}\n";
        let f = check("a.go", text).findings.remove(0);
        assert_eq!(f.line, 3);
        let units: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(units[f.start..f.end], [u16::from(b'{')]);
        assert!(fixed("a.go", text).contains("main() {"));
    }

    #[test]
    fn caps_are_reported() {
        let many = check("a.json", &"[1,],".repeat(MAX_GUARD_FINDINGS + 5));
        assert_eq!(many.findings.len(), MAX_GUARD_FINDINGS);
        assert!(many.truncated);
        assert!(check("a.go", &"x".repeat(MAX_GUARD_BYTES + 1))
            .skipped
            .is_some());
    }

    #[test]
    fn the_cap_keeps_the_first_findings_by_position() {
        let text = "x".repeat(10 * MAX_GUARD_FINDINGS);
        let lexed = (text.clone().into_bytes(), Vec::new());
        let mut doc = Doc::new(&text, lexed);
        // Reported backwards, then once more at places already seen.
        for at in (0..text.len()).rev().chain(0..text.len()) {
            doc.report("rule", "error", "m", (at, at + 1), None);
            assert!(doc.found.len() < 2 * MAX_GUARD_FINDINGS);
        }
        let report = doc.finish();
        assert!(report.truncated);
        let starts: Vec<usize> = report.findings.iter().map(|f| f.start).collect();
        let first: Vec<usize> = (0..MAX_GUARD_FINDINGS / 2).flat_map(|i| [i, i]).collect();
        assert_eq!(starts, first);
    }

    /// A header longer than the look-back is left alone, not traced to the
    /// start of the file once for every brace.
    #[test]
    fn a_go_header_past_the_look_back_is_not_judged() {
        let short = "func f(a int)\n{\n}\n";
        assert_eq!(check("a.go", short).findings[0].rule, "go-brace-same-line");
        let long = format!("func f({}b int)\n{{\n}}\n", "a, ".repeat(1_000));
        assert!(check("a.go", &long).findings.is_empty());
    }

    /// Each of these made a rule rescan the file per line while it was written.
    /// Linear work takes milliseconds; the limit only has to catch quadratic.
    #[test]
    fn pathological_text_stays_linear() {
        for (path, unit) in [
            ("a.go", "\n"),
            ("a.go", ")\n"),
            ("a.go", ")\n{\n"),
            ("a.go", "/*\n"),
            ("a.js", "return\n\n\n"),
            ("a.js", "/[ "),
            ("a.c", "if("),
            ("a.c", "if()"),
            ("a.sh", "<<A\n"),
            ("a.sh", "<<1"),
            ("a.sh", "<<"),
            ("a.sh", "<<- "),
            ("a.py", " \n"),
            ("a.json", " ,"),
        ] {
            let text = unit.repeat(MAX_GUARD_BYTES / 8 / unit.len());
            let started = std::time::Instant::now();
            check(path, &text);
            assert!(started.elapsed().as_secs() < 5, "{path} {unit:?}");
        }
    }

    #[test]
    fn unfinished_text_never_panics() {
        let seeds = [
            "func f(\n{\n",
            "if (",
            "\"\\",
            "'''",
            "`\u{1F600}",
            "/*",
            "/[\\",
            "<<",
            "<<EOF\n\u{e9}",
            "return\n",
            "\r\n\t{\r",
            "}\n.é()",
            "if [",
            "async",
            "else",
        ];
        for path in [
            "a.go", "a.py", "a.ts", "a.c", "a.sh", "a.yml", "Makefile", "a.json",
        ] {
            for a in seeds {
                for b in seeds {
                    let text = format!("{a}{b}");
                    for (cut, _) in text.char_indices() {
                        check(path, &text[..cut]);
                    }
                    check(path, &text);
                }
            }
        }
    }
}

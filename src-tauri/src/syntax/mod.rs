//! Syntax highlighting via MarkDev Tree-sitter (fast path) and `syntect`
//! fallback (100+ languages).
//!
//! Offsets are UTF-16 code units, matching JavaScript string indices. The
//! six grammars MarkDev ships (rust, swift, js/ts, python, json, bash) run on
//! Tree-sitter first; every other recognized language or extension falls back
//! to a cached `syntect::parsing::SyntaxSet` (pure-Rust `fancy-regex` engine)
//! mapping TextMate scopes onto the shared frontend token palette.

use std::collections::HashSet;
use std::sync::OnceLock;

pub use markdev_highlight::MAX_HIGHLIGHT_CODE_BYTES;
use markdev_highlight::{
    highlight_checked, supports_checked, HighlightError, HighlightKind,
    MAX_HIGHLIGHT_LANGUAGE_BYTES, MAX_HIGHLIGHT_SPANS,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use crate::engine::git_reader::GitReader;
use crate::ipc_error::CommandError;

/// Lines longer than this are skipped by the regex-based `syntect` fallback to
/// keep worst-case line parsing bounded on minified files.
const MAX_SYNTECT_LINE_BYTES: usize = 16 * 1024;
const UTF16_CHECKPOINT_BYTES: usize = 64;

/// Maximum combined UTF-8 bytes accepted in a single batch highlight IPC call.
pub const MAX_BATCH_HIGHLIGHT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum number of file entries accepted in a single batch highlight IPC call.
pub const MAX_BATCH_HIGHLIGHT_FILES: usize = 256;

/// One highlighted range, ready for the frontend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyntaxHighlightSpan {
    /// UTF-16 start offset into the input.
    pub start: u32,
    /// UTF-16 end offset (exclusive).
    pub end: u32,
    /// Token class name shared with the TypeScript palette.
    pub kind: String,
}

/// Line-local UTF-16 highlight spans for one line.
///
/// For whole-blob local diff highlighting (`cmd_highlight_diff_files`), `line`
/// is the 1-based line number requested from the blob. For patch-fragment batch
/// highlighting (`cmd_syntax_highlight_batch`), `line` is the 0-based line index
/// within that entry's `code`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HighlightedLine {
    pub line: u32,
    pub spans: Vec<SyntaxHighlightSpan>,
}

/// One patch-fragment entry in `cmd_syntax_highlight_batch`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchHighlightEntry {
    pub file_key: String,
    pub language_hint: String,
    pub code: String,
}

/// Highlighted lines for one entry in `cmd_syntax_highlight_batch`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchHighlightResult {
    pub file_key: String,
    pub lines: Vec<HighlightedLine>,
}

/// One file in a local diff batch request (`cmd_highlight_diff_files`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffFileHighlightRequest {
    pub file_key: String,
    pub file_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_file_path: Option<String>,
    /// Revision for the old blob: `":worktree"`, `":index"`, a commit/ref, or `None` to skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_rev: Option<String>,
    /// Revision for the new blob: `":worktree"`, `":index"`, a commit/ref, or `None` to skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_rev: Option<String>,
    /// 1-based line numbers requested from the old side.
    pub old_lines: Vec<u32>,
    /// 1-based line numbers requested from the new side.
    pub new_lines: Vec<u32>,
    /// Optional newline-joined patch fragment corresponding 1:1 with `old_lines`,
    /// used when the full old blob is missing, binary, or exceeds 1 MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_old_code: Option<String>,
    /// Optional newline-joined patch fragment corresponding 1:1 with `new_lines`,
    /// used when the full new blob is missing, binary, or exceeds 1 MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_new_code: Option<String>,
}

/// Highlighted line spans for one file in `cmd_highlight_diff_files`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffFileHighlightResult {
    pub file_key: String,
    pub old_lines: Vec<HighlightedLine>,
    pub new_lines: Vec<HighlightedLine>,
    pub used_fallback: bool,
}

/// Whether Waylode can highlight `language` (via Tree-sitter or `syntect`).
pub fn supports(language: &str) -> bool {
    let Ok(key) = normalized_language(language) else {
        return false;
    };
    if key.is_empty() || matches!(key.as_str(), "plaintext" | "text" | "txt") {
        return false;
    }
    if supports_checked(key.as_str()).unwrap_or(false) {
        return true;
    }
    find_syntect_syntax(syntax_set(), key.as_str()).is_some()
}

/// Highlights `code` as `language`, returning UTF-16 spans.
///
/// An unknown language yields an empty list (not an error) — the frontend
/// falls back to its regex tokenizer. Bound / grammar failures are errors
/// so a truncated answer cannot look complete.
pub fn highlight(language: &str, code: &str) -> Result<Vec<SyntaxHighlightSpan>, String> {
    if code.len() > MAX_HIGHLIGHT_CODE_BYTES {
        return Err("code exceeds highlight size limit".into());
    }
    let key = normalized_language(language)?;
    if code.is_empty() || key.is_empty() || matches!(key.as_str(), "plaintext" | "text" | "txt") {
        return Ok(Vec::new());
    }

    if supports_checked(key.as_str()).unwrap_or(false) {
        let spans = highlight_checked(key.as_str(), code).map_err(describe_error)?;
        return Ok(spans
            .into_iter()
            .map(|span| SyntaxHighlightSpan {
                start: span.start,
                end: span.end,
                kind: kind_name(span.kind).to_string(),
            })
            .collect());
    }

    highlight_with_syntect(key.as_str(), code)
}

/// Derives a language hint from a file path, filename, or extension.
///
/// Frontend callers can pass raw repo paths (e.g. `src/App.kt`, `Dockerfile`,
/// `infra/main.tf`, `Gemfile`) without filtering through a small JS enum.
pub fn language_hint_from_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let basename = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if basename.is_empty() {
        return String::new();
    }
    let lower = basename.to_lowercase();
    match lower.as_str() {
        "dockerfile" | "containerfile" => return "dockerfile".to_string(),
        "makefile" | "gnumakefile" | "justfile" => return "makefile".to_string(),
        "cmakelists.txt" => return "cmake".to_string(),
        "gemfile" | "rakefile" | "podfile" | "fastfile" | "vagrantfile" | "brewfile" => {
            return "rb".to_string();
        }
        "cargo.lock" => return "toml".to_string(),
        ".bashrc" | ".bash_profile" | ".zshrc" | ".zprofile" | ".profile" => {
            return "sh".to_string();
        }
        ".env" => return "ini".to_string(),
        _ => {}
    }
    if lower.starts_with("dockerfile.") || lower.starts_with("containerfile.") {
        return "dockerfile".to_string();
    }
    if lower.starts_with(".env.") {
        return "ini".to_string();
    }
    if let Some(dot) = lower.rfind('.') {
        if dot + 1 < lower.len() {
            let ext = &lower[dot + 1..];
            if dot > 0 || !ext.is_empty() {
                return ext.to_string();
            }
        }
    }
    lower
}

fn normalized_language(language: &str) -> Result<String, String> {
    if language.as_bytes().contains(&0) {
        return Err("language or code contains an interior NUL".into());
    }
    let trimmed = language.trim();
    // If a caller passes a path or filename containing `/` or `\` or a filename
    // prefix before `.`, derive the extension/filename hint before length check.
    let candidate =
        if trimmed.contains(['/', '\\']) || (trimmed.contains('.') && !trimmed.starts_with('.')) {
            language_hint_from_path(trimmed)
        } else {
            trimmed.strip_prefix('.').unwrap_or(trimmed).to_lowercase()
        };
    if candidate.len() > MAX_HIGHLIGHT_LANGUAGE_BYTES {
        return Err("language identifier too long".into());
    }
    Ok(candidate)
}

/// Slices document-level UTF-16 `spans` into line-local UTF-16 spans.
///
/// When `requested_lines` is `Some(nums)`, `nums` are 1-based line numbers and
/// only matching lines with non-empty spans are returned (with `line` set to the
/// 1-based line number). When `requested_lines` is `None`, all 0-based lines
/// with non-empty spans are returned.
pub fn slice_spans_by_line(
    code: &str,
    spans: &[SyntaxHighlightSpan],
    requested_lines: Option<&[u32]>,
) -> Vec<HighlightedLine> {
    if code.is_empty() || spans.is_empty() {
        return Vec::new();
    }

    // Build per-line UTF-16 start/end offsets (excluding `\r` and `\n`).
    let mut line_bounds: Vec<(u32, u32)> = Vec::new();
    let mut offset_utf16: u32 = 0;
    for raw_line in code.split('\n') {
        let visible = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let visible_utf16 = visible.encode_utf16().count() as u32;
        let raw_utf16 = raw_line.encode_utf16().count() as u32;
        line_bounds.push((offset_utf16, offset_utf16 + visible_utf16));
        offset_utf16 = offset_utf16.saturating_add(raw_utf16).saturating_add(1);
    }

    let filter: Option<HashSet<usize>> = requested_lines.map(|nums| {
        nums.iter()
            .filter_map(|&n| n.checked_sub(1).map(|idx| idx as usize))
            .filter(|&idx| idx < line_bounds.len())
            .collect()
    });
    if matches!(&filter, Some(set) if set.is_empty()) {
        return Vec::new();
    }

    let mut per_line: Vec<(usize, Vec<SyntaxHighlightSpan>)> = Vec::new();
    let mut line_idx = 0usize;

    for span in spans {
        if span.end <= span.start {
            continue;
        }
        // Advance `line_idx` to the first line that could intersect `span`.
        while line_idx < line_bounds.len() && line_bounds[line_idx].1 <= span.start {
            line_idx += 1;
        }
        let mut cursor = line_idx;
        while cursor < line_bounds.len() {
            let (l_start, l_end) = line_bounds[cursor];
            if l_start >= span.end {
                break;
            }
            if filter.as_ref().is_none_or(|set| set.contains(&cursor)) {
                let seg_start = span.start.max(l_start);
                let seg_end = span.end.min(l_end);
                if seg_end > seg_start {
                    let local = SyntaxHighlightSpan {
                        start: seg_start - l_start,
                        end: seg_end - l_start,
                        kind: span.kind.clone(),
                    };
                    if let Some(last) = per_line.last_mut() {
                        if last.0 == cursor {
                            last.1.push(local);
                        } else {
                            per_line.push((cursor, vec![local]));
                        }
                    } else {
                        per_line.push((cursor, vec![local]));
                    }
                }
            }
            if span.end <= l_end {
                break;
            }
            cursor += 1;
        }
    }

    // Because spans are sorted and non-overlapping, lines are almost always in
    // strictly increasing order; normalize just in case a multi-line span and a
    // subsequent span land out of order.
    let mut out: Vec<HighlightedLine> = Vec::with_capacity(per_line.len());
    let one_based = requested_lines.is_some();
    for (idx, line_spans) in per_line {
        let line_num = if one_based {
            (idx + 1) as u32
        } else {
            idx as u32
        };
        if let Some(existing) = out.iter_mut().find(|entry| entry.line == line_num) {
            existing.spans.extend(line_spans);
        } else {
            out.push(HighlightedLine {
                line: line_num,
                spans: line_spans,
            });
        }
    }
    out
}

/// Highlights a batch of patch fragments in parallel on the `rayon` thread pool.
pub fn highlight_batch(
    entries: Vec<BatchHighlightEntry>,
) -> Result<Vec<BatchHighlightResult>, String> {
    if entries.len() > MAX_BATCH_HIGHLIGHT_FILES {
        return Err(format!(
            "batch highlight exceeds limit of {MAX_BATCH_HIGHLIGHT_FILES} files"
        ));
    }
    let total_bytes: usize = entries.iter().map(|e| e.code.len()).sum();
    if total_bytes > MAX_BATCH_HIGHLIGHT_BYTES {
        return Err(format!(
            "batch highlight payload exceeds {} MiB limit",
            MAX_BATCH_HIGHLIGHT_BYTES / (1024 * 1024)
        ));
    }

    Ok(entries
        .into_par_iter()
        .map(|entry| {
            let lines = if entry.code.is_empty() || entry.code.len() > MAX_HIGHLIGHT_CODE_BYTES {
                Vec::new()
            } else {
                let hint = language_hint_from_path(&entry.language_hint);
                match highlight(&hint, &entry.code) {
                    Ok(spans) => slice_spans_by_line(&entry.code, &spans, None),
                    Err(_) => Vec::new(),
                }
            };
            BatchHighlightResult {
                file_key: entry.file_key,
                lines,
            }
        })
        .collect())
}

fn highlight_diff_side(
    repo_path: &str,
    file_path: &str,
    rev: Option<&str>,
    requested_lines: &[u32],
    fallback_code: Option<&str>,
) -> (Vec<HighlightedLine>, bool) {
    if requested_lines.is_empty() || file_path.is_empty() {
        return (Vec::new(), false);
    }
    let hint = language_hint_from_path(file_path);
    if !supports(&hint) {
        return (Vec::new(), false);
    }

    if let Some(rev_str) = rev {
        if let Some(blob_text) = GitReader::read_highlight_blob_text(
            repo_path,
            file_path,
            rev_str,
            MAX_HIGHLIGHT_CODE_BYTES,
        ) {
            if let Ok(spans) = highlight(&hint, &blob_text) {
                return (
                    slice_spans_by_line(&blob_text, &spans, Some(requested_lines)),
                    false,
                );
            }
        }
    }

    // Fallback: highlight the patch fragment when the full blob is missing,
    // binary, untracked, or exceeds MAX_HIGHLIGHT_CODE_BYTES (1 MiB).
    if let Some(code) = fallback_code {
        if !code.is_empty() && code.len() <= MAX_HIGHLIGHT_CODE_BYTES {
            if let Ok(spans) = highlight(&hint, code) {
                let sliced = slice_spans_by_line(code, &spans, None);
                let remapped = sliced
                    .into_iter()
                    .filter_map(|hl| {
                        requested_lines
                            .get(hl.line as usize)
                            .copied()
                            .map(|line_no| HighlightedLine {
                                line: line_no,
                                spans: hl.spans,
                            })
                    })
                    .collect();
                return (remapped, true);
            }
        }
    }

    (Vec::new(), true)
}

/// Highlights a batch of local diff files by loading full old/new blobs when
/// available, running `highlight()` in parallel with `rayon`, and slicing exact
/// spans for the requested line numbers.
pub fn highlight_diff_files(
    repo_path: &str,
    requests: Vec<DiffFileHighlightRequest>,
) -> Result<Vec<DiffFileHighlightResult>, CommandError> {
    if requests.len() > MAX_BATCH_HIGHLIGHT_FILES {
        return Err(format!(
            "diff highlight batch exceeds limit of {MAX_BATCH_HIGHLIGHT_FILES} files"
        )
        .into());
    }
    let total_fallback_bytes: usize = requests
        .iter()
        .map(|r| {
            r.fallback_old_code.as_deref().map_or(0, str::len)
                + r.fallback_new_code.as_deref().map_or(0, str::len)
        })
        .sum();
    if total_fallback_bytes > MAX_BATCH_HIGHLIGHT_BYTES {
        return Err(format!(
            "diff highlight batch payload exceeds {} MiB limit",
            MAX_BATCH_HIGHLIGHT_BYTES / (1024 * 1024)
        )
        .into());
    }

    Ok(requests
        .into_par_iter()
        .map(|req| {
            let old_path = req.old_file_path.as_deref().unwrap_or(&req.file_path);
            let (old_lines, old_fallback) = highlight_diff_side(
                repo_path,
                old_path,
                req.old_rev.as_deref(),
                &req.old_lines,
                req.fallback_old_code.as_deref(),
            );
            let (new_lines, new_fallback) = highlight_diff_side(
                repo_path,
                &req.file_path,
                req.new_rev.as_deref(),
                &req.new_lines,
                req.fallback_new_code.as_deref(),
            );
            DiffFileHighlightResult {
                file_key: req.file_key,
                old_lines,
                new_lines,
                used_fallback: old_fallback || new_fallback,
            }
        })
        .collect())
}

fn syntax_set() -> &'static SyntaxSet {
    static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn find_syntect_syntax<'a>(ss: &'a SyntaxSet, key: &str) -> Option<&'a SyntaxReference> {
    if key.is_empty() || matches!(key, "plaintext" | "text" | "txt") {
        return None;
    }
    if let Some(syntax) = ss.find_syntax_by_token(key) {
        if syntax.name != "Plain Text" {
            return Some(syntax);
        }
    }

    let aliases: &[&str] = match key {
        "svelte" => &["html"],
        "typescript" | "ts" | "mts" | "cts" | "tsx" | "jsx" | "mjs" | "cjs" => &["ts", "js"],
        "toml" | "ini" | "conf" | "env" | "properties" => &["toml", "ini", "yaml"],
        "kt" | "kts" | "kotlin" => &["kotlin", "kt", "java", "scala"],
        "dockerfile" | "containerfile" => &["dockerfile", "sh"],
        "makefile" | "justfile" | "mk" => &["Makefile", "sh"],
        "golang" => &["go"],
        "cpp" | "cxx" | "cc" | "hpp" | "hxx" | "c++" => &["cpp", "c"],
        "csharp" | "c#" | "cs" => &["cs"],
        "scss" | "sass" | "less" => &["scss", "css"],
        "markdown" | "mdx" | "md" => &["md"],
        "svg" | "xhtml" | "plist" => &["xml"],
        "hcl" | "tf" | "tfvars" => &["hcl", "yaml"],
        "zsh" | "fish" | "ksh" | "shell" | "sh" => &["sh"],
        "yml" | "yaml" => &["yaml"],
        "postgres" | "postgresql" | "sqlite" | "mysql" | "plsql" => &["sql"],
        _ => &[],
    };

    for candidate in aliases {
        if let Some(syntax) = ss
            .find_syntax_by_token(candidate)
            .or_else(|| ss.find_syntax_by_name(candidate))
        {
            if syntax.name != "Plain Text" {
                return Some(syntax);
            }
        }
    }

    None
}

struct ScopeMatcher {
    comment: Scope,
    escape: Scope,
    string: Scope,
    numeric: Scope,
    constant: Scope,
    operator: Scope,
    keyword: Scope,
    storage: Scope,
    entity_func: Scope,
    support_func: Scope,
    var_func: Scope,
    entity_type: Scope,
    entity_class: Scope,
    entity_struct: Scope,
    entity_enum: Scope,
    entity_interface: Scope,
    entity_tag: Scope,
    support_type: Scope,
    support_class: Scope,
    inherited_class: Scope,
    attribute: Scope,
    annotation: Scope,
    decorator: Scope,
    preprocessor: Scope,
    property_name: Scope,
    entity_section: Scope,
    punctuation: Scope,
    variable: Scope,
    markup_heading: Scope,
    markup_raw: Scope,
    markup_link: Scope,
    markup_bold: Scope,
    markup_italic: Scope,
}

fn scope_matcher() -> &'static ScopeMatcher {
    static MATCHER: OnceLock<ScopeMatcher> = OnceLock::new();
    MATCHER.get_or_init(|| {
        let s = |name: &str| Scope::new(name).expect("static valid syntect scope");
        ScopeMatcher {
            comment: s("comment"),
            escape: s("constant.character.escape"),
            string: s("string"),
            numeric: s("constant.numeric"),
            constant: s("constant"),
            operator: s("keyword.operator"),
            keyword: s("keyword"),
            storage: s("storage"),
            entity_func: s("entity.name.function"),
            support_func: s("support.function"),
            var_func: s("variable.function"),
            entity_type: s("entity.name.type"),
            entity_class: s("entity.name.class"),
            entity_struct: s("entity.name.struct"),
            entity_enum: s("entity.name.enum"),
            entity_interface: s("entity.name.interface"),
            entity_tag: s("entity.name.tag"),
            support_type: s("support.type"),
            support_class: s("support.class"),
            inherited_class: s("entity.other.inherited-class"),
            attribute: s("entity.other.attribute-name"),
            annotation: s("meta.annotation"),
            decorator: s("meta.decorator"),
            preprocessor: s("meta.preprocessor"),
            property_name: s("support.type.property-name"),
            entity_section: s("entity.name.section"),
            punctuation: s("punctuation"),
            variable: s("variable"),
            markup_heading: s("markup.heading"),
            markup_raw: s("markup.raw"),
            markup_link: s("markup.underline.link"),
            markup_bold: s("markup.bold"),
            markup_italic: s("markup.italic"),
        }
    })
}

fn kind_from_scope_stack(stack: &[Scope]) -> Option<&'static str> {
    let m = scope_matcher();
    // Walk innermost-to-outermost so nested interpolations/types win over an
    // enclosing string or block scope.
    for &scope in stack.iter().rev() {
        if m.comment.is_prefix_of(scope) {
            return Some("comment");
        }
        if m.escape.is_prefix_of(scope) || m.string.is_prefix_of(scope) {
            return Some("string");
        }
        if m.numeric.is_prefix_of(scope) {
            return Some("number");
        }
        if m.operator.is_prefix_of(scope) {
            return Some("operator");
        }
        if m.keyword.is_prefix_of(scope) || m.storage.is_prefix_of(scope) {
            return Some("keyword");
        }
        if m.entity_func.is_prefix_of(scope)
            || m.support_func.is_prefix_of(scope)
            || m.var_func.is_prefix_of(scope)
        {
            return Some("function");
        }
        if m.property_name.is_prefix_of(scope) || m.entity_section.is_prefix_of(scope) {
            return Some("attribute");
        }
        if m.entity_type.is_prefix_of(scope)
            || m.entity_class.is_prefix_of(scope)
            || m.entity_struct.is_prefix_of(scope)
            || m.entity_enum.is_prefix_of(scope)
            || m.entity_interface.is_prefix_of(scope)
            || m.entity_tag.is_prefix_of(scope)
            || m.support_type.is_prefix_of(scope)
            || m.support_class.is_prefix_of(scope)
            || m.inherited_class.is_prefix_of(scope)
        {
            return Some("type");
        }
        if m.attribute.is_prefix_of(scope)
            || m.annotation.is_prefix_of(scope)
            || m.decorator.is_prefix_of(scope)
            || m.preprocessor.is_prefix_of(scope)
        {
            return Some("attribute");
        }
        if m.constant.is_prefix_of(scope) || m.variable.is_prefix_of(scope) {
            return Some("variable");
        }
        if m.punctuation.is_prefix_of(scope) {
            return Some("punctuation");
        }
        if m.markup_heading.is_prefix_of(scope) || m.markup_bold.is_prefix_of(scope) {
            return Some("keyword");
        }
        if m.markup_raw.is_prefix_of(scope) || m.markup_italic.is_prefix_of(scope) {
            return Some("string");
        }
        if m.markup_link.is_prefix_of(scope) {
            return Some("attribute");
        }
    }
    None
}

fn highlight_with_syntect(language: &str, code: &str) -> Result<Vec<SyntaxHighlightSpan>, String> {
    let ss = syntax_set();
    let Some(syntax) = find_syntect_syntax(ss, language) else {
        return Ok(Vec::new());
    };

    let mapper = ByteToUtf16::new(code);
    let mut parse_state = ParseState::new(syntax);
    let mut scope_stack = ScopeStack::new();
    let mut spans: Vec<SyntaxHighlightSpan> = Vec::new();
    let mut line_offset = 0usize;

    for line in LinesWithEndings::from(code) {
        let line_len = line.len();
        if line_len <= MAX_SYNTECT_LINE_BYTES {
            let ops = parse_state
                .parse_line(line, ss)
                .map_err(|err| format!("syntect failed to parse line: {err}"))?;

            let mut pos = 0usize;
            for (end, op) in ops.into_iter().chain(std::iter::once((
                line_len,
                syntect::parsing::ScopeStackOp::Noop,
            ))) {
                let clamped_end = end.min(line_len);
                if clamped_end > pos {
                    if let Some(kind) = kind_from_scope_stack(scope_stack.as_slice()) {
                        let visible_end = trim_line_ending(line, pos, clamped_end);
                        if visible_end > pos {
                            let start_utf16 = mapper.to_utf16(line_offset + pos);
                            let end_utf16 = mapper.to_utf16(line_offset + visible_end);
                            if end_utf16 > start_utf16 {
                                push_span(&mut spans, start_utf16, end_utf16, kind)?;
                            }
                        }
                    }
                    pos = clamped_end;
                }
                let _ = scope_stack.apply(&op);
            }
        }
        line_offset += line_len;
    }

    Ok(spans)
}

fn trim_line_ending(line: &str, start: usize, mut end: usize) -> usize {
    let bytes = line.as_bytes();
    while end > start && matches!(bytes[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    end
}

fn push_span(
    spans: &mut Vec<SyntaxHighlightSpan>,
    start: u32,
    end: u32,
    kind: &'static str,
) -> Result<(), String> {
    if let Some(last) = spans.last_mut() {
        if last.kind == kind && last.end == start {
            last.end = end;
            return Ok(());
        }
    }
    if spans.len() >= MAX_HIGHLIGHT_SPANS {
        return Err("highlight produced too many spans".into());
    }
    spans.push(SyntaxHighlightSpan {
        start,
        end,
        kind: kind.to_string(),
    });
    Ok(())
}

/// Byte to UTF-16 offset mapping, with an ASCII fast path.
struct ByteToUtf16<'a> {
    text: &'a str,
    checkpoints: Option<Vec<(u32, u32)>>,
    len: u32,
}

impl<'a> ByteToUtf16<'a> {
    fn new(text: &'a str) -> Self {
        if text.is_ascii() {
            return Self {
                text,
                checkpoints: None,
                len: text.len() as u32,
            };
        }
        let mut checkpoints = Vec::with_capacity(text.len() / UTF16_CHECKPOINT_BYTES + 2);
        let mut utf16 = 0u32;
        let mut last_checkpoint = 0usize;
        for (byte, ch) in text.char_indices() {
            if byte == 0 || byte.saturating_sub(last_checkpoint) >= UTF16_CHECKPOINT_BYTES {
                checkpoints.push((byte as u32, utf16));
                last_checkpoint = byte;
            }
            utf16 += ch.len_utf16() as u32;
        }
        if checkpoints.last().map(|&(byte, _)| byte as usize) != Some(text.len()) {
            checkpoints.push((text.len() as u32, utf16));
        }
        Self {
            text,
            checkpoints: Some(checkpoints),
            len: utf16,
        }
    }

    fn to_utf16(&self, byte: usize) -> u32 {
        let Some(checkpoints) = &self.checkpoints else {
            return (byte as u32).min(self.len);
        };
        let target = byte.min(self.text.len());
        let index = match checkpoints.binary_search_by_key(&(target as u32), |&(b, _)| b) {
            Ok(index) => return checkpoints[index].1,
            Err(0) => 0,
            Err(index) => index - 1,
        };
        let (start_byte, mut utf16) = checkpoints[index];
        for (relative, character) in self.text[start_byte as usize..].char_indices() {
            let character_start = start_byte as usize + relative;
            if character_start >= target
                || character_start.saturating_add(character.len_utf8()) > target
            {
                break;
            }
            utf16 += character.len_utf16() as u32;
        }
        utf16.min(self.len)
    }
}

fn kind_name(kind: u16) -> &'static str {
    match kind {
        k if k == HighlightKind::Keyword as u16 => "keyword",
        k if k == HighlightKind::String as u16 => "string",
        k if k == HighlightKind::Number as u16 => "number",
        k if k == HighlightKind::Comment as u16 => "comment",
        k if k == HighlightKind::Function as u16 => "function",
        k if k == HighlightKind::Type as u16 => "type",
        k if k == HighlightKind::Constant as u16 => "variable",
        k if k == HighlightKind::Variable as u16 => "variable",
        k if k == HighlightKind::Operator as u16 => "operator",
        k if k == HighlightKind::Punctuation as u16 => "punctuation",
        k if k == HighlightKind::Attribute as u16 => "attribute",
        _ => "text",
    }
}

fn describe_error(err: HighlightError) -> String {
    match err {
        HighlightError::CodeTooLarge => "code exceeds highlight size limit".into(),
        HighlightError::LanguageTooLong => "language identifier too long".into(),
        HighlightError::InteriorNul => "language or code contains an interior NUL".into(),
        HighlightError::TooManyEvents => "highlight produced too many events".into(),
        HighlightError::TooDeep => "highlight nesting exceeded the depth limit".into(),
        HighlightError::TooManySpans => "highlight produced too many spans".into(),
        HighlightError::Grammar => "tree-sitter grammar failed on this input".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALLOWED_KINDS: &[&str] = &[
        "keyword",
        "string",
        "number",
        "comment",
        "function",
        "type",
        "variable",
        "operator",
        "punctuation",
        "attribute",
        "text",
    ];

    fn assert_valid_spans(language: &str, code: &str, spans: &[SyntaxHighlightSpan]) {
        let utf16_len = code.encode_utf16().count() as u32;
        let mut prev_end = 0u32;
        for span in spans {
            assert!(
                span.start < span.end,
                "{language}: empty/inverted span {span:?}"
            );
            assert!(
                span.start >= prev_end,
                "{language}: overlapping/unsorted span {span:?} after {prev_end}"
            );
            assert!(
                span.end <= utf16_len,
                "{language}: span {span:?} past utf16 len {utf16_len}"
            );
            assert!(
                ALLOWED_KINDS.contains(&span.kind.as_str()),
                "{language}: unexpected kind {}",
                span.kind
            );
            prev_end = span.end;
        }
    }

    #[test]
    fn rust_produces_keyword_spans() {
        let spans = highlight("rust", "fn main() {}").expect("highlight");
        assert!(spans.iter().any(|s| s.kind == "keyword"), "{spans:?}");
        assert_valid_spans("rust", "fn main() {}", &spans);
    }

    #[test]
    fn unknown_language_is_empty_not_error() {
        let spans = highlight("klingon", "fn main() {}").expect("highlight");
        assert!(spans.is_empty());
        assert!(!supports("klingon"));
        assert!(!supports("plaintext"));
        assert!(supports("rust"));
        assert!(supports("typescript"));
        assert!(supports("shell"));
    }

    #[test]
    fn supports_many_syntect_fallback_languages() {
        for lang in [
            "go",
            ".go",
            "svelte",
            "html",
            "css",
            "sql",
            "yaml",
            "toml",
            "c",
            "cpp",
            "h",
            "java",
            "kt",
            "md",
            "xml",
            "dockerfile",
            "ruby",
            "php",
            "lua",
            "scala",
            "haskell",
            "clojure",
        ] {
            assert!(supports(lang), "expected supports({lang}) to be true");
        }
    }

    #[test]
    fn highlights_ts_go_svelte_toml_yaml_sql_and_rs() {
        let cases: &[(&str, &str)] = &[
            (
                ".ts",
                "const count: number = 42;\nfunction greet(name: string) { return `hi ${name}`; }",
            ),
            (
                ".go",
                "package main\nimport \"fmt\"\nfunc main() {\n\t// comment\n\tfmt.Println(123)\n}",
            ),
            (
                ".svelte",
                "<script>\n  let count = 1;\n</script>\n<div class=\"box\">{count}</div>",
            ),
            (
                ".toml",
                "[package]\nname = \"waylode\"\nversion = \"0.2.0\"\n# comment\nenabled = true",
            ),
            (
                ".yaml",
                "server:\n  port: 8080\n  name: \"waylode\"\n  # comment\n  enabled: true",
            ),
            (
                ".sql",
                "-- query\nSELECT id, name FROM users WHERE active = 1 LIMIT 10;",
            ),
            (".rs", "pub fn answer() -> u32 { 42 }"),
        ];

        for &(lang, code) in cases {
            let spans = highlight(lang, code).expect("highlight should succeed");
            assert!(
                !spans.is_empty(),
                "expected non-empty highlight tokens for {lang}"
            );
            assert_valid_spans(lang, code, &spans);
        }
    }

    #[test]
    fn syntect_fallback_covers_more_than_100_extensions_or_syntaxes() {
        let ss = syntax_set();
        assert!(
            ss.syntaxes().len() >= 40,
            "expected rich default syntax set, got {}",
            ss.syntaxes().len()
        );
        let distinct_extensions: std::collections::HashSet<&str> = ss
            .syntaxes()
            .iter()
            .flat_map(|s| s.file_extensions.iter().map(String::as_str))
            .collect();
        assert!(
            distinct_extensions.len() >= 100,
            "expected >= 100 supported extensions, got {}",
            distinct_extensions.len()
        );
    }

    #[test]
    fn utf16_offsets_cover_non_ascii_on_both_backends() {
        let rust_code = "let café = 1;";
        let rust_spans = highlight("rust", rust_code).expect("rust highlight");
        assert_valid_spans("rust", rust_code, &rust_spans);

        let go_code = "package main\n// café 🚀\nvar s = \"héllo 🌍\"\n";
        let go_spans = highlight("go", go_code).expect("go highlight");
        assert!(!go_spans.is_empty());
        assert_valid_spans("go", go_code, &go_spans);
    }

    #[test]
    fn never_panics_on_lossy_utf8_or_long_lines() {
        let raw_invalid = b"package main\n// \xff\xfe\xfd invalid utf8\nfunc main() { x := 42 }\n";
        let lossy = String::from_utf8_lossy(raw_invalid);
        let spans = highlight(".go", &lossy).expect("lossy utf8 should highlight cleanly");
        assert!(!spans.is_empty());
        assert_valid_spans(".go", &lossy, &spans);

        let long_line = format!("SELECT {};", "1 + ".repeat(10_000));
        assert!(long_line.len() > MAX_SYNTECT_LINE_BYTES);
        let doc_with_long_line = format!("-- header\n{long_line}\nSELECT 42;");
        let long_spans =
            highlight(".sql", &doc_with_long_line).expect("long line should not error");
        assert!(!long_spans.is_empty());
        assert_valid_spans(".sql", &doc_with_long_line, &long_spans);
    }

    #[test]
    fn oversized_code_is_an_error() {
        let huge = "a".repeat(MAX_HIGHLIGHT_CODE_BYTES + 1);
        let err = highlight("rust", &huge).expect_err("should refuse");
        assert!(err.contains("size limit"), "{err}");
        let err_go = highlight("go", &huge).expect_err("should refuse syntect too");
        assert!(err_go.contains("size limit"), "{err_go}");
    }

    #[test]
    fn derives_language_hints_from_raw_paths_and_filenames() {
        assert_eq!(language_hint_from_path("src/app/Main.kt"), "kt");
        assert_eq!(language_hint_from_path("ios/Sources/App.swift"), "swift");
        assert_eq!(language_hint_from_path("infra/main.tf"), "tf");
        assert_eq!(language_hint_from_path("Dockerfile"), "dockerfile");
        assert_eq!(
            language_hint_from_path("docker/Containerfile.prod"),
            "dockerfile"
        );
        assert_eq!(language_hint_from_path("Makefile"), "makefile");
        assert_eq!(language_hint_from_path("Gemfile"), "rb");
        assert_eq!(language_hint_from_path("Cargo.lock"), "toml");
        assert_eq!(language_hint_from_path(".bashrc"), "sh");
        assert!(supports("src/app/Main.kt"));
        assert!(supports("ios/Sources/App.swift"));
        assert!(supports("src/Main.java"));
        assert!(supports("Gemfile"));
        assert!(supports("infra/main.tf"));
    }

    #[test]
    fn slices_multiline_comment_across_hunk_boundaries_from_full_blob() {
        // Line 1 opens a block comment, lines 2..50 are inside it, line 51 closes it.
        // Requesting only lines 48..50 must return comment spans for every line.
        let mut lines = vec!["/* header comment".to_string()];
        for i in 2..=50 {
            lines.push(format!("const fake_code_{i} = {i};"));
        }
        lines.push("*/".to_string());
        lines.push("const real = 1;".to_string());
        let doc = lines.join("\n");

        let spans = highlight("ts", &doc).expect("highlight ts");
        let sliced = slice_spans_by_line(&doc, &spans, Some(&[48, 49, 50, 52]));
        let by_line: std::collections::HashMap<u32, &[SyntaxHighlightSpan]> = sliced
            .iter()
            .map(|h| (h.line, h.spans.as_slice()))
            .collect();

        for line_no in [48u32, 49, 50] {
            let line_spans = by_line
                .get(&line_no)
                .unwrap_or_else(|| panic!("expected spans on line {line_no}"));
            assert!(
                line_spans.iter().all(|s| s.kind == "comment"),
                "line {line_no} inside block comment should only have comment spans, got {line_spans:?}"
            );
        }
        let real_spans = by_line.get(&52).expect("line 52 spans");
        assert!(
            real_spans.iter().any(|s| s.kind == "keyword"),
            "line 52 after comment closes should have keyword span, got {real_spans:?}"
        );
    }

    #[test]
    fn highlight_batch_executes_in_parallel_and_enforces_bounds() {
        let entries = vec![
            BatchHighlightEntry {
                file_key: "0:src/lib.rs".into(),
                language_hint: "src/lib.rs".into(),
                code: "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}".into(),
            },
            BatchHighlightEntry {
                file_key: "1:app/Main.swift".into(),
                language_hint: "app/Main.swift".into(),
                code: "struct User {\n    let name: String\n}".into(),
            },
            BatchHighlightEntry {
                file_key: "2:infra/main.tf".into(),
                language_hint: "infra/main.tf".into(),
                code: "resource \"aws_s3_bucket\" \"b\" {\n  bucket = \"demo\"\n}".into(),
            },
        ];

        let results = highlight_batch(entries).expect("batch highlight");
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].file_key, "0:src/lib.rs");
        assert!(results[0]
            .lines
            .iter()
            .any(|l| l.line == 0 && l.spans.iter().any(|s| s.kind == "keyword")));
        assert_eq!(results[1].file_key, "1:app/Main.swift");
        assert!(!results[1].lines.is_empty());
        assert_eq!(results[2].file_key, "2:infra/main.tf");
        assert!(!results[2].lines.is_empty());

        // Oversized batch payload must be rejected cleanly.
        let huge_batch: Vec<BatchHighlightEntry> = (0..10)
            .map(|i| BatchHighlightEntry {
                file_key: format!("{i}:big.rs"),
                language_hint: "big.rs".into(),
                code: "a".repeat(MAX_HIGHLIGHT_CODE_BYTES),
            })
            .collect();
        let err = highlight_batch(huge_batch).expect_err("should reject oversized batch");
        assert!(err.contains("limit"), "{err}");
    }

    #[test]
    fn highlight_diff_files_loads_full_blobs_and_falls_back_when_oversized_or_missing() {
        use crate::procguard::LockedSpawn;

        let dir = tempfile::TempDir::new().unwrap();
        let run = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::test_support::pin_git(&mut command);
            let out = command
                .args(args)
                .current_dir(dir.path())
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@e")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@e")
                .output_locked()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?} failed");
        };

        run(&["init", "-b", "main"]);
        // A Rust file with a multi-line block comment opened on line 1.
        let mut old_rs = vec!["/*".to_string()];
        for i in 2..=40 {
            old_rs.push(format!("fn old_commented_{i}() {{}}"));
        }
        old_rs.push("*/".to_string());
        old_rs.push("fn live() {}".to_string());
        std::fs::write(dir.path().join("lib.rs"), old_rs.join("\n")).unwrap();

        // An oversized file (> 1 MiB) to verify fallback to patch fragment.
        let huge_file = format!("fn huge() {{\n{}\n}}\n", "// padding line\n".repeat(70_000));
        assert!(huge_file.len() > MAX_HIGHLIGHT_CODE_BYTES);
        std::fs::write(dir.path().join("huge.rs"), &huge_file).unwrap();

        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
        crate::test_support::trust_repo(dir.path());

        let repo_root = dir.path().to_string_lossy().to_string();
        let results = highlight_diff_files(
            &repo_root,
            vec![
                DiffFileHighlightRequest {
                    file_key: "lib.rs".into(),
                    file_path: "lib.rs".into(),
                    old_file_path: None,
                    old_rev: Some("HEAD".into()),
                    new_rev: Some(":worktree".into()),
                    old_lines: vec![30, 42],
                    new_lines: vec![30, 42],
                    fallback_old_code: Some("fn old_commented_30() {}\nfn live() {}".into()),
                    fallback_new_code: Some("fn old_commented_30() {}\nfn live() {}".into()),
                },
                DiffFileHighlightRequest {
                    file_key: "huge.rs".into(),
                    file_path: "huge.rs".into(),
                    old_file_path: None,
                    old_rev: Some("HEAD".into()),
                    new_rev: Some(":worktree".into()),
                    old_lines: vec![1],
                    new_lines: vec![1],
                    fallback_old_code: Some("fn huge() {".into()),
                    fallback_new_code: Some("fn huge() {".into()),
                },
            ],
        )
        .expect("highlight_diff_files");

        assert_eq!(results.len(), 2);

        // lib.rs: full blob used, so line 30 is comment (not keyword!) and line 42 is live keyword.
        assert!(!results[0].used_fallback);
        let line30 = results[0]
            .new_lines
            .iter()
            .find(|l| l.line == 30)
            .expect("line 30 spans");
        assert!(
            line30.spans.iter().all(|s| s.kind == "comment"),
            "line 30 inside block comment must be comment, got {:?}",
            line30.spans
        );
        let line42 = results[0]
            .new_lines
            .iter()
            .find(|l| l.line == 42)
            .expect("line 42 spans");
        assert!(
            line42.spans.iter().any(|s| s.kind == "keyword"),
            "line 42 must have keyword, got {:?}",
            line42.spans
        );

        // huge.rs: > 1 MiB blob triggers patch-fragment fallback cleanly.
        assert!(results[1].used_fallback);
        let huge_line1 = results[1]
            .new_lines
            .iter()
            .find(|l| l.line == 1)
            .expect("fallback line 1 spans");
        assert!(
            huge_line1.spans.iter().any(|s| s.kind == "keyword"),
            "fallback line 1 should highlight keyword, got {:?}",
            huge_line1.spans
        );
    }
}

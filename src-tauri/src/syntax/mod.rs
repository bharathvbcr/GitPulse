//! Syntax highlighting via MarkDev Tree-sitter (Tier 1), deterministic
//! pure-Rust 29-family fallback lexer (Tier 2), and `syntect` 5.2 (Tier 3).
//!
//! Offsets are UTF-16 code units, matching JavaScript string indices. The
//! six grammars MarkDev ships (rust, swift, js/ts, python, json, bash) run on
//! Tree-sitter first; 29 language families covering 100+ extensions run on
//! the deterministic linear-time pure-Rust lexer next; any remaining
//! recognized language or extension falls back to a cached
//! `syntect::parsing::SyntaxSet` mapping TextMate scopes onto the shared
//! frontend token palette.

pub mod highlight_fallback;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use markdev_highlight::{
    highlight_checked, supports_checked, HighlightError, HighlightKind, MAX_HIGHLIGHT_CODE_BYTES,
    MAX_HIGHLIGHT_LANGUAGE_BYTES, MAX_HIGHLIGHT_SPANS,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

/// Maximum total UTF-8 bytes (code + id + filePath) accepted in a single batch request (4 MiB).
pub const MAX_BATCH_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of items accepted in a single batch request.
pub const MAX_BATCH_ITEMS: usize = 256;
/// Maximum byte length of a single batch item's `id`.
pub const MAX_BATCH_ID_BYTES: usize = 512;
/// Maximum byte length of a single batch item's `file_path`.
pub const MAX_BATCH_PATH_BYTES: usize = 4 * 1024;
/// Maximum aggregate spans returned across an entire batch response.
pub const MAX_BATCH_TOTAL_SPANS: usize = 500_000;

/// Lines longer than this are skipped by the regex-based `syntect` fallback to
/// keep worst-case line parsing bounded on minified files.
const MAX_SYNTECT_LINE_BYTES: usize = 16 * 1024;
const UTF16_CHECKPOINT_BYTES: usize = 64;

/// One highlighted range, ready for the frontend.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyntaxHighlightSpan {
    /// UTF-16 start offset into the input.
    pub start: u32,
    /// UTF-16 end offset (exclusive).
    pub end: u32,
    /// Token class name shared with the TypeScript palette.
    pub kind: String,
}

/// One item in a `cmd_syntax_highlight_batch` request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyntaxHighlightBatchItem {
    /// Caller-assigned identifier echoed back in [`SyntaxHighlightBatchResult`].
    pub id: String,
    /// File path, filename, extension, or language identifier resolved in Rust.
    pub file_path: String,
    /// Source buffer to highlight.
    pub code: String,
}

/// Highlighted spans for one item of a `cmd_syntax_highlight_batch` response.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyntaxHighlightBatchResult {
    /// Echoed item identifier from the request.
    pub id: String,
    /// UTF-16 highlight spans, or empty when unsupported or over per-item caps.
    pub spans: Vec<SyntaxHighlightSpan>,
}

/// Whether MarkDev ships a Tree-sitter grammar for `language`: the Tier-1 fast
/// path of [`highlight`], distinct from `highlight_fallback` and `syntect`.
pub fn has_tree_sitter_grammar(language: &str) -> bool {
    normalized_language(language)
        .is_ok_and(|key| !key.is_empty() && supports_checked(key.as_str()).unwrap_or(false))
}

/// Whether Waylode can highlight `language` (via Tree-sitter, `highlight_fallback`, or `syntect`).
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
    if highlight_fallback::supports_lexer(key.as_str()) {
        return true;
    }
    find_syntect_syntax(syntax_set(), key.as_str()).is_some()
}

/// Highlights `code` as `language` (or file path / extension), returning UTF-16 spans.
///
/// Tier 1: MarkDev Tree-sitter grammars.
/// Tier 2: Deterministic 29-family pure-Rust fallback lexer (`highlight_fallback`).
/// Tier 3: `syntect` 5.2 TextMate grammars.
///
/// An unknown language yields an empty list (not an error) — the frontend
/// falls back to its regex tokenizer. Bound / grammar failures are errors
/// so a truncated answer cannot look complete.
pub fn highlight(language: &str, code: &str) -> Result<Vec<SyntaxHighlightSpan>, String> {
    if code.len() > MAX_HIGHLIGHT_CODE_BYTES {
        return Err("code exceeds highlight size limit".into());
    }
    if code.as_bytes().contains(&0) {
        return Err("language or code contains an interior NUL".into());
    }
    let key = normalized_language(language)?;
    if code.is_empty() || key.is_empty() || matches!(key.as_str(), "plaintext" | "text" | "txt") {
        return Ok(Vec::new());
    }

    // Tier 1: MarkDev Tree-sitter fast path.
    // Input-validation errors (size cap, interior NUL, language length) were
    // already checked above; recoverable Tree-sitter failures fall through to
    // Tier 2 so valid code still receives deterministic highlighting.
    if supports_checked(key.as_str()).unwrap_or(false) {
        match highlight_checked(key.as_str(), code) {
            Ok(spans) if !spans.is_empty() => {
                return Ok(spans
                    .into_iter()
                    .map(|span| SyntaxHighlightSpan {
                        start: span.start,
                        end: span.end,
                        kind: kind_name(span.kind).to_string(),
                    })
                    .collect());
            }
            Ok(_) => {}
            Err(err) => {
                log::warn!(
                    target: "syntax",
                    "tree-sitter highlight failed for '{key}': {}; falling back to tier-2 lexer",
                    describe_error(err)
                );
            }
        }
    }

    // Tier 2: Deterministic 29-family pure-Rust lexer (no regex backtracking).
    if let Some(spans) = highlight_fallback::highlight_with_lexer(key.as_str(), code)? {
        return Ok(spans);
    }

    // Tier 3: syntect TextMate grammars for remaining extensions.
    highlight_with_syntect(key.as_str(), code)
}

fn highlight_batch_item(
    item: SyntaxHighlightBatchItem,
    total_spans: &AtomicUsize,
) -> SyntaxHighlightBatchResult {
    if total_spans.load(Ordering::Relaxed) >= MAX_BATCH_TOTAL_SPANS {
        return SyntaxHighlightBatchResult {
            id: item.id,
            spans: Vec::new(),
        };
    }
    let spans = match highlight(&item.file_path, &item.code) {
        Ok(spans) => {
            if spans.is_empty() {
                spans
            } else {
                let count = spans.len();
                let prev = total_spans.fetch_add(count, Ordering::Relaxed);
                if prev.saturating_add(count) > MAX_BATCH_TOTAL_SPANS {
                    log::warn!(
                        target: "syntax",
                        "batch highlight item '{}' exceeded aggregate span budget ({}); falling back to sync tokenizer",
                        item.id,
                        MAX_BATCH_TOTAL_SPANS
                    );
                    Vec::new()
                } else {
                    spans
                }
            }
        }
        Err(err) => {
            log::warn!(
                target: "syntax",
                "batch highlight item '{}' ({}) failed: {err}",
                item.id,
                item.file_path
            );
            Vec::new()
        }
    };
    SyntaxHighlightBatchResult { id: item.id, spans }
}

/// Highlights a batch of buffers in parallel, enforcing per-item, metadata,
/// total byte, and aggregate span caps.
///
/// Rejects batches exceeding [`MAX_BATCH_ITEMS`], [`MAX_BATCH_ID_BYTES`],
/// [`MAX_BATCH_PATH_BYTES`], or [`MAX_BATCH_TOTAL_BYTES`]. Individual items
/// that exceed [`MAX_HIGHLIGHT_CODE_BYTES`], exceed [`MAX_BATCH_TOTAL_SPANS`],
/// or fail to parse log a warning and yield an empty span list so the frontend
/// keeps its synchronous fallback for that item without breaking the rest of
/// the batch.
pub fn highlight_batch(
    items: Vec<SyntaxHighlightBatchItem>,
) -> Result<Vec<SyntaxHighlightBatchResult>, String> {
    if items.len() > MAX_BATCH_ITEMS {
        return Err("batch exceeds maximum highlight item count".into());
    }
    let mut total_bytes: usize = 0;
    for item in &items {
        if item.id.len() > MAX_BATCH_ID_BYTES {
            return Err("batch item id exceeds maximum length".into());
        }
        if item.file_path.len() > MAX_BATCH_PATH_BYTES {
            return Err("batch item file path exceeds maximum length".into());
        }
        let item_bytes = item
            .id
            .len()
            .saturating_add(item.file_path.len())
            .saturating_add(item.code.len());
        total_bytes = total_bytes.saturating_add(item_bytes);
        if total_bytes > MAX_BATCH_TOTAL_BYTES {
            return Err("batch exceeds total highlight size limit".into());
        }
    }
    let total_spans = AtomicUsize::new(0);
    if items.len() <= 1 {
        return Ok(items
            .into_iter()
            .map(|item| highlight_batch_item(item, &total_spans))
            .collect());
    }
    Ok(items
        .into_par_iter()
        .map(|item| highlight_batch_item(item, &total_spans))
        .collect())
}

fn normalized_language(language: &str) -> Result<String, String> {
    if language.as_bytes().contains(&0) {
        return Err("language or code contains an interior NUL".into());
    }
    let key = highlight_fallback::normalize_language(language);
    if key.len() > MAX_HIGHLIGHT_LANGUAGE_BYTES {
        return Err("language identifier too long".into());
    }
    Ok(key)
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
        let err_go = highlight("go", &huge).expect_err("should refuse fallback too");
        assert!(err_go.contains("size limit"), "{err_go}");
    }

    #[test]
    fn highlights_file_paths_for_swift_java_kotlin_ruby_php_csharp() {
        let cases: &[(&str, &str)] = &[
            ("Sources/App/Main.swift", "struct User { let name: String }"),
            (
                "src/main/java/com/example/very/deeply/nested/path/Service.java",
                "public final class Service { int count = 42; }",
            ),
            ("app/src/Main.kt", "data class Item(val id: Int)"),
            ("lib/worker.rb", "def run(x)\n  return x + 1\nend"),
            (
                "public/index.php",
                "function greet($name) { return \"hi\"; }",
            ),
            (
                "src/Program.cs",
                "public class Program { static void Main() {} }",
            ),
        ];
        for &(path, code) in cases {
            assert!(supports(path), "expected supports({path}) to be true");
            let spans = highlight(path, code).expect("highlight should succeed");
            assert!(!spans.is_empty(), "expected spans for {path}");
            assert_valid_spans(path, code, &spans);
        }
    }

    #[test]
    fn highlight_batch_preserves_order_and_enforces_limits() {
        let items = vec![
            SyntaxHighlightBatchItem {
                id: "rust:new".into(),
                file_path: "src/lib.rs".into(),
                code: "pub fn add(a: i32, b: i32) -> i32 { a + b }".into(),
            },
            SyntaxHighlightBatchItem {
                id: "java:new".into(),
                file_path: "src/Service.java".into(),
                code: "public class Service { int x = 1; }".into(),
            },
            SyntaxHighlightBatchItem {
                id: "kotlin:new".into(),
                file_path: "src/Main.kt".into(),
                code: "val greeting = \"héllo 🚀\"".into(),
            },
            SyntaxHighlightBatchItem {
                id: "oversized:new".into(),
                file_path: "src/huge.go".into(),
                code: "a".repeat(MAX_HIGHLIGHT_CODE_BYTES + 1),
            },
        ];
        let results = highlight_batch(items).expect("batch should succeed");
        assert_eq!(results.len(), 4);
        assert_eq!(results[0].id, "rust:new");
        assert!(!results[0].spans.is_empty());
        assert_eq!(results[1].id, "java:new");
        assert!(!results[1].spans.is_empty());
        assert_eq!(results[2].id, "kotlin:new");
        assert!(!results[2].spans.is_empty());
        assert_eq!(results[3].id, "oversized:new");
        assert!(results[3].spans.is_empty());

        // Total batch cap > 4 MiB is refused.
        let too_large = (0..5)
            .map(|idx| SyntaxHighlightBatchItem {
                id: format!("f{idx}"),
                file_path: "a.go".into(),
                code: "x".repeat(MAX_HIGHLIGHT_CODE_BYTES),
            })
            .collect();
        let err = highlight_batch(too_large).expect_err("batch over 4 MiB must fail");
        assert!(err.contains("size limit"), "{err}");

        // Oversized metadata (id or filePath) is refused.
        let bad_id = vec![SyntaxHighlightBatchItem {
            id: "x".repeat(MAX_BATCH_ID_BYTES + 1),
            file_path: "a.go".into(),
            code: String::new(),
        }];
        assert!(highlight_batch(bad_id).is_err());

        let bad_path = vec![SyntaxHighlightBatchItem {
            id: "ok".into(),
            file_path: "a/".repeat(MAX_BATCH_PATH_BYTES),
            code: String::new(),
        }];
        assert!(highlight_batch(bad_path).is_err());

        // Aggregate span budget caps token-dense batches cleanly.
        let dense_chunk = ";".repeat(200_000);
        let dense_batch = (0..4)
            .map(|idx| SyntaxHighlightBatchItem {
                id: format!("dense:{idx}"),
                file_path: "dense.go".into(),
                code: dense_chunk.clone(),
            })
            .collect();
        let dense_results = highlight_batch(dense_batch).expect("dense batch should succeed");
        let total_spans: usize = dense_results.iter().map(|r| r.spans.len()).sum();
        assert!(
            total_spans <= MAX_BATCH_TOTAL_SPANS,
            "aggregate spans {total_spans} exceeded cap {MAX_BATCH_TOTAL_SPANS}"
        );
        assert!(
            dense_results.iter().any(|r| r.spans.is_empty()),
            "expected at least one item to fall back once aggregate span budget is reached"
        );
    }
}

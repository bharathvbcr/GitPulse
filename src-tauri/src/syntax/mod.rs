//! Syntax highlighting via MarkDev Tree-sitter (fast path) and `syntect`
//! fallback (100+ languages).
//!
//! Offsets are UTF-16 code units, matching JavaScript string indices. The
//! six grammars MarkDev ships (rust, swift, js/ts, python, json, bash) run on
//! Tree-sitter first; every other recognized language or extension falls back
//! to a cached `syntect::parsing::SyntaxSet` (pure-Rust `fancy-regex` engine)
//! mapping TextMate scopes onto the shared frontend token palette.

use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use markdev_highlight::{
    highlight_checked, supports_checked, HighlightError, HighlightKind, MAX_HIGHLIGHT_CODE_BYTES,
    MAX_HIGHLIGHT_LANGUAGE_BYTES, MAX_HIGHLIGHT_SPANS,
};
use serde::Serialize;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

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

/// Whether Waylode can highlight `language` (via Tree-sitter or `syntect`).
///
/// Uses a static table for the `syntect` fallback so querying support never
/// deserializes [`SyntaxSet`] when no file actually needs highlighting.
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
    supports_syntect_key(key.as_str())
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

fn normalized_language(language: &str) -> Result<String, String> {
    if language.len() > MAX_HIGHLIGHT_LANGUAGE_BYTES {
        return Err("language identifier too long".into());
    }
    if language.as_bytes().contains(&0) {
        return Err("language or code contains an interior NUL".into());
    }
    let trimmed = language.trim();
    let stripped = trimmed.strip_prefix('.').unwrap_or(trimmed);
    Ok(stripped.to_lowercase())
}

static SYNTAX_SET: OnceLock<RwLock<Option<Arc<SyntaxSet>>>> = OnceLock::new();

fn syntax_set() -> Arc<SyntaxSet> {
    let lock = SYNTAX_SET.get_or_init(|| RwLock::new(None));
    {
        let guard = lock.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(ss) = guard.as_ref() {
            return Arc::clone(ss);
        }
    }
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(ss) = guard.as_ref() {
        return Arc::clone(ss);
    }
    let ss = Arc::new(SyntaxSet::load_defaults_newlines());
    *guard = Some(Arc::clone(&ss));
    ss
}

/// Drops the cached `syntect` [`SyntaxSet`] when idle so its grammar tables
/// can be reclaimed by the allocator.
///
/// Non-blocking (`OnceLock::get` + `try_write`): never hydrates an unused
/// `SyntaxSet` and never stalls an active highlighter. In-flight
/// `highlight_with_syntect` callers hold their own cloned `Arc<SyntaxSet>` and
/// reload lazily on the next highlight call.
pub fn trim_idle() -> bool {
    let Some(lock) = SYNTAX_SET.get() else {
        return false;
    };
    let Ok(mut guard) = lock.try_write() else {
        return false;
    };
    guard.take().is_some()
}

#[cfg(test)]
fn is_syntax_set_loaded() -> bool {
    SYNTAX_SET
        .get()
        .and_then(|lock| lock.read().ok())
        .is_some_and(|guard| guard.is_some())
}

/// Sorted, lowercased table of default `syntect` syntax names, file
/// extensions (excluding `"Plain Text"` / `"txt"`), and alias keys handled by
/// [`find_syntect_syntax`]. Checked by [`supports`] without hydrating
/// [`SYNTAX_SET`].
const SYNTECT_SUPPORTED_TOKENS: &[&str] = &[
    ".bash_aliases",
    ".bash_completions",
    ".bash_functions",
    ".bash_login",
    ".bash_logout",
    ".bash_profile",
    ".bash_variables",
    ".bashrc",
    ".profile",
    ".textmate_init",
    "actionscript",
    "adp",
    "appfile",
    "applescript",
    "appraisals",
    "as",
    "asa",
    "asp",
    "bash",
    "bat",
    "batch file",
    "berksfile",
    "bib",
    "bibtex",
    "bourne again shell (bash)",
    "brewfile",
    "bsh",
    "build",
    "builder",
    "c",
    "c#",
    "c++",
    "camlp4",
    "capfile",
    "cargo build results",
    "cc",
    "cgi",
    "cheffile",
    "cjs",
    "cl",
    "clisp",
    "clj",
    "clojure",
    "cls",
    "cmd",
    "commands-builtin-shell-bash",
    "conf",
    "config.ru",
    "containerfile",
    "cp",
    "cpp",
    "cpy",
    "cs",
    "csharp",
    "css",
    "css.erb",
    "css.liquid",
    "csx",
    "cts",
    "cxx",
    "d",
    "ddl",
    "deliverfile",
    "di",
    "diff",
    "dml",
    "dockerfile",
    "dot",
    "dpr",
    "dtml",
    "el",
    "emakefile",
    "env",
    "erb",
    "erbsql",
    "erl",
    "erlang",
    "fasl",
    "fastfile",
    "fcgi",
    "fish",
    "gemfile",
    "gemspec",
    "gnumakefile",
    "go",
    "golang",
    "gradle",
    "graphviz (dot)",
    "groovy",
    "guardfile",
    "gv",
    "gvy",
    "gyp",
    "gypi",
    "h",
    "h++",
    "haml",
    "haskell",
    "hcl",
    "hh",
    "hpp",
    "hrl",
    "hs",
    "htc",
    "htm",
    "html",
    "html (asp)",
    "html (erlang)",
    "html (rails)",
    "html (tcl)",
    "html.erb",
    "hxx",
    "inc",
    "ini",
    "inl",
    "ipp",
    "irbrc",
    "java",
    "java properties",
    "java server page (jsp)",
    "javadoc",
    "javascript",
    "javascript (rails)",
    "jbuilder",
    "js",
    "js.erb",
    "json",
    "jsp",
    "jsx",
    "justfile",
    "kotlin",
    "ksh",
    "kt",
    "kts",
    "l",
    "latex",
    "latex log",
    "less",
    "lhs",
    "lisp",
    "literate haskell",
    "lsp",
    "ltx",
    "lua",
    "m",
    "mak",
    "make",
    "make output",
    "makefile",
    "markdn",
    "markdown",
    "matlab",
    "md",
    "mdown",
    "mdx",
    "mjs",
    "mk",
    "ml",
    "mli",
    "mll",
    "mly",
    "mm",
    "mts",
    "mud",
    "multimarkdown",
    "mysql",
    "nant build file",
    "objective-c",
    "objective-c++",
    "ocaml",
    "ocamllex",
    "ocamlmakefile",
    "ocamlyacc",
    "opml",
    "p",
    "pas",
    "pascal",
    "patch",
    "perl",
    "php",
    "php source",
    "php3",
    "php4",
    "php5",
    "php7",
    "phps",
    "phpt",
    "phtml",
    "pl",
    "plist",
    "plsql",
    "pm",
    "pod",
    "podspec",
    "postgres",
    "postgresql",
    "prawn",
    "properties",
    "pxd",
    "pxd.in",
    "pxi",
    "pxi.in",
    "py",
    "py3",
    "pyi",
    "python",
    "pyw",
    "pyx",
    "pyx.in",
    "r",
    "r console",
    "rabl",
    "rails",
    "rake",
    "rakefile",
    "rantfile",
    "rb",
    "rbx",
    "rd",
    "rd (r documentation)",
    "re",
    "regular expression",
    "regular expressions (javascript)",
    "regular expressions (python)",
    "rest",
    "restructuredtext",
    "rhtml",
    "rjs",
    "rprofile",
    "rpy",
    "rs",
    "rss",
    "rst",
    "ruby",
    "ruby haml",
    "ruby on rails",
    "ruby.rail",
    "rust",
    "rxml",
    "s",
    "sass",
    "sbt",
    "scala",
    "scanfile",
    "scm",
    "sconscript",
    "sconstruct",
    "script editor",
    "scss",
    "sh",
    "shell",
    "shell-unix-generic",
    "shtml",
    "simplecov",
    "snakefile",
    "snapfile",
    "sql",
    "sql (rails)",
    "sql.erb",
    "sqlite",
    "ss",
    "sty",
    "sublime-build",
    "sublime-color-scheme",
    "sublime-commands",
    "sublime-completions",
    "sublime-keymap",
    "sublime-macro",
    "sublime-menu",
    "sublime-mousemap",
    "sublime-project",
    "sublime-settings",
    "sublime-syntax",
    "sublime-theme",
    "svelte",
    "svg",
    "t",
    "tcl",
    "tex",
    "textile",
    "tf",
    "tfvars",
    "thor",
    "thorfile",
    "tld",
    "tmpl",
    "toml",
    "tpl",
    "ts",
    "tsx",
    "typescript",
    "vagrantfile",
    "wscript",
    "xhtml",
    "xml",
    "xsd",
    "xslt",
    "yaml",
    "yaws",
    "yml",
    "zsh",
];

fn supports_syntect_key(key: &str) -> bool {
    SYNTECT_SUPPORTED_TOKENS.binary_search(&key).is_ok()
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
    let Some(syntax) = find_syntect_syntax(&ss, language) else {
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
                .parse_line(line, &ss)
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

    static SYNTAX_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn supports_does_not_hydrate_syntax_set_and_trim_idle_drops_and_reloads() {
        let _guard = SYNTAX_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = trim_idle();
        assert!(!is_syntax_set_loaded(), "precondition: SyntaxSet unloaded");

        assert!(supports("go"));
        assert!(supports(".svelte"));
        assert!(supports("dockerfile"));
        assert!(!supports("klingon"));
        assert!(!supports("plaintext"));
        assert!(
            !is_syntax_set_loaded(),
            "supports() must not hydrate SyntaxSet"
        );

        // Asked of the syntect path by name: `highlight` hands a language the
        // native highlighter knows (Go is one) to that engine, which never
        // loads the SyntaxSet.
        let spans =
            highlight_with_syntect("go", "package main\nfunc main() {}\n").expect("highlight go");
        assert!(!spans.is_empty());
        assert!(
            is_syntax_set_loaded(),
            "a syntect highlight must hydrate SyntaxSet"
        );

        assert!(trim_idle(), "first trim_idle should drop loaded SyntaxSet");
        assert!(!is_syntax_set_loaded(), "SyntaxSet should be dropped");
        assert!(
            !trim_idle(),
            "second trim_idle should report nothing to drop"
        );

        let reloaded =
            highlight_with_syntect("go", "package main\nfunc main() {}\n").expect("reload go");
        assert_eq!(
            reloaded, spans,
            "reloaded SyntaxSet must produce identical spans"
        );
        assert!(is_syntax_set_loaded());
    }

    #[test]
    fn static_supported_tokens_match_default_syntax_set_and_aliases() {
        let _guard = SYNTAX_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ss = syntax_set();
        let mut expected = std::collections::BTreeSet::new();
        for syntax in ss.syntaxes() {
            if syntax.name == "Plain Text" {
                continue;
            }
            let name = syntax.name.to_lowercase();
            if !matches!(name.as_str(), "plaintext" | "text" | "txt") {
                expected.insert(name);
            }
            for ext in &syntax.file_extensions {
                let lower = ext.to_lowercase();
                if !matches!(lower.as_str(), "plaintext" | "text" | "txt") {
                    expected.insert(lower);
                }
            }
        }
        for alias in [
            "svelte",
            "typescript",
            "ts",
            "mts",
            "cts",
            "tsx",
            "jsx",
            "mjs",
            "cjs",
            "toml",
            "ini",
            "conf",
            "env",
            "properties",
            "kt",
            "kts",
            "kotlin",
            "dockerfile",
            "containerfile",
            "makefile",
            "justfile",
            "mk",
            "golang",
            "cpp",
            "cxx",
            "cc",
            "hpp",
            "hxx",
            "c++",
            "csharp",
            "c#",
            "cs",
            "scss",
            "sass",
            "less",
            "markdown",
            "mdx",
            "md",
            "svg",
            "xhtml",
            "plist",
            "hcl",
            "tf",
            "tfvars",
            "zsh",
            "fish",
            "ksh",
            "shell",
            "sh",
            "yml",
            "yaml",
            "postgres",
            "postgresql",
            "sqlite",
            "mysql",
            "plsql",
        ] {
            if find_syntect_syntax(&ss, alias).is_some() {
                expected.insert(alias.to_string());
            }
        }

        let actual: std::collections::BTreeSet<String> = SYNTECT_SUPPORTED_TOKENS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            actual, expected,
            "SYNTECT_SUPPORTED_TOKENS drifted from SyntaxSet::load_defaults_newlines()"
        );
        assert!(
            SYNTECT_SUPPORTED_TOKENS.windows(2).all(|w| w[0] < w[1]),
            "SYNTECT_SUPPORTED_TOKENS must be strictly sorted for binary_search"
        );
    }
}

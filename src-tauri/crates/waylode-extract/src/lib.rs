//! Bounded, in-memory symbol span extraction for a single source blob.
//!
//! Used by Waylode's opt-in `embedded-extract` feature as a fallback when no
//! compatible DevMap SQLite store exists for a repository. This crate never
//! touches the filesystem or writes a database: it parses one `HEAD` blob in
//! memory under strict byte-size, wall-clock, and AST-depth budgets and returns
//! 1-based inclusive line spans suitable for `entity_collision::party_edits`.

use std::fmt;
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};
use tree_sitter::{Language, Node, ParseOptions, Parser};

/// Maximum source blob size accepted for embedded extraction (1 MiB).
pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;

/// Default wall-clock parse budget per file so `waylode-hook` stays responsive.
pub const DEFAULT_PARSE_BUDGET: Duration = Duration::from_millis(250);

/// Maximum AST walk depth to guard against pathological nesting.
const MAX_AST_DEPTH: usize = 256;

/// One symbol span extracted from a single source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedSymbol {
    pub symbol_name: String,
    pub qualified_name: String,
    pub kind: String,
    /// 1-based inclusive start line.
    pub span_start_line: u32,
    /// 1-based inclusive end line.
    pub span_end_line: u32,
}

/// Why a source blob could not be extracted into symbol spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractError {
    UnsupportedLanguage { path: String },
    FileTooLarge { bytes: usize, limit: usize },
    Timeout { budget_ms: u64 },
    ParseError { detail: String },
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedLanguage { path } => {
                write!(
                    f,
                    "embedded extraction does not support file extension for '{path}'"
                )
            }
            Self::FileTooLarge { bytes, limit } => {
                write!(
                    f,
                    "embedded extraction refused source of {bytes} bytes (limit {limit} bytes)"
                )
            }
            Self::Timeout { budget_ms } => {
                write!(
                    f,
                    "embedded extraction exceeded parse budget ({budget_ms} ms)"
                )
            }
            Self::ParseError { detail } => {
                write!(f, "embedded extraction failed to parse source: {detail}")
            }
        }
    }
}

impl std::error::Error for ExtractError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    JavaScript,
    TypeScript,
    Tsx,
    Python,
    Go,
    Swift,
    Bash,
}

fn detect_lang(path: &str) -> Option<Lang> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(Lang::Rust),
        "js" | "mjs" | "cjs" | "jsx" => Some(Lang::JavaScript),
        "ts" | "mts" | "cts" => Some(Lang::TypeScript),
        "tsx" => Some(Lang::Tsx),
        "py" | "pyi" => Some(Lang::Python),
        "go" => Some(Lang::Go),
        "swift" => Some(Lang::Swift),
        "sh" | "bash" | "zsh" => Some(Lang::Bash),
        _ => None,
    }
}

impl Lang {
    fn ts_language(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::Swift => tree_sitter_swift::LANGUAGE.into(),
            Self::Bash => tree_sitter_bash::LANGUAGE.into(),
        }
    }
}

/// Returns `true` if `path` has a file extension supported by embedded extraction.
pub fn is_supported_path(path: &str) -> bool {
    detect_lang(path).is_some()
}

/// Extracts top-level and nested symbol spans from one source blob in memory.
///
/// Enforces [`MAX_SOURCE_BYTES`] and `budget` wall-clock time. Any syntax error
/// in the parse tree returns [`ExtractError::ParseError`] so callers degrade
/// cleanly to file-level collision reporting rather than guessing spans.
pub fn extract_symbols(
    path: &str,
    source: &str,
    budget: Duration,
) -> Result<Vec<ExtractedSymbol>, ExtractError> {
    let lang = detect_lang(path).ok_or_else(|| ExtractError::UnsupportedLanguage {
        path: path.to_string(),
    })?;

    if source.len() > MAX_SOURCE_BYTES {
        return Err(ExtractError::FileTooLarge {
            bytes: source.len(),
            limit: MAX_SOURCE_BYTES,
        });
    }

    let mut parser = Parser::new();
    parser
        .set_language(&lang.ts_language())
        .map_err(|err| ExtractError::ParseError {
            detail: format!("failed to load grammar: {err}"),
        })?;

    let deadline = Instant::now() + budget;
    let mut timed_out = false;
    let mut progress = |_: &tree_sitter::ParseState| {
        if Instant::now() >= deadline {
            timed_out = true;
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let options = ParseOptions::new().progress_callback(&mut progress);
    let tree = parser.parse_with_options(
        &mut |byte_offset, _| {
            if byte_offset <= source.len() {
                &source.as_bytes()[byte_offset..]
            } else {
                &[]
            }
        },
        None,
        Some(options),
    );

    let budget_ms = budget.as_millis() as u64;
    if timed_out {
        return Err(ExtractError::Timeout { budget_ms });
    }

    let Some(tree) = tree else {
        return Err(ExtractError::ParseError {
            detail: "parser returned no syntax tree".into(),
        });
    };

    let root = tree.root_node();
    if root.has_error() {
        return Err(ExtractError::ParseError {
            detail: "syntax error in HEAD blob".into(),
        });
    }

    let mut out = Vec::new();
    let mut scope: Vec<String> = Vec::new();
    walk_node(
        root,
        lang,
        path,
        source.as_bytes(),
        &mut scope,
        &mut out,
        0,
        deadline,
        budget_ms,
    )?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_node(
    node: Node<'_>,
    lang: Lang,
    path: &str,
    src: &[u8],
    scope: &mut Vec<String>,
    out: &mut Vec<ExtractedSymbol>,
    depth: usize,
    deadline: Instant,
    budget_ms: u64,
) -> Result<(), ExtractError> {
    if depth > MAX_AST_DEPTH {
        return Ok(());
    }
    if Instant::now() >= deadline {
        return Err(ExtractError::Timeout { budget_ms });
    }

    let extracted = match lang {
        Lang::Rust => classify_rust(node, src),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => classify_js_ts(node, src),
        Lang::Python => classify_python(node, src),
        Lang::Go => classify_go(node, src),
        Lang::Swift => classify_swift(node, src),
        Lang::Bash => classify_bash(node, src),
    };

    let mut pushed_scope = false;
    if let Some((kind, name, is_container)) = extracted {
        let qualified_name = if scope.is_empty() {
            format!("{path}::{name}")
        } else {
            format!("{path}::{}::{name}", scope.join("::"))
        };
        let start_line = node.start_position().row as u32 + 1;
        let end_line = node.end_position().row as u32 + 1;
        out.push(ExtractedSymbol {
            symbol_name: name.clone(),
            qualified_name,
            kind: kind.to_string(),
            span_start_line: start_line,
            span_end_line: end_line.max(start_line),
        });
        if is_container {
            scope.push(name);
            pushed_scope = true;
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.is_named() {
            walk_node(
                child,
                lang,
                path,
                src,
                scope,
                out,
                depth + 1,
                deadline,
                budget_ms,
            )?;
        }
    }

    if pushed_scope {
        scope.pop();
    }
    Ok(())
}

fn node_text(node: Node<'_>, src: &[u8]) -> Option<String> {
    let text = node.utf8_text(src).ok()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn field_text(node: Node<'_>, field: &str, src: &[u8]) -> Option<String> {
    node_text(node.child_by_field_name(field)?, src)
}

fn child_of_kind_text(node: Node<'_>, kind: &str, src: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == kind {
            return node_text(child, src);
        }
    }
    None
}

/// Returns `(kind_label, symbol_name, is_container_for_scope)`.
fn classify_rust(node: Node<'_>, src: &[u8]) -> Option<(&'static str, String, bool)> {
    match node.kind() {
        "function_item" | "function_signature_item" => {
            Some(("Function", field_text(node, "name", src)?, false))
        }
        "struct_item" => Some(("Struct", field_text(node, "name", src)?, true)),
        "enum_item" => Some(("Enum", field_text(node, "name", src)?, true)),
        "trait_item" => Some(("Trait", field_text(node, "name", src)?, true)),
        "mod_item" => Some(("Module", field_text(node, "name", src)?, true)),
        "type_item" => Some(("Type", field_text(node, "name", src)?, false)),
        "const_item" => Some(("Const", field_text(node, "name", src)?, false)),
        "static_item" => Some(("Static", field_text(node, "name", src)?, false)),
        "macro_definition" => Some(("Macro", field_text(node, "name", src)?, false)),
        "impl_item" => {
            let ty = field_text(node, "type", src)?;
            let name = match field_text(node, "trait", src) {
                Some(tr) => format!("{tr} for {ty}"),
                None => ty,
            };
            Some(("Impl", name, true))
        }
        _ => None,
    }
}

fn classify_js_ts(node: Node<'_>, src: &[u8]) -> Option<(&'static str, String, bool)> {
    match node.kind() {
        "function_declaration" | "generator_function_declaration" => {
            Some(("Function", field_text(node, "name", src)?, false))
        }
        "method_definition" => Some(("Method", field_text(node, "name", src)?, false)),
        "class_declaration" | "abstract_class_declaration" => {
            Some(("Class", field_text(node, "name", src)?, true))
        }
        "interface_declaration" => Some(("Interface", field_text(node, "name", src)?, true)),
        "type_alias_declaration" => Some(("Type", field_text(node, "name", src)?, false)),
        "enum_declaration" => Some(("Enum", field_text(node, "name", src)?, true)),
        "variable_declarator" => {
            // Capture top-level / named arrow or function expressions: `const foo = () => {}`.
            let value = node.child_by_field_name("value")?;
            if matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "function" | "generator_function"
            ) {
                Some(("Function", field_text(node, "name", src)?, false))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn classify_python(node: Node<'_>, src: &[u8]) -> Option<(&'static str, String, bool)> {
    match node.kind() {
        "function_definition" => Some(("Function", field_text(node, "name", src)?, false)),
        "class_definition" => Some(("Class", field_text(node, "name", src)?, true)),
        _ => None,
    }
}

fn classify_go(node: Node<'_>, src: &[u8]) -> Option<(&'static str, String, bool)> {
    match node.kind() {
        "function_declaration" => Some(("Function", field_text(node, "name", src)?, false)),
        "method_declaration" => {
            let name = field_text(node, "name", src)?;
            let receiver = node
                .child_by_field_name("receiver")
                .and_then(|r| node_text(r, src));
            let label = match receiver {
                Some(recv) => format!("{recv}.{name}"),
                None => name,
            };
            Some(("Method", label, false))
        }
        "type_spec" => Some(("Type", field_text(node, "name", src)?, true)),
        _ => None,
    }
}

fn classify_swift(node: Node<'_>, src: &[u8]) -> Option<(&'static str, String, bool)> {
    match node.kind() {
        "function_declaration" => {
            let name = field_text(node, "name", src)
                .or_else(|| child_of_kind_text(node, "simple_identifier", src))?;
            Some(("Function", name, false))
        }
        "class_declaration" => {
            let name = field_text(node, "name", src)
                .or_else(|| child_of_kind_text(node, "type_identifier", src))?;
            Some(("Class", name, true))
        }
        "protocol_declaration" => {
            let name = field_text(node, "name", src)
                .or_else(|| child_of_kind_text(node, "type_identifier", src))?;
            Some(("Protocol", name, true))
        }
        _ => None,
    }
}

fn classify_bash(node: Node<'_>, src: &[u8]) -> Option<(&'static str, String, bool)> {
    match node.kind() {
        "function_definition" => Some(("Function", field_text(node, "name", src)?, false)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_functions_and_impl_methods_with_qualified_names() {
        let src = "\
struct Alpha {
    x: i32,
}

impl Alpha {
    fn first(&self) -> i32 {
        self.x + 1
    }

    fn second(&self) -> i32 {
        self.x + 2
    }
}

fn top_level() -> i32 {
    42
}
";
        let syms = extract_symbols("src/lib.rs", src, DEFAULT_PARSE_BUDGET).unwrap();
        let names: Vec<(&str, &str, u32, u32)> = syms
            .iter()
            .map(|s| {
                (
                    s.qualified_name.as_str(),
                    s.kind.as_str(),
                    s.span_start_line,
                    s.span_end_line,
                )
            })
            .collect();
        assert!(names.contains(&("src/lib.rs::Alpha", "Struct", 1, 3)));
        assert!(names.contains(&("src/lib.rs::Alpha", "Impl", 5, 13)));
        assert!(names.contains(&("src/lib.rs::Alpha::first", "Function", 6, 8)));
        assert!(names.contains(&("src/lib.rs::Alpha::second", "Function", 10, 12)));
        assert!(names.contains(&("src/lib.rs::top_level", "Function", 15, 17)));
    }

    #[test]
    fn extracts_typescript_python_go_swift_bash() {
        let ts = "class Svc {\n  run(): number {\n    return 1;\n  }\n}\nexport function helper() {\n  return 2;\n}\n";
        let ts_syms = extract_symbols("src/app.ts", ts, DEFAULT_PARSE_BUDGET).unwrap();
        assert!(ts_syms
            .iter()
            .any(|s| s.qualified_name == "src/app.ts::Svc::run"));
        assert!(ts_syms
            .iter()
            .any(|s| s.qualified_name == "src/app.ts::helper"));

        let py =
            "class Box:\n    def get(self):\n        return 1\n\ndef standalone():\n    return 2\n";
        let py_syms = extract_symbols("app.py", py, DEFAULT_PARSE_BUDGET).unwrap();
        assert!(py_syms
            .iter()
            .any(|s| s.qualified_name == "app.py::Box::get"));
        assert!(py_syms
            .iter()
            .any(|s| s.qualified_name == "app.py::standalone"));

        let go = "package main\n\nfunc alpha() int {\n\treturn 1\n}\n";
        let go_syms = extract_symbols("main.go", go, DEFAULT_PARSE_BUDGET).unwrap();
        assert!(go_syms.iter().any(|s| s.qualified_name == "main.go::alpha"));

        let swift =
            "struct Item {\n    func label() -> String {\n        return \"ok\"\n    }\n}\n";
        let swift_syms = extract_symbols("Item.swift", swift, DEFAULT_PARSE_BUDGET).unwrap();
        assert!(swift_syms.iter().any(|s| s.symbol_name == "label"));

        let sh = "hello() {\n  echo hi\n}\n";
        let sh_syms = extract_symbols("run.sh", sh, DEFAULT_PARSE_BUDGET).unwrap();
        assert!(sh_syms.iter().any(|s| s.qualified_name == "run.sh::hello"));
    }

    #[test]
    fn rejects_unsupported_extensions_oversized_files_and_syntax_errors() {
        assert!(!is_supported_path("README.md"));
        assert!(matches!(
            extract_symbols("README.md", "# title\n", DEFAULT_PARSE_BUDGET),
            Err(ExtractError::UnsupportedLanguage { .. })
        ));

        let big = "a".repeat(MAX_SOURCE_BYTES + 1);
        assert!(matches!(
            extract_symbols("src/big.rs", &big, DEFAULT_PARSE_BUDGET),
            Err(ExtractError::FileTooLarge { .. })
        ));

        let broken = "fn broken( {\n    let = ;\n";
        assert!(matches!(
            extract_symbols("src/broken.rs", broken, DEFAULT_PARSE_BUDGET),
            Err(ExtractError::ParseError { .. })
        ));
    }

    #[test]
    fn enforces_parse_budget() {
        let src = "fn alpha() {\n    let x = 1;\n}\n";
        let res = extract_symbols("src/a.rs", src, Duration::ZERO);
        assert!(matches!(res, Err(ExtractError::Timeout { .. })));
    }
}

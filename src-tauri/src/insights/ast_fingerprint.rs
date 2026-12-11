//! In-process Tree-sitter AST symbol extraction and structural fingerprinting.
//!
//! Extracts full symbol spans without the `MAX_FILE_SYMBOLS = 256` cap and
//! computes whitespace- and comment-insensitive BLAKE3 structural fingerprints
//! for each declaration in the 5 core workspace languages (Rust, TypeScript,
//! JavaScript, Python, Go). Unchanged base blobs are cached by BLAKE3 digest.

use crate::codeintel::CodeintelFileSymbol;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tree_sitter::{Language, Node, ParseOptions, ParseState, Parser, Tree};

/// Maximum file size eligible for in-process AST parsing (4 MiB).
pub const MAX_AST_FILE_BYTES: usize = 4 * 1024 * 1024;

/// Per-file parse timeout to guarantee bounded CPU time on pathological inputs.
pub const PARSE_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum number of parsed AST symbol tables retained in the BLAKE3 blob cache.
const MAX_CACHED_BLOBS: usize = 256;

/// Supported core languages for in-process AST fingerprinting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AstLanguage {
    #[cfg(feature = "ast-collision")]
    Rust,
    #[cfg(feature = "ast-collision")]
    TypeScript,
    #[cfg(feature = "ast-collision")]
    Tsx,
    JavaScript,
    #[cfg(feature = "ast-collision")]
    Python,
    #[cfg(feature = "ast-collision")]
    Go,
}

impl AstLanguage {
    /// Detect a supported AST language from a repository-relative file path.
    pub fn from_path(path: &str) -> Option<Self> {
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)?;
        match ext.as_str() {
            #[cfg(feature = "ast-collision")]
            "rs" => Some(Self::Rust),
            #[cfg(feature = "ast-collision")]
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            #[cfg(feature = "ast-collision")]
            "tsx" => Some(Self::Tsx),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            #[cfg(feature = "ast-collision")]
            "py" | "pyi" => Some(Self::Python),
            #[cfg(feature = "ast-collision")]
            "go" => Some(Self::Go),
            _ => None,
        }
    }

    fn ts_language(self) -> Language {
        match self {
            #[cfg(feature = "ast-collision")]
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            #[cfg(feature = "ast-collision")]
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            #[cfg(feature = "ast-collision")]
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            #[cfg(feature = "ast-collision")]
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            #[cfg(feature = "ast-collision")]
            Self::Go => tree_sitter_go::LANGUAGE.into(),
        }
    }
}

/// Returns true when `path` is covered by the in-process AST extractor.
pub fn supports_path(path: &str) -> bool {
    AstLanguage::from_path(path).is_some()
}

/// Extracted symbols and structural fingerprints for one source blob.
#[derive(Debug, Clone)]
pub struct AstFileIndex {
    /// BLAKE3 hex digest of the raw source bytes.
    pub content_hash: String,
    /// All extracted declarations in source order (no 256-symbol cap).
    pub symbols: Vec<CodeintelFileSymbol>,
    /// Normalized structural AST fingerprints keyed by join key (without `{path}::`).
    /// Multiple declarations sharing a join key collect their fingerprints in order.
    pub fingerprints: BTreeMap<String, Vec<String>>,
}

impl AstFileIndex {
    /// Returns the combined structural fingerprint for `join_key`, if present.
    pub fn fingerprint_for(&self, join_key: &str) -> Option<&[String]> {
        self.fingerprints.get(join_key).map(Vec::as_slice)
    }
}

struct BlobCache {
    tick: u64,
    entries: HashMap<(AstLanguage, String, String), (u64, Arc<AstFileIndex>)>,
}

impl BlobCache {
    fn new() -> Self {
        Self {
            tick: 0,
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, key: &(AstLanguage, String, String)) -> Option<Arc<AstFileIndex>> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if let Some((last_used, value)) = self.entries.get_mut(key) {
            *last_used = tick;
            return Some(Arc::clone(value));
        }
        None
    }

    fn insert(&mut self, key: (AstLanguage, String, String), value: Arc<AstFileIndex>) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if self.entries.len() >= MAX_CACHED_BLOBS && !self.entries.contains_key(&key) {
            if let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (last_used, _))| *last_used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&evict_key);
            }
        }
        self.entries.insert(key, (tick, value));
    }
}

fn blob_cache() -> &'static Mutex<BlobCache> {
    static CACHE: OnceLock<Mutex<BlobCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BlobCache::new()))
}

/// Computes the BLAKE3 hex digest of a byte slice.
pub fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Parses `source` for `path` and returns its full symbol table and structural
/// AST fingerprints, reusing the BLAKE3 blob cache when unchanged.
pub fn extract_symbols_and_fingerprints(
    path: &str,
    source: &[u8],
) -> Result<Arc<AstFileIndex>, String> {
    let lang = AstLanguage::from_path(path)
        .ok_or_else(|| format!("unsupported AST language for {path}"))?;
    if source.len() > MAX_AST_FILE_BYTES {
        return Err(format!(
            "file exceeds in-process AST limit ({} > {} bytes)",
            source.len(),
            MAX_AST_FILE_BYTES
        ));
    }
    let content_hash = blake3_hex(source);
    let cache_key = (lang, path.to_string(), content_hash.clone());
    {
        let mut cache = blob_cache().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = cache.get(&cache_key) {
            return Ok(hit);
        }
    }

    let tree = parse_bounded(lang, source, PARSE_TIMEOUT)?;
    let mut symbols = Vec::new();
    let mut fingerprints: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut scope = Vec::new();
    walk_node(
        lang,
        path,
        source,
        tree.root_node(),
        &mut scope,
        &mut symbols,
        &mut fingerprints,
    );

    let index = Arc::new(AstFileIndex {
        content_hash,
        symbols,
        fingerprints,
    });
    {
        let mut cache = blob_cache().lock().unwrap_or_else(PoisonError::into_inner);
        cache.insert(cache_key, Arc::clone(&index));
    }
    Ok(index)
}

fn parse_bounded(lang: AstLanguage, source: &[u8], timeout: Duration) -> Result<Tree, String> {
    let mut parser = Parser::new();
    parser
        .set_language(&lang.ts_language())
        .map_err(|err| format!("failed to load tree-sitter grammar: {err}"))?;

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let mut progress = |_state: &ParseState| {
        if Instant::now() >= deadline {
            timed_out = true;
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    };
    let options = ParseOptions::new().progress_callback(&mut progress);
    let mut read_chunk = |byte_offset: usize, _position: tree_sitter::Point| -> &[u8] {
        if byte_offset < source.len() {
            &source[byte_offset..]
        } else {
            &[]
        }
    };

    match parser.parse_with_options(&mut read_chunk, None, Some(options)) {
        Some(tree) => Ok(tree),
        None if timed_out => Err(format!(
            "AST parse timed out after {} ms",
            timeout.as_millis()
        )),
        None => Err("tree-sitter failed to produce a syntax tree".into()),
    }
}

fn is_trivia_kind(kind: &str) -> bool {
    matches!(
        kind,
        "comment" | "line_comment" | "block_comment" | "doc_comment" | "hash_bang_line"
    )
}

/// Computes a normalized structural AST fingerprint for `node` by hashing
/// non-trivia syntax-tree node kinds and leaf tokens in preorder, ignoring
/// comments and formatting whitespace.
pub fn structural_fingerprint(node: Node<'_>, source: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    let mut cursor = node.walk();
    hash_subtree(&mut cursor, source, 0, &mut hasher);
    hasher.finalize().to_hex().to_string()
}

fn hash_subtree(
    cursor: &mut tree_sitter::TreeCursor<'_>,
    source: &[u8],
    depth: u32,
    hasher: &mut blake3::Hasher,
) {
    let node = cursor.node();
    if node.is_extra() || is_trivia_kind(node.kind()) {
        return;
    }

    hasher.update(&depth.to_le_bytes());
    let kind = node.kind().as_bytes();
    hasher.update(&(kind.len() as u32).to_le_bytes());
    hasher.update(kind);

    if cursor.goto_first_child() {
        loop {
            hash_subtree(cursor, source, depth.saturating_add(1), hasher);
            if !cursor.goto_next_sibling() {
                break;
            }
        }
        cursor.goto_parent();
    } else if let Some(slice) = source.get(node.byte_range()) {
        let trimmed = trim_ascii_whitespace(slice);
        hasher.update(&(trimmed.len() as u32).to_le_bytes());
        hasher.update(trimmed);
    }
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

fn node_text<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let bytes = source.get(node.byte_range())?;
    std::str::from_utf8(bytes).ok().map(str::trim)
}

fn field_text<'a>(node: Node<'_>, field: &str, source: &'a [u8]) -> Option<&'a str> {
    node.child_by_field_name(field)
        .and_then(|child| node_text(child, source))
        .filter(|text| !text.is_empty())
}

fn span_lines(node: Node<'_>) -> (u32, u32) {
    let start = u32::try_from(node.start_position().row + 1).unwrap_or(u32::MAX);
    let mut end_row = node.end_position().row;
    if node.end_position().column == 0 && end_row > node.start_position().row {
        end_row -= 1;
    }
    let end = u32::try_from(end_row + 1).unwrap_or(u32::MAX).max(start);
    (start, end)
}

fn record_symbol(
    path: &str,
    scope: &[String],
    name: &str,
    kind: &str,
    node: Node<'_>,
    source: &[u8],
    symbols: &mut Vec<CodeintelFileSymbol>,
    fingerprints: &mut BTreeMap<String, Vec<String>>,
) {
    let (span_start_line, span_end_line) = span_lines(node);
    let join_key = if scope.is_empty() {
        name.to_string()
    } else {
        format!("{}.{}", scope.join("."), name)
    };
    let qualified_name = format!("{path}::{join_key}");
    symbols.push(CodeintelFileSymbol {
        symbol_name: name.to_string(),
        qualified_name,
        kind: kind.to_string(),
        span_start_line,
        span_end_line,
    });
    let fp = structural_fingerprint(node, source);
    fingerprints.entry(join_key).or_default().push(fp);
}

fn walk_children(
    lang: AstLanguage,
    path: &str,
    source: &[u8],
    node: Node<'_>,
    scope: &mut Vec<String>,
    symbols: &mut Vec<CodeintelFileSymbol>,
    fingerprints: &mut BTreeMap<String, Vec<String>>,
) {
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            walk_node(
                lang,
                path,
                source,
                cursor.node(),
                scope,
                symbols,
                fingerprints,
            );
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

fn walk_node(
    lang: AstLanguage,
    path: &str,
    source: &[u8],
    node: Node<'_>,
    scope: &mut Vec<String>,
    symbols: &mut Vec<CodeintelFileSymbol>,
    fingerprints: &mut BTreeMap<String, Vec<String>>,
) {
    match lang {
        #[cfg(feature = "ast-collision")]
        AstLanguage::Rust => walk_rust(lang, path, source, node, scope, symbols, fingerprints),
        #[cfg(feature = "ast-collision")]
        AstLanguage::TypeScript | AstLanguage::Tsx => {
            walk_js_ts(lang, path, source, node, scope, symbols, fingerprints)
        }
        AstLanguage::JavaScript => {
            walk_js_ts(lang, path, source, node, scope, symbols, fingerprints)
        }
        #[cfg(feature = "ast-collision")]
        AstLanguage::Python => walk_python(lang, path, source, node, scope, symbols, fingerprints),
        #[cfg(feature = "ast-collision")]
        AstLanguage::Go => walk_go(lang, path, source, node, scope, symbols, fingerprints),
    }
}

#[cfg(feature = "ast-collision")]
fn clean_type_name(raw: &str) -> String {
    let base = raw.split('<').next().unwrap_or(raw).trim();
    let base = base.trim_start_matches('&').trim();
    base.rsplit("::").next().unwrap_or(base).trim().to_string()
}

#[cfg(feature = "ast-collision")]
fn walk_rust(
    lang: AstLanguage,
    path: &str,
    source: &[u8],
    node: Node<'_>,
    scope: &mut Vec<String>,
    symbols: &mut Vec<CodeintelFileSymbol>,
    fingerprints: &mut BTreeMap<String, Vec<String>>,
) {
    match node.kind() {
        "function_item" | "function_signature_item" => {
            if let Some(name) = field_text(node, "name", source) {
                let kind = if scope.is_empty() {
                    "Function"
                } else {
                    "Method"
                };
                record_symbol(path, scope, name, kind, node, source, symbols, fingerprints);
            }
            return;
        }
        "struct_item" | "enum_item" | "union_item" => {
            if let Some(name) = field_text(node, "name", source) {
                let kind = match node.kind() {
                    "enum_item" => "Enum",
                    _ => "Struct",
                };
                record_symbol(path, scope, name, kind, node, source, symbols, fingerprints);
            }
            return;
        }
        "trait_item" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Trait",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
                scope.push(name.to_string());
                if let Some(body) = node.child_by_field_name("body") {
                    walk_children(lang, path, source, body, scope, symbols, fingerprints);
                }
                scope.pop();
            }
            return;
        }
        "impl_item" => {
            let impl_name = node
                .child_by_field_name("type")
                .and_then(|t| node_text(t, source))
                .map(clean_type_name)
                .filter(|s| !s.is_empty());
            if let Some(name) = impl_name {
                scope.push(name);
                if let Some(body) = node.child_by_field_name("body") {
                    walk_children(lang, path, source, body, scope, symbols, fingerprints);
                }
                scope.pop();
            } else if let Some(body) = node.child_by_field_name("body") {
                walk_children(lang, path, source, body, scope, symbols, fingerprints);
            }
            return;
        }
        "mod_item" => {
            if let Some(name) = field_text(node, "name", source) {
                if let Some(body) = node.child_by_field_name("body") {
                    scope.push(name.to_string());
                    walk_children(lang, path, source, body, scope, symbols, fingerprints);
                    scope.pop();
                } else {
                    record_symbol(
                        path,
                        scope,
                        name,
                        "Module",
                        node,
                        source,
                        symbols,
                        fingerprints,
                    );
                }
            }
            return;
        }
        "type_item" | "const_item" | "static_item" | "macro_definition" => {
            if let Some(name) = field_text(node, "name", source) {
                let kind = match node.kind() {
                    "type_item" => "Type",
                    "macro_definition" => "Macro",
                    _ => "Constant",
                };
                record_symbol(path, scope, name, kind, node, source, symbols, fingerprints);
            }
            return;
        }
        _ => {}
    }
    walk_children(lang, path, source, node, scope, symbols, fingerprints);
}

fn walk_js_ts(
    lang: AstLanguage,
    path: &str,
    source: &[u8],
    node: Node<'_>,
    scope: &mut Vec<String>,
    symbols: &mut Vec<CodeintelFileSymbol>,
    fingerprints: &mut BTreeMap<String, Vec<String>>,
) {
    match node.kind() {
        "function_declaration" | "generator_function_declaration" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Function",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
            }
            return;
        }
        "method_definition" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Method",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
            }
            return;
        }
        "class_declaration" | "abstract_class_declaration" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Class",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
                scope.push(name.to_string());
                if let Some(body) = node.child_by_field_name("body") {
                    walk_children(lang, path, source, body, scope, symbols, fingerprints);
                }
                scope.pop();
            }
            return;
        }
        "interface_declaration" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Interface",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
            }
            return;
        }
        "type_alias_declaration" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Type",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
            }
            return;
        }
        "enum_declaration" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Enum",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
            }
            return;
        }
        "lexical_declaration" | "variable_declaration" if scope.is_empty() => {
            let mut cursor = node.walk();
            if cursor.goto_first_child() {
                loop {
                    let child = cursor.node();
                    if child.kind() == "variable_declarator" {
                        if let Some(name) = field_text(child, "name", source) {
                            let is_fn = child.child_by_field_name("value").is_some_and(|v| {
                                matches!(
                                    v.kind(),
                                    "arrow_function"
                                        | "function_expression"
                                        | "function"
                                        | "generator_function"
                                )
                            });
                            let kind = if is_fn { "Function" } else { "Variable" };
                            record_symbol(
                                path,
                                scope,
                                name,
                                kind,
                                node,
                                source,
                                symbols,
                                fingerprints,
                            );
                        }
                    }
                    if !cursor.goto_next_sibling() {
                        break;
                    }
                }
            }
            return;
        }
        _ => {}
    }
    walk_children(lang, path, source, node, scope, symbols, fingerprints);
}

#[cfg(feature = "ast-collision")]
fn walk_python(
    lang: AstLanguage,
    path: &str,
    source: &[u8],
    node: Node<'_>,
    scope: &mut Vec<String>,
    symbols: &mut Vec<CodeintelFileSymbol>,
    fingerprints: &mut BTreeMap<String, Vec<String>>,
) {
    match node.kind() {
        "decorated_definition" => {
            if let Some(def) = node.child_by_field_name("definition") {
                match def.kind() {
                    "function_definition" => {
                        if let Some(name) = field_text(def, "name", source) {
                            let kind = if scope.is_empty() {
                                "Function"
                            } else {
                                "Method"
                            };
                            record_symbol(
                                path,
                                scope,
                                name,
                                kind,
                                node,
                                source,
                                symbols,
                                fingerprints,
                            );
                        }
                        return;
                    }
                    "class_definition" => {
                        if let Some(name) = field_text(def, "name", source) {
                            record_symbol(
                                path,
                                scope,
                                name,
                                "Class",
                                node,
                                source,
                                symbols,
                                fingerprints,
                            );
                            scope.push(name.to_string());
                            if let Some(body) = def.child_by_field_name("body") {
                                walk_children(
                                    lang,
                                    path,
                                    source,
                                    body,
                                    scope,
                                    symbols,
                                    fingerprints,
                                );
                            }
                            scope.pop();
                        }
                        return;
                    }
                    _ => {}
                }
            }
        }
        "function_definition" => {
            if let Some(name) = field_text(node, "name", source) {
                let kind = if scope.is_empty() {
                    "Function"
                } else {
                    "Method"
                };
                record_symbol(path, scope, name, kind, node, source, symbols, fingerprints);
            }
            return;
        }
        "class_definition" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Class",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
                scope.push(name.to_string());
                if let Some(body) = node.child_by_field_name("body") {
                    walk_children(lang, path, source, body, scope, symbols, fingerprints);
                }
                scope.pop();
            }
            return;
        }
        _ => {}
    }
    walk_children(lang, path, source, node, scope, symbols, fingerprints);
}

#[cfg(feature = "ast-collision")]
fn go_receiver_type(node: Node<'_>, source: &[u8]) -> Option<String> {
    let receiver = node.child_by_field_name("receiver")?;
    let text = node_text(receiver, source)?;
    let inner = text.trim_matches(|c| c == '(' || c == ')').trim();
    let ty = inner.split_whitespace().last()?;
    let cleaned = ty
        .trim_start_matches('*')
        .split('[')
        .next()
        .unwrap_or(ty)
        .trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

#[cfg(feature = "ast-collision")]
fn walk_go(
    lang: AstLanguage,
    path: &str,
    source: &[u8],
    node: Node<'_>,
    scope: &mut Vec<String>,
    symbols: &mut Vec<CodeintelFileSymbol>,
    fingerprints: &mut BTreeMap<String, Vec<String>>,
) {
    match node.kind() {
        "function_declaration" => {
            if let Some(name) = field_text(node, "name", source) {
                record_symbol(
                    path,
                    scope,
                    name,
                    "Function",
                    node,
                    source,
                    symbols,
                    fingerprints,
                );
            }
            return;
        }
        "method_declaration" => {
            if let Some(name) = field_text(node, "name", source) {
                if let Some(recv) = go_receiver_type(node, source) {
                    scope.push(recv);
                    record_symbol(
                        path,
                        scope,
                        name,
                        "Method",
                        node,
                        source,
                        symbols,
                        fingerprints,
                    );
                    scope.pop();
                } else {
                    record_symbol(
                        path,
                        scope,
                        name,
                        "Method",
                        node,
                        source,
                        symbols,
                        fingerprints,
                    );
                }
            }
            return;
        }
        "type_declaration" => {
            let mut cursor = node.walk();
            if cursor.goto_first_child() {
                loop {
                    let child = cursor.node();
                    if child.kind() == "type_spec" {
                        if let Some(name) = field_text(child, "name", source) {
                            record_symbol(
                                path,
                                scope,
                                name,
                                "Type",
                                child,
                                source,
                                symbols,
                                fingerprints,
                            );
                        }
                    }
                    if !cursor.goto_next_sibling() {
                        break;
                    }
                }
            }
            return;
        }
        "const_declaration" | "var_declaration" if scope.is_empty() => {
            let mut cursor = node.walk();
            if cursor.goto_first_child() {
                loop {
                    let child = cursor.node();
                    if matches!(child.kind(), "const_spec" | "var_spec") {
                        if let Some(name) = field_text(child, "name", source) {
                            let kind = if child.kind() == "const_spec" {
                                "Constant"
                            } else {
                                "Variable"
                            };
                            record_symbol(
                                path,
                                scope,
                                name,
                                kind,
                                child,
                                source,
                                symbols,
                                fingerprints,
                            );
                        }
                    }
                    if !cursor.goto_next_sibling() {
                        break;
                    }
                }
            }
            return;
        }
        _ => {}
    }
    walk_children(lang, path, source, node, scope, symbols, fingerprints);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_formatting_only_edits_produce_identical_fingerprints() {
        let a = b"function greet(name) {\n  return 'hi ' + name;\n}\n";
        let b = b"// added doc comment\nfunction greet( name ) {\n    return 'hi ' + name; // inline\n}\n";
        let idx_a = extract_symbols_and_fingerprints("src/app.js", a).unwrap();
        let idx_b = extract_symbols_and_fingerprints("src/app.js", b).unwrap();
        assert_eq!(
            idx_a.fingerprint_for("greet"),
            idx_b.fingerprint_for("greet")
        );
        assert!(idx_a.fingerprint_for("greet").is_some());
    }

    #[test]
    fn javascript_semantic_edits_produce_distinct_fingerprints() {
        let a = b"function greet(name) {\n  return 'hi ' + name;\n}\n";
        let b = b"function greet(name) {\n  return 'hello ' + name;\n}\n";
        let idx_a = extract_symbols_and_fingerprints("src/app.js", a).unwrap();
        let idx_b = extract_symbols_and_fingerprints("src/app.js", b).unwrap();
        assert_ne!(
            idx_a.fingerprint_for("greet"),
            idx_b.fingerprint_for("greet")
        );
    }

    #[test]
    fn rejects_files_over_four_mib() {
        let huge = vec![b' '; MAX_AST_FILE_BYTES + 1];
        let err = extract_symbols_and_fingerprints("src/huge.js", &huge).unwrap_err();
        assert!(err.contains("limit"), "{err}");
    }

    #[cfg(feature = "ast-collision")]
    #[test]
    fn extracts_over_256_symbols_without_truncation() {
        let mut src = String::new();
        for i in 0..320 {
            src.push_str(&format!("pub fn sym_{i}() -> usize {{ {i} }}\n"));
        }
        let idx = extract_symbols_and_fingerprints("src/many.rs", src.as_bytes()).unwrap();
        assert_eq!(idx.symbols.len(), 320);
        assert!(idx.fingerprint_for("sym_0").is_some());
        assert!(idx.fingerprint_for("sym_319").is_some());
    }

    #[cfg(feature = "ast-collision")]
    #[test]
    fn supports_all_five_core_languages() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "lib.rs",
                "struct A;\nimpl A { fn new() -> A { A } }\n",
                "A.new",
            ),
            (
                "app.ts",
                "export function compute(x: number): number { return x + 1; }\n",
                "compute",
            ),
            (
                "app.tsx",
                "export function Panel() { return <div />; }\n",
                "Panel",
            ),
            ("app.js", "function run() { return 1; }\n", "run"),
            (
                "mod.py",
                "class Runner:\n    def execute(self):\n        return 42\n",
                "Runner.execute",
            ),
            (
                "main.go",
                "package main\ntype Svc struct{}\nfunc (s *Svc) Handle() int { return 1 }\n",
                "Svc.Handle",
            ),
        ];
        for &(path, src, expected_key) in cases {
            let idx = extract_symbols_and_fingerprints(path, src.as_bytes())
                .unwrap_or_else(|e| panic!("{path}: {e}"));
            assert!(
                idx.fingerprint_for(expected_key).is_some(),
                "{path} missing {expected_key}; got {:?}",
                idx.fingerprints.keys().collect::<Vec<_>>()
            );
        }
    }
}

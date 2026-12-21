//! Strictly local AST diff-fingerprint engine for 2-stage PR deduplication.
//!
//! Operates exclusively on local Git objects (`git diff --name-status -z` and
//! `git cat-file -p <rev>:<path>`) with zero forge API calls. Produces:
//! - Type-1 exact AST diff hash (`type1_hash`): full comment-stripped file token
//!   stream (formatting-insensitive for brace-delimited languages, semantic
//!   indentation-preserving for indentation-delimited languages, identifier- and
//!   literal-sensitive).
//! - Type-2 structural AST diff hash (`type2_hash`): identifier- and literal-normalized
//!   for bodies with `nodes >= MIN_SIGNATURE_NODES` (32).
//! - Type-3 32-lane MinHash shingle `sketch` (`[u64; SHINGLE_SKETCH_LEN]`) for
//!   Jaccard near-clone similarity estimation.
//! - `non_ast_digest`: SHA-256 over raw bytes of non-AST, binary, or deleted files.
//!
//! Auto-close (`CloseDuplicate`) is ONLY permitted on Stage 1 `git patch-id` or
//! Stage 2 Type-1 exact AST match with identical `non_ast_digest`. Type-2 and
//! Type-3 matches are strictly advisory.

use crate::engine::git_cli::git;
use crate::ipc_error::CommandError;
use devmap_extract::model::{BodySignature, SHINGLE_SKETCH_LEN};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Minimum AST/token node count required before emitting a structural signature
/// and MinHash sketch (matches `devmap_extract::MIN_SIGNATURE_NODES`).
pub const MIN_SIGNATURE_NODES: u32 = 32;

/// Default Jaccard similarity threshold for Type-3 advisory near-clone matching.
pub const DEFAULT_TYPE3_THRESHOLD: f64 = 0.65;

const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;
const SHINGLE_WINDOW: usize = 5;

/// Deterministic AST diff-fingerprint for `<base_rev>..<head_rev>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFingerprint {
    pub base_sha: String,
    pub head_sha: String,
    pub type1_hash: String,
    pub type2_hash: String,
    pub non_ast_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sketch: Option<[u32; SHINGLE_SKETCH_LEN]>,
    pub signed_body_count: usize,
    pub symbol_count: usize,
    pub complete: bool,
}

/// Classification of pairwise Stage-2 AST comparison between two PR diffs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AstMatchKind {
    None,
    /// Exact AST match (comment/whitespace invariant) AND identical `non_ast_digest`.
    /// Eligible for deterministic duplicate clustering (`CloseDuplicate`).
    Type1Exact,
    /// Structural/rename AST match (advisory only; never auto-closed).
    Type2Structural,
    /// MinHash Jaccard near-clone match (advisory only; never auto-closed).
    Type3NearClone,
}

/// Pairwise Stage-2 comparison result between two [`DiffFingerprint`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AstMatchResult {
    pub kind: AstMatchKind,
    pub similarity: f64,
    pub non_ast_match: bool,
}

#[derive(Debug, Clone)]
struct Type1FileEntry {
    path: String,
    status: String,
    before_tokens_sha256: Option<String>,
    after_tokens_sha256: String,
}

#[derive(Debug, Clone)]
struct ExtractedFile {
    type1_tokens_sha256: String,
    symbols: BTreeMap<String, ExtractedSymbolSig>,
}

#[derive(Debug, Clone)]
struct ExtractedSymbolSig {
    kind: &'static str,
    declaration_hash: u64,
    body: Option<BodySignature>,
    source_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ChangeKind {
    Added = 0,
    Modified = 1,
    Removed = 2,
}

#[derive(Debug, Clone)]
struct ChangedSymbol {
    path: String,
    name: String,
    kind: &'static str,
    change_kind: ChangeKind,
    before_body: Option<BodySignature>,
    after_body: Option<BodySignature>,
}

/// Compute Jaccard similarity between two 32-lane MinHash sketches.
pub fn sketch_jaccard(a: &[u32; SHINGLE_SKETCH_LEN], b: &[u32; SHINGLE_SKETCH_LEN]) -> f64 {
    let mut matches = 0usize;
    let mut active = 0usize;
    for i in 0..SHINGLE_SKETCH_LEN {
        if a[i] == u32::MAX && b[i] == u32::MAX {
            continue;
        }
        active += 1;
        if a[i] == b[i] {
            matches += 1;
        }
    }
    if active == 0 {
        0.0
    } else {
        matches as f64 / active as f64
    }
}

/// Compare two [`DiffFingerprint`]s and classify the strongest AST relationship.
pub fn compare_diff_fingerprints(
    a: &DiffFingerprint,
    b: &DiffFingerprint,
    type3_threshold: f64,
) -> AstMatchResult {
    let non_ast_match = a.non_ast_digest == b.non_ast_digest;

    if a.complete
        && b.complete
        && !a.type1_hash.is_empty()
        && a.type1_hash == b.type1_hash
        && non_ast_match
    {
        return AstMatchResult {
            kind: AstMatchKind::Type1Exact,
            similarity: 1.0,
            non_ast_match: true,
        };
    }

    if !a.type2_hash.is_empty() && a.type2_hash == b.type2_hash {
        return AstMatchResult {
            kind: AstMatchKind::Type2Structural,
            similarity: 1.0,
            non_ast_match,
        };
    }

    if let (Some(sa), Some(sb)) = (a.sketch.as_ref(), b.sketch.as_ref()) {
        let sim = sketch_jaccard(sa, sb);
        if sim >= type3_threshold {
            return AstMatchResult {
                kind: AstMatchKind::Type3NearClone,
                similarity: sim,
                non_ast_match,
            };
        }
    }

    AstMatchResult {
        kind: AstMatchKind::None,
        similarity: 0.0,
        non_ast_match,
    }
}

/// Compute a deterministic AST [`DiffFingerprint`] for `<base_rev>..<head_rev>`
/// strictly against local Git objects.
pub fn compute_diff_fingerprint(
    repo: &Path,
    base_rev: &str,
    head_rev: &str,
) -> Result<DiffFingerprint, CommandError> {
    let base_sha = rev_parse_local(repo, base_rev)?;
    let head_sha = rev_parse_local(repo, head_rev)?;

    let raw = git(
        repo,
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            &base_sha,
            &head_sha,
        ],
    )?;

    let entries = parse_name_status_z(&raw);
    let mut type1_files: Vec<Type1FileEntry> = Vec::new();
    let mut changed_symbols: Vec<ChangedSymbol> = Vec::new();
    let mut non_ast_files: Vec<(String, String, String)> = Vec::new();
    let mut complete = true;

    for (path, status) in entries {
        if is_tool_state_path(&path) {
            continue;
        }
        if status == "deleted" {
            non_ast_files.push((path, status, "deleted".to_string()));
            continue;
        }
        let before_bytes = if status == "added" {
            None
        } else {
            read_git_blob(repo, &base_sha, &path)
        };
        let Some(after_bytes) = read_git_blob(repo, &head_sha, &path) else {
            complete = false;
            non_ast_files.push((path, status, "unreadable".to_string()));
            continue;
        };

        if after_bytes.contains(&0) || !is_ast_code_path(&path) {
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        }
        let Ok(after_src) = std::str::from_utf8(&after_bytes) else {
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        };

        let Some(after_file) = extract_file_for_path(&path, after_src) else {
            complete = false;
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        };

        let (before_type1, before_syms) = if status == "added" {
            (None, BTreeMap::new())
        } else {
            let Some(ref b_raw) = before_bytes else {
                complete = false;
                non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                continue;
            };
            if b_raw.contains(&0) {
                complete = false;
                non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                continue;
            }
            let Ok(b_src) = std::str::from_utf8(b_raw) else {
                complete = false;
                non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                continue;
            };
            let Some(before_file) = extract_file_for_path(&path, b_src) else {
                complete = false;
                non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                continue;
            };
            (Some(before_file.type1_tokens_sha256), before_file.symbols)
        };

        type1_files.push(Type1FileEntry {
            path: path.clone(),
            status,
            before_tokens_sha256: before_type1,
            after_tokens_sha256: after_file.type1_tokens_sha256,
        });
        diff_symbol_maps(
            &path,
            &before_syms,
            &after_file.symbols,
            &mut changed_symbols,
        );
    }

    type1_files.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.status.cmp(&b.status)));
    changed_symbols.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.change_kind.cmp(&b.change_kind))
    });
    non_ast_files.sort();

    let mut type1_hasher = Sha256::new();
    type1_hasher.update(b"ast-diff-type1-v2\0");
    for entry in &type1_files {
        type1_hasher.update(b"file\0");
        type1_hasher.update(entry.path.as_bytes());
        type1_hasher.update(b"\0");
        type1_hasher.update(entry.status.as_bytes());
        type1_hasher.update(b"\0");
        match &entry.before_tokens_sha256 {
            Some(before_hash) => {
                type1_hasher.update(b"before\0");
                type1_hasher.update(before_hash.as_bytes());
                type1_hasher.update(b"\0");
            }
            None => {
                type1_hasher.update(b"none\0");
            }
        }
        type1_hasher.update(b"after\0");
        type1_hasher.update(entry.after_tokens_sha256.as_bytes());
        type1_hasher.update(b"\0");
    }

    let mut type2_hasher = Sha256::new();
    type2_hasher.update(b"ast-diff-type2-v1\0");
    let mut non_ast_hasher = Sha256::new();
    non_ast_hasher.update(b"ast-diff-non-ast-v1\0");

    let mut sketch: Option<[u32; SHINGLE_SKETCH_LEN]> = None;
    let mut signed_body_count = 0usize;

    for sym in &changed_symbols {
        let active_body = sym.after_body.or(sym.before_body);
        if let Some(body) = active_body {
            if body.nodes >= MIN_SIGNATURE_NODES {
                signed_body_count += 1;
                if let Some(s) = body.sketch {
                    fold_sketch(&mut sketch, s);
                }
            }
        }
    }

    let mut type2_entries: Vec<(&str, &str, u8, u64, u64)> = changed_symbols
        .iter()
        .filter_map(|sym| {
            let b_struct = sym
                .before_body
                .filter(|b| b.nodes >= MIN_SIGNATURE_NODES)
                .map(|b| b.structural)
                .unwrap_or(0);
            let a_struct = sym
                .after_body
                .filter(|b| b.nodes >= MIN_SIGNATURE_NODES)
                .map(|b| b.structural)
                .unwrap_or(0);
            if b_struct == 0 && a_struct == 0 {
                return None;
            }
            Some((
                sym.path.as_str(),
                sym.kind,
                sym.change_kind as u8,
                b_struct,
                a_struct,
            ))
        })
        .collect();
    type2_entries.sort();
    for (path, kind, ck, b_struct, a_struct) in type2_entries {
        type2_hasher.update(b"t2\0");
        type2_hasher.update(path.as_bytes());
        type2_hasher.update(b"\0");
        type2_hasher.update(kind.as_bytes());
        type2_hasher.update(b"\0");
        type2_hasher.update([ck]);
        type2_hasher.update(b_struct.to_le_bytes());
        type2_hasher.update(a_struct.to_le_bytes());
    }

    for (path, status, digest) in &non_ast_files {
        non_ast_hasher.update(b"file\0");
        non_ast_hasher.update(path.as_bytes());
        non_ast_hasher.update(b"\0");
        non_ast_hasher.update(status.as_bytes());
        non_ast_hasher.update(b"\0");
        non_ast_hasher.update(digest.as_bytes());
        non_ast_hasher.update(b"\0");
    }

    let type1_hash = if type1_files.is_empty() {
        String::new()
    } else {
        hex_encode(&type1_hasher.finalize())
    };
    let type2_hash = if signed_body_count == 0 {
        String::new()
    } else {
        hex_encode(&type2_hasher.finalize())
    };
    let non_ast_digest = hex_encode(&non_ast_hasher.finalize());

    Ok(DiffFingerprint {
        base_sha,
        head_sha,
        type1_hash,
        type2_hash,
        non_ast_digest,
        sketch,
        signed_body_count,
        symbol_count: changed_symbols.len(),
        complete,
    })
}

fn diff_symbol_maps(
    path: &str,
    before: &BTreeMap<String, ExtractedSymbolSig>,
    after: &BTreeMap<String, ExtractedSymbolSig>,
    out: &mut Vec<ChangedSymbol>,
) {
    for (name, after_sym) in after {
        match before.get(name) {
            None => {
                out.push(ChangedSymbol {
                    path: path.to_string(),
                    name: name.clone(),
                    kind: after_sym.kind,
                    change_kind: ChangeKind::Added,
                    before_body: None,
                    after_body: after_sym.body,
                });
            }
            Some(before_sym) => {
                let decl_changed = before_sym.declaration_hash != after_sym.declaration_hash;
                let body_changed = match (before_sym.body, after_sym.body) {
                    (Some(b), Some(a)) => b.exact != a.exact,
                    (None, None) => before_sym.source_sha256 != after_sym.source_sha256,
                    _ => true,
                };
                if decl_changed || body_changed {
                    out.push(ChangedSymbol {
                        path: path.to_string(),
                        name: name.clone(),
                        kind: after_sym.kind,
                        change_kind: ChangeKind::Modified,
                        before_body: before_sym.body,
                        after_body: after_sym.body,
                    });
                }
            }
        }
    }
    for (name, before_sym) in before {
        if !after.contains_key(name) {
            out.push(ChangedSymbol {
                path: path.to_string(),
                name: name.clone(),
                kind: before_sym.kind,
                change_kind: ChangeKind::Removed,
                before_body: before_sym.body,
                after_body: None,
            });
        }
    }
}

fn is_tool_state_path(path: &str) -> bool {
    path == ".devmap"
        || path.starts_with(".devmap/")
        || path == ".devcouncil"
        || path.starts_with(".devcouncil/")
        || path == ".waylode"
        || path.starts_with(".waylode/")
}

/// Code languages eligible for AST symbol extraction (excludes config/doc files
/// like `.md`, `.json`, `.yaml`, `.toml` which belong in `non_ast_digest`).
fn is_ast_code_path(path: &str) -> bool {
    if !devmap_extract::is_indexable_source(path) {
        return false;
    }
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "rs" | "go"
                | "js"
                | "jsx"
                | "mjs"
                | "cjs"
                | "ts"
                | "tsx"
                | "mts"
                | "cts"
                | "py"
                | "c"
                | "h"
                | "cc"
                | "cpp"
                | "cxx"
                | "hpp"
                | "java"
                | "kt"
                | "kts"
                | "swift"
                | "cs"
                | "rb"
                | "php"
                | "scala"
                | "zig"
        )
    )
}

fn is_js_family(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("js" | "jsx" | "mjs" | "cjs"))
}

#[derive(Debug, Clone, Copy)]
struct LexOptions {
    hash_comments: bool,
    indent_sensitive: bool,
    rust_syntax: bool,
    go_raw_strings: bool,
}

fn lex_options_for_path(path: &str) -> LexOptions {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let hash_comments = matches!(ext.as_deref(), Some("py" | "rb"));
    LexOptions {
        hash_comments,
        indent_sensitive: hash_comments,
        rust_syntax: matches!(ext.as_deref(), Some("rs")),
        go_raw_strings: matches!(ext.as_deref(), Some("go")),
    }
}

/// Extract both the complete comment-stripped Type-1 file token hash and
/// advisory per-symbol signatures (for Type-2/Type-3 only). Fails closed
/// (`None`) on JS tree-sitter parse errors or lexical errors (unclosed
/// strings/comments, inconsistent indentation).
fn extract_file_for_path(path: &str, src: &str) -> Option<ExtractedFile> {
    if is_js_family(path) {
        let tree = parse_js_treesitter(src)?;
        let full_tokens = collect_ts_tokens(tree.root_node(), src.as_bytes());
        let type1_tokens_sha256 = hash_tokens_sha256(&full_tokens);
        let symbols = extract_js_treesitter(&tree, src);
        return Some(ExtractedFile {
            type1_tokens_sha256,
            symbols,
        });
    }

    let opts = lex_options_for_path(path);
    let full_tokens = lex_tokens_checked(src, opts)?;
    let type1_tokens_sha256 = hash_tokens_sha256(&full_tokens);
    let sym_tokens: Vec<LexToken> = full_tokens
        .into_iter()
        .filter(|t| t.kind != TokenKind::Layout)
        .collect();
    let symbols = extract_lexical_symbols(&sym_tokens, opts.hash_comments);
    Some(ExtractedFile {
        type1_tokens_sha256,
        symbols,
    })
}

fn parse_js_treesitter(src: &str) -> Option<tree_sitter::Tree> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(src, None)?;
    if tree.root_node().has_error() {
        return None;
    }
    Some(tree)
}

/// Advisory-only JS symbol extractor for Type-2 structural signatures and
/// Type-3 MinHash near-clone sketches. Not used for `type1_hash`.
fn extract_js_treesitter(
    tree: &tree_sitter::Tree,
    src: &str,
) -> BTreeMap<String, ExtractedSymbolSig> {
    let root = tree.root_node();
    let mut out = BTreeMap::new();
    let mut stack = vec![root];
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if matches!(
            kind,
            "function_declaration" | "method_definition" | "class_declaration"
        ) {
            let name = node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                .unwrap_or("anonymous")
                .to_string();
            let unique_name = if seen_names.insert(name.clone()) {
                name
            } else {
                format!("{name}@{}", node.start_byte())
            };
            let body_node = node.child_by_field_name("body").unwrap_or(node);
            let decl_slice = &src[node.start_byte()..body_node.start_byte()];
            let decl_tokens = lex_tokens_checked(
                decl_slice,
                LexOptions {
                    hash_comments: false,
                    indent_sensitive: false,
                    rust_syntax: false,
                    go_raw_strings: false,
                },
            )
            .unwrap_or_default();
            let declaration_hash = hash_tokens_exact(&decl_tokens);
            let body_tokens = collect_ts_tokens(body_node, src.as_bytes());
            let body = build_body_signature(&body_tokens);
            let source_sha256 = sha256_hex(
                src.as_bytes()
                    .get(node.start_byte()..node.end_byte())
                    .unwrap_or_default(),
            );
            out.insert(
                unique_name.clone(),
                ExtractedSymbolSig {
                    kind: if kind == "class_declaration" {
                        "Class"
                    } else {
                        "Function"
                    },
                    declaration_hash,
                    body,
                    source_sha256,
                },
            );
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    if out.is_empty() {
        // File-level fallback so top-level JS statements still contribute advisory signatures.
        let tokens = collect_ts_tokens(root, src.as_bytes());
        let body = build_body_signature(&tokens);
        out.insert(
            "<module>".to_string(),
            ExtractedSymbolSig {
                kind: "Module",
                declaration_hash: hash_tokens_exact(&tokens),
                body,
                source_sha256: sha256_hex(src.as_bytes()),
            },
        );
    }
    out
}

fn collect_ts_tokens<'a>(node: tree_sitter::Node<'a>, src: &'a [u8]) -> Vec<LexToken> {
    let mut tokens = Vec::new();
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "comment" {
            continue;
        }
        if cur.child_count() == 0 {
            let text = cur.utf8_text(src).unwrap_or_default();
            let is_literal_fragment = matches!(
                cur.kind(),
                "string"
                    | "string_fragment"
                    | "template_string"
                    | "template_chars"
                    | "regex_pattern"
            );
            if text.is_empty() || (!is_literal_fragment && text.trim().is_empty()) {
                continue;
            }
            let kind = match cur.kind() {
                "identifier" | "property_identifier" | "shorthand_property_identifier" => {
                    TokenKind::Ident
                }
                "number" | "string" | "string_fragment" | "template_string" | "template_chars" => {
                    TokenKind::Literal
                }
                _ => TokenKind::PunctOrKeyword,
            };
            tokens.push(LexToken {
                kind,
                text: text.to_string(),
            });
        } else {
            let mut cursor = cur.walk();
            let children: Vec<_> = cur.children(&mut cursor).collect();
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
    tokens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Keyword,
    Ident,
    Literal,
    PunctOrKeyword,
    Layout,
}

#[derive(Debug, Clone)]
struct LexToken {
    kind: TokenKind,
    text: String,
}

/// Advisory-only comment-stripping, language-aware block symbol extractor for
/// brace-delimited (Rust, Go, TS, C/C++, Java, Swift, C#, Kotlin, Zig) and
/// indentation-delimited (Python, Ruby) languages. Used exclusively for
/// Type-2 structural signatures and Type-3 MinHash sketches.
fn extract_lexical_symbols(
    tokens: &[LexToken],
    hash_comments: bool,
) -> BTreeMap<String, ExtractedSymbolSig> {
    let mut out = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    if hash_comments {
        // Indentation-based (Python/Ruby): split at `def` / `class` tokens.
        let mut i = 0usize;
        while i < tokens.len() {
            if tokens[i].kind == TokenKind::Keyword
                && (tokens[i].text == "def" || tokens[i].text == "class")
            {
                let sym_kind = if tokens[i].text == "class" {
                    "Class"
                } else {
                    "Function"
                };
                let name = tokens
                    .get(i + 1)
                    .map(|t| t.text.clone())
                    .unwrap_or_else(|| format!("anon_{i}"));
                let mut colon_idx = i + 1;
                while colon_idx < tokens.len() && tokens[colon_idx].text != ":" {
                    colon_idx += 1;
                }
                let mut end = (colon_idx + 1).min(tokens.len());
                while end < tokens.len()
                    && !(tokens[end].kind == TokenKind::Keyword
                        && (tokens[end].text == "def" || tokens[end].text == "class"))
                {
                    end += 1;
                }
                let decl_slice = &tokens[i..colon_idx.min(tokens.len())];
                let body_slice = if colon_idx + 1 < end {
                    &tokens[colon_idx + 1..end]
                } else {
                    &tokens[i..end]
                };
                let unique_name = if seen.insert(name.clone()) {
                    name
                } else {
                    format!("{name}@{i}")
                };
                let decl_hash = hash_tokens_exact(decl_slice);
                let body = build_body_signature(body_slice);
                let src_hash = hash_tokens_sha256(&tokens[i..end]);
                out.insert(
                    unique_name.clone(),
                    ExtractedSymbolSig {
                        kind: sym_kind,
                        declaration_hash: decl_hash,
                        body,
                        source_sha256: src_hash,
                    },
                );
                i = end;
                continue;
            }
            i += 1;
        }
    } else {
        // Brace-delimited languages: match `fn` / `func` / `function` / `def` / `struct` / `class`.
        let mut i = 0usize;
        while i < tokens.len() {
            let is_decl_kw = tokens[i].kind == TokenKind::Keyword
                && matches!(
                    tokens[i].text.as_str(),
                    "fn" | "func" | "function" | "class" | "struct" | "impl"
                );
            if is_decl_kw {
                let sym_kind = match tokens[i].text.as_str() {
                    "class" | "struct" | "impl" => "Type",
                    _ => "Function",
                };
                // Walk forward to find symbol name and opening `{`.
                let mut name = format!("anon_{i}");
                let mut j = i + 1;
                let mut found_name = false;
                while j < tokens.len() && tokens[j].text != "{" && tokens[j].text != ";" {
                    if !found_name && tokens[j].kind == TokenKind::Ident {
                        name = tokens[j].text.clone();
                        found_name = true;
                    }
                    j += 1;
                }
                if j < tokens.len() && tokens[j].text == "{" {
                    let mut depth = 0usize;
                    let mut end = j;
                    while end < tokens.len() {
                        if tokens[end].text == "{" {
                            depth += 1;
                        } else if tokens[end].text == "}" {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                end += 1;
                                break;
                            }
                        }
                        end += 1;
                    }
                    let decl_slice = &tokens[i..j];
                    let body_slice = &tokens[j..end];
                    let unique_name = if seen.insert(name.clone()) {
                        name
                    } else {
                        format!("{name}@{i}")
                    };
                    let decl_hash = hash_tokens_exact(decl_slice);
                    let body = build_body_signature(body_slice);
                    let src_hash = hash_tokens_sha256(&tokens[i..end]);
                    out.insert(
                        unique_name.clone(),
                        ExtractedSymbolSig {
                            kind: sym_kind,
                            declaration_hash: decl_hash,
                            body,
                            source_sha256: src_hash,
                        },
                    );
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
    }

    if out.is_empty() {
        let body = build_body_signature(tokens);
        out.insert(
            "<module>".to_string(),
            ExtractedSymbolSig {
                kind: "Module",
                declaration_hash: hash_tokens_exact(tokens),
                body,
                source_sha256: hash_tokens_sha256(tokens),
            },
        );
    }

    out
}

/// Lexes a full source file into comment-stripped tokens.
/// Returns `None` (fail closed) on unclosed strings, unclosed block comments,
/// or inconsistent indentation in indentation-sensitive languages.
fn lex_tokens_checked(src: &str, opts: LexOptions) -> Option<Vec<LexToken>> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    // Indentation-sensitive state (used when `opts.indent_sensitive` is true).
    let mut at_line_start = true;
    let mut line_has_tokens = false;
    let mut paren_depth = 0usize;
    let mut indent_stack: Vec<usize> = vec![0];
    let mut indent_char: Option<u8> = None;

    while i < len {
        // Handle leading indentation on logical lines for indentation-sensitive languages.
        if opts.indent_sensitive && at_line_start && paren_depth == 0 {
            let mut width = 0usize;
            let mut has_space = false;
            let mut has_tab = false;
            while i < len && (bytes[i] == b' ' || bytes[i] == b'\t') {
                if bytes[i] == b' ' {
                    has_space = true;
                } else {
                    has_tab = true;
                }
                width += 1;
                i += 1;
            }
            if i >= len {
                break;
            }
            // Blank line or comment-only line: ignore its indentation completely.
            if bytes[i] == b'\r' || bytes[i] == b'\n' {
                if bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if opts.hash_comments && bytes[i] == b'#' {
                i += 1;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b'\n' {
                    i += 1;
                }
                continue;
            }
            if has_space && has_tab {
                return None;
            }
            if width > 0 {
                let cur_char = if has_tab { b'\t' } else { b' ' };
                match indent_char {
                    Some(prev) if prev != cur_char => return None,
                    None => indent_char = Some(cur_char),
                    _ => {}
                }
            }
            let top = *indent_stack.last().unwrap_or(&0);
            if width > top {
                indent_stack.push(width);
                tokens.push(LexToken {
                    kind: TokenKind::Layout,
                    text: "INDENT".to_string(),
                });
            } else if width < top {
                while let Some(&level) = indent_stack.last() {
                    if level > width {
                        indent_stack.pop();
                        tokens.push(LexToken {
                            kind: TokenKind::Layout,
                            text: "DEDENT".to_string(),
                        });
                    } else {
                        break;
                    }
                }
                if *indent_stack.last().unwrap_or(&0) != width {
                    return None;
                }
            }
            at_line_start = false;
        }

        let b = bytes[i];

        // Explicit line continuation in indentation-sensitive languages: `\` followed by newline.
        if opts.indent_sensitive && b == b'\\' {
            if i + 1 < len && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if i + 2 < len && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                i += 3;
                continue;
            }
        }

        // Newlines in indentation-sensitive languages.
        if opts.indent_sensitive && (b == b'\n' || b == b'\r') {
            if b == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            if paren_depth == 0 {
                if line_has_tokens {
                    tokens.push(LexToken {
                        kind: TokenKind::Layout,
                        text: "NEWLINE".to_string(),
                    });
                    line_has_tokens = false;
                }
                at_line_start = true;
            }
            continue;
        }

        // Skip whitespace
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Line comments: `//` for C-style languages, `#` for Python/Ruby.
        if !opts.hash_comments && b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if opts.hash_comments && b == b'#' {
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Block comments: /* ... */ (C-style languages only; nested in Rust).
        if !opts.hash_comments && b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i + 1 < len && depth > 0 {
                if opts.rust_syntax && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return None;
            }
            continue;
        }

        // Rust raw string literals: r"...", r#"..."#, br#"..."#, cr#"..."#.
        if opts.rust_syntax {
            if let Some((end_idx, text)) = try_lex_rust_raw_string(bytes, i)? {
                tokens.push(LexToken {
                    kind: TokenKind::Literal,
                    text,
                });
                line_has_tokens = true;
                i = end_idx;
                continue;
            }
        }

        // Rust char literals vs lifetimes/labels (`'a'`, `'\n'`, `'a`, `'static`).
        if opts.rust_syntax && b == b'\'' {
            let (end_idx, token) = lex_rust_single_quote(src, bytes, i)?;
            tokens.push(token);
            line_has_tokens = true;
            i = end_idx;
            continue;
        }

        // Python/Ruby triple-quoted strings: """...""" or '''...'''
        if opts.hash_comments
            && (b == b'"' || b == b'\'')
            && i + 2 < len
            && bytes[i + 1] == b
            && bytes[i + 2] == b
        {
            let quote = b;
            let start = i;
            i += 3;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' {
                    if i + 1 < len {
                        i += 2;
                        continue;
                    }
                    return None;
                }
                if i + 2 < len
                    && bytes[i] == quote
                    && bytes[i + 1] == quote
                    && bytes[i + 2] == quote
                {
                    i += 3;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            tokens.push(LexToken {
                kind: TokenKind::Literal,
                text,
            });
            line_has_tokens = true;
            continue;
        }

        // String / char / template literals
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let allow_escape = !(opts.go_raw_strings && quote == b'`');
            let start = i;
            i += 1;
            let mut closed = false;
            while i < len {
                if allow_escape && bytes[i] == b'\\' {
                    if i + 1 < len {
                        i += 2;
                        continue;
                    }
                    return None;
                }
                if bytes[i] == quote {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            tokens.push(LexToken {
                kind: TokenKind::Literal,
                text,
            });
            line_has_tokens = true;
            continue;
        }

        // Numeric literals
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            tokens.push(LexToken {
                kind: TokenKind::Literal,
                text,
            });
            line_has_tokens = true;
            continue;
        }

        // Identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            let kind = if is_keyword(&text) {
                TokenKind::Keyword
            } else {
                TokenKind::Ident
            };
            tokens.push(LexToken { kind, text });
            line_has_tokens = true;
            continue;
        }

        // Two-char operators
        if i + 1 < len {
            let pair = &bytes[i..i + 2];
            if matches!(
                pair,
                b"=="
                    | b"!="
                    | b"<="
                    | b">="
                    | b"&&"
                    | b"||"
                    | b"->"
                    | b"=>"
                    | b"::"
                    | b"+="
                    | b"-="
                    | b"*="
                    | b"/="
                    | b"//"
                    | b"**"
            ) {
                tokens.push(LexToken {
                    kind: TokenKind::PunctOrKeyword,
                    text: String::from_utf8_lossy(pair).into_owned(),
                });
                line_has_tokens = true;
                i += 2;
                continue;
            }
        }

        if opts.indent_sensitive {
            match b {
                b'(' | b'[' | b'{' => paren_depth += 1,
                b')' | b']' | b'}' => paren_depth = paren_depth.saturating_sub(1),
                _ => {}
            }
        }

        tokens.push(LexToken {
            kind: TokenKind::PunctOrKeyword,
            text: (b as char).to_string(),
        });
        line_has_tokens = true;
        i += 1;
    }

    if opts.indent_sensitive {
        if line_has_tokens {
            tokens.push(LexToken {
                kind: TokenKind::Layout,
                text: "NEWLINE".to_string(),
            });
        }
        while indent_stack.len() > 1 {
            indent_stack.pop();
            tokens.push(LexToken {
                kind: TokenKind::Layout,
                text: "DEDENT".to_string(),
            });
        }
    }

    Some(tokens)
}

/// Attempts to lex a Rust raw string (`r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`)
/// starting at `start`. Returns `Ok(None)` if `bytes[start..]` does not begin a raw
/// string, `Ok(Some((end_idx, text)))` on success, or `Err(())` (mapped to `None`
/// via `?`) if the raw string is unclosed.
fn try_lex_rust_raw_string(bytes: &[u8], start: usize) -> Option<Option<(usize, String)>> {
    let len = bytes.len();
    let r_pos = if bytes[start] == b'r' {
        start
    } else if (bytes[start] == b'b' || bytes[start] == b'c')
        && start + 1 < len
        && bytes[start + 1] == b'r'
    {
        start + 1
    } else {
        return Some(None);
    };

    let mut j = r_pos + 1;
    let mut hashes = 0usize;
    while j < len && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= len || bytes[j] != b'"' {
        return Some(None);
    }
    j += 1;
    while j < len {
        if bytes[j] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && j + 1 + matched < len && bytes[j + 1 + matched] == b'#' {
                matched += 1;
            }
            if matched == hashes {
                let end = j + 1 + hashes;
                let text = String::from_utf8_lossy(&bytes[start..end]).into_owned();
                return Some(Some((end, text)));
            }
        }
        j += 1;
    }
    // Unclosed raw string literal -> fail closed.
    None
}

/// Lexes a Rust `'` token as either a character literal (`'a'`, `'\n'`, `'\u{1234}'`)
/// or a lifetime/loop label (`'a`, `'static`, `'_`). Fails closed (`None`) on
/// malformed/unclosed character literals.
fn lex_rust_single_quote(src: &str, bytes: &[u8], start: usize) -> Option<(usize, LexToken)> {
    let len = bytes.len();
    if start + 1 >= len {
        return None;
    }
    // Escaped char literal: '\n', '\'', '\x7f', '\u{10FFFF}'
    if bytes[start + 1] == b'\\' {
        let mut j = start + 2;
        if j < len {
            j += 1;
        }
        while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' && bytes[j] != b'\r' {
            j += 1;
        }
        if j < len && bytes[j] == b'\'' {
            let end = j + 1;
            let text = String::from_utf8_lossy(&bytes[start..end]).into_owned();
            return Some((
                end,
                LexToken {
                    kind: TokenKind::Literal,
                    text,
                },
            ));
        }
        return None;
    }
    // Single-character literal: 'a', '0', '"', 'é'
    if let Some(ch) = src[start + 1..].chars().next() {
        let next_idx = start + 1 + ch.len_utf8();
        if ch != '\'' && ch != '\n' && ch != '\r' && next_idx < len && bytes[next_idx] == b'\'' {
            let end = next_idx + 1;
            let text = String::from_utf8_lossy(&bytes[start..end]).into_owned();
            return Some((
                end,
                LexToken {
                    kind: TokenKind::Literal,
                    text,
                },
            ));
        }
    }
    // Lifetime or loop label: 'a, 'static, '_
    if bytes[start + 1].is_ascii_alphabetic() || bytes[start + 1] == b'_' {
        let mut j = start + 2;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
            j += 1;
        }
        let text = String::from_utf8_lossy(&bytes[start..j]).into_owned();
        return Some((
            j,
            LexToken {
                kind: TokenKind::Ident,
                text,
            },
        ));
    }
    None
}

fn is_keyword(s: &str) -> bool {
    matches!(
        s,
        "fn" | "func"
            | "function"
            | "def"
            | "class"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "interface"
            | "type"
            | "pub"
            | "public"
            | "private"
            | "protected"
            | "let"
            | "mut"
            | "const"
            | "var"
            | "val"
            | "if"
            | "else"
            | "elif"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "switch"
            | "case"
            | "return"
            | "break"
            | "continue"
            | "in"
            | "as"
            | "async"
            | "await"
            | "try"
            | "catch"
            | "throw"
            | "true"
            | "false"
            | "null"
            | "nil"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "self"
            | "this"
            | "super"
            | "import"
            | "export"
            | "use"
            | "mod"
            | "package"
            | "where"
    )
}

fn build_body_signature(tokens: &[LexToken]) -> Option<BodySignature> {
    let nodes = tokens.len() as u32;
    if nodes < MIN_SIGNATURE_NODES {
        return None;
    }
    let exact = hash_tokens_exact(tokens);
    let structural = hash_tokens_structural(tokens);
    let sketch = compute_minhash_sketch(tokens);
    Some(BodySignature {
        exact,
        structural,
        nodes,
        sketch,
    })
}

fn hash_tokens_exact(tokens: &[LexToken]) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    for t in tokens {
        h = fnv1a_byte(h, t.kind as u8);
        h = fnv1a_bytes(h, t.text.as_bytes());
        h = fnv1a_byte(h, 0xff);
    }
    h
}

fn hash_tokens_structural(tokens: &[LexToken]) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    for t in tokens {
        h = fnv1a_byte(h, t.kind as u8);
        match t.kind {
            TokenKind::Ident => h = fnv1a_bytes(h, b"$ID"),
            TokenKind::Literal => h = fnv1a_bytes(h, b"$LIT"),
            TokenKind::Keyword | TokenKind::PunctOrKeyword | TokenKind::Layout => {
                h = fnv1a_bytes(h, t.text.as_bytes());
            }
        }
        h = fnv1a_byte(h, 0xff);
    }
    h
}

fn hash_tokens_sha256(tokens: &[LexToken]) -> String {
    let mut hasher = Sha256::new();
    for t in tokens {
        hasher.update([t.kind as u8]);
        hasher.update(t.text.as_bytes());
        hasher.update(b"\0");
    }
    hex_encode(&hasher.finalize())
}

fn compute_minhash_sketch(tokens: &[LexToken]) -> Option<[u32; SHINGLE_SKETCH_LEN]> {
    if tokens.len() < SHINGLE_WINDOW {
        return None;
    }
    let mut mins = [u32::MAX; SHINGLE_SKETCH_LEN];
    for window in tokens.windows(SHINGLE_WINDOW) {
        let base_hash = hash_tokens_structural(window);
        for (lane, slot) in mins.iter_mut().enumerate() {
            let lane_hash = (splitmix64(
                base_hash ^ ((lane as u64 + 1).wrapping_mul(0x9e3779b97f4a7c15)),
            ) >> 32) as u32;
            if lane_hash < *slot {
                *slot = lane_hash;
            }
        }
    }
    Some(mins)
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

fn fold_sketch(acc: &mut Option<[u32; SHINGLE_SKETCH_LEN]>, incoming: [u32; SHINGLE_SKETCH_LEN]) {
    match acc {
        None => *acc = Some(incoming),
        Some(existing) => {
            for (slot, val) in existing.iter_mut().zip(incoming.iter()) {
                if *val < *slot {
                    *slot = *val;
                }
            }
        }
    }
}

fn fnv1a_byte(h: u64, b: u8) -> u64 {
    (h ^ b as u64).wrapping_mul(FNV_PRIME)
}

fn fnv1a_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h = fnv1a_byte(h, b);
    }
    h
}

fn rev_parse_local(repo: &Path, rev: &str) -> Result<String, CommandError> {
    let raw = git(repo, &["rev-parse", "--verify", rev])?;
    let sha = String::from_utf8_lossy(&raw).trim().to_string();
    if sha.is_empty() {
        return Err(CommandError::plain(format!(
            "empty SHA resolved for '{rev}'"
        )));
    }
    Ok(sha)
}

fn read_git_blob(repo: &Path, rev: &str, rel_path: &str) -> Option<Vec<u8>> {
    let spec = format!("{rev}:{rel_path}");
    git(repo, &["cat-file", "-p", &spec]).ok()
}

fn parse_name_status_z(raw: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut parts = raw.split(|&b| b == 0).peekable();
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status_str = String::from_utf8_lossy(status_bytes);
        let code = status_str.chars().next().unwrap_or('M');
        let Some(path_bytes) = parts.next() else {
            break;
        };
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let status = match code {
            'A' => "added",
            'D' => "deleted",
            'R' => {
                if let Some(new_path) = parts.next() {
                    out.push((
                        String::from_utf8_lossy(new_path).into_owned(),
                        "renamed".to_string(),
                    ));
                }
                continue;
            }
            _ => "modified",
        };
        out.push((path, status.to_string()));
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    fn run_git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_repo_with_file(rel_path: &str, content: &str) -> (TempDir, String) {
        let dir = TempDir::new().expect("tempdir");
        run_git(dir.path(), &["init", "-b", "main"]);
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "user.name", "Test User"]);
        let full = dir.path().join(rel_path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write base file");
        run_git(dir.path(), &["add", rel_path]);
        run_git(dir.path(), &["commit", "-m", "base"]);
        let base_sha = run_git(dir.path(), &["rev-parse", "HEAD"]);
        (dir, base_sha)
    }

    fn commit_variant(
        repo: &Path,
        base_sha: &str,
        branch: &str,
        rel_path: &str,
        content: &str,
    ) -> String {
        run_git(repo, &["checkout", "-B", branch, base_sha]);
        fs::write(repo.join(rel_path), content).expect("write variant");
        run_git(repo, &["add", rel_path]);
        run_git(repo, &["commit", "-m", branch]);
        let sha = run_git(repo, &["rev-parse", "HEAD"]);
        run_git(repo, &["checkout", "main"]);
        sha
    }

    #[test]
    fn type1_distinguishes_top_level_declarations_attributes_and_modifiers() {
        let base = "pub fn compute(x: i64) -> i64 {\n    x + 1\n}\n";
        let (dir, base_sha) = init_repo_with_file("lib.rs", base);

        let variants: &[(&str, &str)] = &[
            (
                "import_a",
                "use std::collections::BTreeMap;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "import_b",
                "use std::collections::HashMap;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "const_a",
                "const LIMIT: i64 = 10;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "const_b",
                "const LIMIT: i64 = 20;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "enum_a",
                "enum Mode { Fast, Safe }\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "enum_b",
                "enum Mode { Fast, Strict }\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "attr_a",
                "#[inline]\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "attr_b",
                "#[cold]\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            ("vis_pub", "pub fn compute(x: i64) -> i64 {\n    x + 2\n}\n"),
            ("vis_priv", "fn compute(x: i64) -> i64 {\n    x + 2\n}\n"),
            (
                "mod_async",
                "pub async fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "mod_unsafe",
                "pub unsafe fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
        ];

        let mut seen_hashes = BTreeSet::new();
        for (name, src) in variants {
            let sha = commit_variant(dir.path(), &base_sha, name, "lib.rs", src);
            let fp = compute_diff_fingerprint(dir.path(), &base_sha, &sha).expect("fingerprint");
            assert!(fp.complete, "variant {name} should be complete");
            assert!(!fp.type1_hash.is_empty());
            assert!(
                seen_hashes.insert(fp.type1_hash.clone()),
                "variant {name} collided on type1_hash"
            );
        }
    }

    #[test]
    fn type1_matches_comment_and_formatting_only_duplicates_in_rust_with_lifetimes_and_raw_strings()
    {
        let base = "pub fn greet<'a>(name: &'a str) -> &'static str {\n    \"hi\"\n}\n";
        let (dir, base_sha) = init_repo_with_file("lib.rs", base);

        let v1 = r##"pub fn greet<'a>(name: &'a str) -> &'static str {
    let _raw = r#"hello "world""#;
    let _ch = '\n';
    let _ = name;
    "hello"
}
"##;
        let v2 = r##"// Top-level comment
pub fn greet<'a>(
    name: &'a str /* inline /* nested */ comment */
) -> &'static str {
    let _raw = r#"hello "world""#;
    let _ch = '\n';
    let _ = name;
    "hello" // trailing comment
}
"##;

        let sha1 = commit_variant(dir.path(), &base_sha, "v1", "lib.rs", v1);
        let sha2 = commit_variant(dir.path(), &base_sha, "v2", "lib.rs", v2);
        let fp1 = compute_diff_fingerprint(dir.path(), &base_sha, &sha1).expect("fp1");
        let fp2 = compute_diff_fingerprint(dir.path(), &base_sha, &sha2).expect("fp2");

        assert!(fp1.complete && fp2.complete);
        assert_eq!(fp1.type1_hash, fp2.type1_hash);
        assert_eq!(
            compare_diff_fingerprints(&fp1, &fp2, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::Type1Exact
        );
    }

    #[test]
    fn type1_js_distinguishes_top_level_imports_and_arrow_functions_and_matches_comments() {
        let base = "import { a } from './a.js';\nfunction helper(x) { return x + 1; }\n";
        let (dir, base_sha) = init_repo_with_file("app.js", base);

        let v1 = "import { a } from './a.js';\nexport const run = (x) => x + 2;\nfunction helper(x) { return x + 2; }\n";
        let v1_commented = "// comment\nimport { a } from './a.js';\n/* arrow */\nexport const run = (x) => x + 2;\nfunction helper(x) {\n  return x + 2;\n}\n";
        let v_diff_import = "import { b } from './a.js';\nexport const run = (x) => x + 2;\nfunction helper(x) { return x + 2; }\n";
        let v_diff_arrow = "import { a } from './a.js';\nexport const run = (x) => x - 2;\nfunction helper(x) { return x + 2; }\n";

        let s1 = commit_variant(dir.path(), &base_sha, "v1", "app.js", v1);
        let s1c = commit_variant(dir.path(), &base_sha, "v1c", "app.js", v1_commented);
        let s_imp = commit_variant(dir.path(), &base_sha, "simp", "app.js", v_diff_import);
        let s_arr = commit_variant(dir.path(), &base_sha, "sarr", "app.js", v_diff_arrow);

        let fp1 = compute_diff_fingerprint(dir.path(), &base_sha, &s1).expect("fp1");
        let fp1c = compute_diff_fingerprint(dir.path(), &base_sha, &s1c).expect("fp1c");
        let fp_imp = compute_diff_fingerprint(dir.path(), &base_sha, &s_imp).expect("fp_imp");
        let fp_arr = compute_diff_fingerprint(dir.path(), &base_sha, &s_arr).expect("fp_arr");

        assert!(fp1.complete && fp1c.complete && fp_imp.complete && fp_arr.complete);
        assert_eq!(fp1.type1_hash, fp1c.type1_hash);
        assert_eq!(
            compare_diff_fingerprints(&fp1, &fp1c, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::Type1Exact
        );
        assert_ne!(fp1.type1_hash, fp_imp.type1_hash);
        assert_ne!(fp1.type1_hash, fp_arr.type1_hash);
    }

    #[test]
    fn js_parse_error_fails_closed_without_lexical_fallback() {
        let base = "function ok() { return 1; }\n";
        let (dir, base_sha) = init_repo_with_file("broken.js", base);

        let broken1 = "function broken( { return 2; }\n";
        let broken2 = "// comment\nfunction broken( { return 2; }\n";

        let s1 = commit_variant(dir.path(), &base_sha, "b1", "broken.js", broken1);
        let s2 = commit_variant(dir.path(), &base_sha, "b2", "broken.js", broken2);

        let fp1 = compute_diff_fingerprint(dir.path(), &base_sha, &s1).expect("fp1");
        let fp2 = compute_diff_fingerprint(dir.path(), &base_sha, &s2).expect("fp2");

        assert!(!fp1.complete, "JS parse error must set complete = false");
        assert!(!fp2.complete, "JS parse error must set complete = false");
        assert_ne!(fp1.non_ast_digest, fp2.non_ast_digest);
        assert_eq!(
            compare_diff_fingerprints(&fp1, &fp2, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::None
        );
    }

    #[test]
    fn lexical_unclosed_string_and_block_comment_fail_closed() {
        let base = "pub fn ok() -> i32 { 1 }\n";
        let (dir, base_sha) = init_repo_with_file("bad.rs", base);

        let unclosed_str = "pub fn ok() -> &'static str { \"unclosed }\n";
        let unclosed_comment = "pub fn ok() -> i32 { /* unclosed comment\n 2 }\n";

        let s_str = commit_variant(dir.path(), &base_sha, "ustr", "bad.rs", unclosed_str);
        let s_cmt = commit_variant(dir.path(), &base_sha, "ucmt", "bad.rs", unclosed_comment);

        let fp_str = compute_diff_fingerprint(dir.path(), &base_sha, &s_str).expect("fp_str");
        let fp_cmt = compute_diff_fingerprint(dir.path(), &base_sha, &s_cmt).expect("fp_cmt");

        assert!(
            !fp_str.complete,
            "unclosed string must set complete = false"
        );
        assert!(
            !fp_cmt.complete,
            "unclosed block comment must set complete = false"
        );
        assert_ne!(fp_str.non_ast_digest, fp_cmt.non_ast_digest);
    }

    #[test]
    fn python_indentation_scoping_and_floor_division_are_preserved() {
        let base = "def calc(x):\n    return x\n";
        let (dir, base_sha) = init_repo_with_file("calc.py", base);

        let scoped_inside = r#"def calc(x):
    if x > 0:
        x = x // 2
        return x
    return 0
"#;
        let scoped_inside_commented = r#"# header comment
def calc(x):
  # 2-space reindent + blank lines
  if x > 0:
    x = x // 2  # floor div
    return x

  return 0
"#;
        let scoped_outside = r#"def calc(x):
    if x > 0:
        x = x // 2
    return x
    return 0
"#;
        let diff_floor_div = r#"def calc(x):
    if x > 0:
        x = x // 3
        return x
    return 0
"#;
        let bad_dedent = "def calc(x):\n    if x > 0:\n        x = 1\n  return x\n";

        let s_in = commit_variant(dir.path(), &base_sha, "py_in", "calc.py", scoped_inside);
        let s_in_c = commit_variant(
            dir.path(),
            &base_sha,
            "py_in_c",
            "calc.py",
            scoped_inside_commented,
        );
        let s_out = commit_variant(dir.path(), &base_sha, "py_out", "calc.py", scoped_outside);
        let s_div = commit_variant(dir.path(), &base_sha, "py_div", "calc.py", diff_floor_div);
        let s_bad = commit_variant(dir.path(), &base_sha, "py_bad", "calc.py", bad_dedent);

        let fp_in = compute_diff_fingerprint(dir.path(), &base_sha, &s_in).expect("fp_in");
        let fp_in_c = compute_diff_fingerprint(dir.path(), &base_sha, &s_in_c).expect("fp_in_c");
        let fp_out = compute_diff_fingerprint(dir.path(), &base_sha, &s_out).expect("fp_out");
        let fp_div = compute_diff_fingerprint(dir.path(), &base_sha, &s_div).expect("fp_div");
        let fp_bad = compute_diff_fingerprint(dir.path(), &base_sha, &s_bad).expect("fp_bad");

        assert!(fp_in.complete && fp_in_c.complete && fp_out.complete && fp_div.complete);
        assert_eq!(fp_in.type1_hash, fp_in_c.type1_hash);
        assert_eq!(
            compare_diff_fingerprints(&fp_in, &fp_in_c, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::Type1Exact
        );
        assert_ne!(
            fp_in.type1_hash, fp_out.type1_hash,
            "indentation scoping change must produce distinct type1_hash"
        );
        assert_ne!(
            fp_in.type1_hash, fp_div.type1_hash,
            "Python // floor division must not be stripped as a comment"
        );
        assert!(
            !fp_bad.complete,
            "inconsistent Python dedent must fail closed with complete = false"
        );
    }
}
